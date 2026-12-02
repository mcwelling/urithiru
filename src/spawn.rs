//! Children start with only what they were given.
//!
//! On macOS the standard library makes a pipe with `pipe()` and only then
//! marks both ends close-on-exec (Linux has `pipe2(O_CLOEXEC)` and does it in
//! one step). A child that another thread spawns in between inherits that
//! pipe. If the child lives long, such as an MCP server, a slow command or
//! a `podman exec` that's still running, whoever reads the pipe waits for its
//! end until that child exits, past any timeout of its own.
//!
//! So every child closes, just before it execs, each descriptor above stderr
//! that isn't close-on-exec. Descriptors that are close-on-exec are left
//! alone: exec closes them anyway, and std reports an exec failure (such as
//! "podman: not found") through one of them.
//!
//! Elsewhere this does nothing, and the child is spawned as before.
//!
//! It's public so that callers can do the same for their own children:
//! it only helps if every long-lived child in the process does it (A17).

use std::process::Command;

/// Have `cmd`'s child close the descriptors it inherited by mistake.
pub fn close_inherited(cmd: &mut Command) -> &mut Command {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: the closure only makes async-signal-safe system calls
        // (proc_pidinfo, fcntl, close) into a buffer allocated before the fork.
        unsafe { cmd.pre_exec(closer()) };
    }
    cmd
}

/// As [`close_inherited`], for a tokio command.
pub fn close_inherited_async(cmd: &mut tokio::process::Command) -> &mut tokio::process::Command {
    #[cfg(target_vendor = "apple")]
    {
        // SAFETY: as in `close_inherited`.
        unsafe { cmd.pre_exec(closer()) };
    }
    cmd
}

/// The closure run in the child. It lists the open descriptors with
/// `proc_pidinfo`, so the work follows how many are open, not the limit
/// (which can be a million). If the list could be cut short, it tries every
/// descriptor up to 65,536 instead.
#[cfg(target_vendor = "apple")]
fn closer() -> impl FnMut() -> std::io::Result<()> + Send + Sync + 'static {
    const LISTED: usize = 4096;
    const TRIED: i32 = 65_536;
    let mut fds: Vec<libc::proc_fdinfo> = Vec::with_capacity(LISTED);
    move || {
        let size = std::mem::size_of::<libc::proc_fdinfo>();
        let bytes = (fds.capacity() * size) as libc::c_int;
        // SAFETY: the buffer holds `bytes` bytes, and the kernel writes at most that many.
        let got = unsafe { libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), bytes) };
        if got > 0 && got < bytes {
            for i in 0..got as usize / size {
                // SAFETY: the kernel filled the first `got` bytes.
                close_if_inherited(unsafe { (*fds.as_ptr().add(i)).proc_fd });
            }
        } else {
            (3..TRIED).for_each(close_if_inherited);
        }
        Ok(())
    }
}

#[cfg(target_vendor = "apple")]
fn close_if_inherited(fd: i32) {
    if fd <= 2 {
        return;
    }
    // SAFETY: fcntl and close on a descriptor number; a closed one just fails.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 && flags & libc::FD_CLOEXEC == 0 {
            libc::close(fd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_vendor = "apple")]
    use std::{io::Read, os::fd::FromRawFd, process::Stdio};

    /// A pipe without close-on-exec, as one is for a moment on macOS while
    /// another thread is making it.
    #[cfg(target_vendor = "apple")]
    fn leaky_pipe() -> (std::fs::File, std::fs::File) {
        let mut fds = [0; 2];
        // SAFETY: two fresh descriptors, each owned by one File.
        unsafe {
            assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
            (std::fs::File::from_raw_fd(fds[0]), std::fs::File::from_raw_fd(fds[1]))
        }
    }

    /// With the leaked write end held by a long-lived child, the reader would
    /// wait for that child; with the fix it sees the end at once.
    #[test]
    #[cfg(target_vendor = "apple")]
    fn a_child_does_not_keep_a_pipe_it_inherited_by_mistake() {
        let (mut read, write) = leaky_pipe();
        let mut child = close_inherited(Command::new("sleep").arg("30").stdin(Stdio::null()))
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        drop(write);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(read.read(&mut [0; 1]).map_err(|e| e.to_string())));
        let got = rx.recv_timeout(std::time::Duration::from_secs(5));
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(got, Ok(Ok(0)), "the reader saw the pipe's end");
    }

    /// The control: without the fix the child keeps the pipe open. If this
    /// fails, the test above proves nothing.
    #[test]
    #[cfg(target_vendor = "apple")]
    fn without_it_the_child_keeps_the_pipe() {
        let (mut read, write) = leaky_pipe();
        let mut child = Command::new("sleep").arg("30").stdin(Stdio::null()).stdout(Stdio::null()).spawn().unwrap();
        drop(write);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(read.read(&mut [0; 1]).map_err(|e| e.to_string())));
        let got = rx.recv_timeout(std::time::Duration::from_millis(500));
        let _ = child.kill();
        let _ = child.wait();
        assert!(got.is_err(), "the reader is still waiting: {got:?}");
    }

    /// Exec failures still reach the caller, through std's own
    /// close-on-exec pipe.
    #[test]
    fn a_missing_program_is_still_an_error() {
        let err = close_inherited(&mut Command::new("urithiru-no-such-program")).status().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }

    /// The child's own stdio is untouched.
    #[test]
    fn stdio_still_works() {
        let out = close_inherited(Command::new("sh").args(["-c", "echo out; echo err >&2"])).output().unwrap();
        assert_eq!((out.stdout.as_slice(), out.stderr.as_slice()), (&b"out\n"[..], &b"err\n"[..]));
    }

    #[tokio::test]
    async fn the_tokio_form_works_too() {
        let out = close_inherited_async(tokio::process::Command::new("echo").arg("hi")).output().await.unwrap();
        assert_eq!(out.stdout, b"hi\n");
    }
}
