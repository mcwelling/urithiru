#!/usr/bin/env python3
"""Expect gate for Veil model checks (Python 3.9+).

Every `#model_check` / `#simulate` must be directly preceded by
    -- expect: no violation
    -- expect: violates <property>
Usage: veil_expect.py BUILD.log MODEL.lean [MODEL.lean ...]
Parses `lake build` output (both `info:` and `error:` lines carry file:line),
so it works whether or not the build exited non-zero. Exit 0 iff every check
produced exactly one result matching its expectation.
"""
import re
import sys
from pathlib import Path

COMMAND = re.compile(r"^\s*#(model_check|simulate)\b")
EXPECT = re.compile(r"^\s*--\s*expect:\s*(no violation|violates\s+(\w+))\s*$")
RESULT = re.compile(
    r"^(?:(?:info|error|warning): )?(?P<file>\S+?\.lean):(?P<line>\d+):\d+: (?:(?:info|error|warning): )?"
    r"(?:(?P<ok>✅ No violation[^\n]*)|❌ Violation: (?P<kind>\w+)(?: \(violates: (?P<props>[^)]*)\))?)"
)


def main(argv):
    if len(argv) < 3:
        print(__doc__)
        return 2
    log = Path(argv[1]).read_text(errors="replace").splitlines()
    ok_all = True
    for model in argv[2:]:
        src = Path(model).read_text().splitlines()
        exps = {}
        for i, line in enumerate(src):
            if COMMAND.match(line):
                m = EXPECT.match(src[i - 1]) if i > 0 else None
                if not m:
                    print(f"FAIL {model}:{i+1}: no `-- expect:` comment directly above the check")
                    ok_all = False
                    continue
                exps[i + 1] = m.group(2)  # None = no violation
        res = {}
        for line in log:
            m = RESULT.match(line)
            if m and (model.endswith(m.group("file")) or m.group("file").endswith(model)):
                res.setdefault(int(m.group("line")), []).append(m)
        for ln, want in sorted(exps.items()):
            label = "no violation" if want is None else f"violates {want}"
            got = res.get(ln, [])
            if len(got) != 1:
                print(f"FAIL {model}:{ln}: expected {label}, got {len(got)} results")
                ok_all = False
                continue
            r = got[0]
            if want is None:
                good = bool(r.group("ok"))
                found = r.group("ok") or f"violation {r.group('props')}"
            else:
                props = [p.strip() for p in (r.group("props") or "").split(",")]
                good = r.group("kind") == "safety_failure" and want in props
                found = r.group("ok") or f"{r.group('kind')} ({r.group('props')})"
            print(f"{'ok  ' if good else 'FAIL'} {model}:{ln}: expected {label}; found {found}")
            ok_all &= good
        for ln in sorted(set(res) - set(exps)):
            print(f"FAIL {model}:{ln}: result at a line with no check")
            ok_all = False
    return 0 if ok_all else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
