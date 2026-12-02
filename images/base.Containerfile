# Urithiru's base image. The image is tagged urithiru-base:<hash>, where the hash
# covers this file and the machine's architecture, so editing anything here
# (a pin, a package) builds a new image and leaves the old one alone.
#
# Pins, bumped together and on purpose:
#   - debian:trixie-slim, by its multi-architecture index digest;
#   - the Debian archive snapshot date, so every build gets the same packages;
#   - mise, by version and per-architecture SHA-256.

FROM docker.io/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

# Every package comes from one day's snapshot of the Debian archive, security
# updates included. apt still checks the archive signatures; Check-Valid-Until
# is off because a snapshot's Release files are past their expiry by design.
RUN set -eux; \
    rm -f /etc/apt/sources.list /etc/apt/sources.list.d/debian.sources; \
    printf '%s\n' \
      'Types: deb' \
      'URIs: http://snapshot.debian.org/archive/debian/20261130T000000Z' \
      'Suites: trixie trixie-updates' \
      'Components: main' \
      'Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg' \
      'Check-Valid-Until: no' \
      '' \
      'Types: deb' \
      'URIs: http://snapshot.debian.org/archive/debian-security/20261130T000000Z' \
      'Suites: trixie-security' \
      'Components: main' \
      'Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg' \
      'Check-Valid-Until: no' \
      > /etc/apt/sources.list.d/snapshot.sources; \
    printf 'Acquire::Retries "5";\n' > /etc/apt/apt.conf.d/80-retries; \
    export DEBIAN_FRONTEND=noninteractive; \
    apt-get update; \
    apt-get -y upgrade; \
    apt-get install -y --no-install-recommends \
      bash ca-certificates curl git openssh-client procps xz-utils unzip \
      build-essential pkg-config python3; \
    rm -rf /var/lib/apt/lists/*

# mise, checked against the SHA-256 its release publishes.
RUN set -eux; \
    case "$(dpkg --print-architecture)" in \
      amd64) a=x64;   sum=f13f3e5ec88807e0161669b3aa07a91d84478cdf1e95b5b92b63f85a25d42395 ;; \
      arm64) a=arm64; sum=b8dd05af6447cee933928664982a8cb2fa646e6951cfc8539db23ce2554a7b04 ;; \
      *) echo "urithiru: no pinned mise for $(dpkg --print-architecture)" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o /usr/local/bin/mise \
      "https://github.com/jdx/mise/releases/download/v2026.11.9/mise-v2026.11.9-linux-$a"; \
    echo "$sum  /usr/local/bin/mise" | sha256sum -c -; \
    chmod 0755 /usr/local/bin/mise; \
    mise --version

# Runtimes (node, python, go...) live in a volume shared by every project,
# mounted read-only at /opt/mise in agent containers and written only by
# Urithiru's installer container. In agent containers mise works offline
# against what is installed, never installs (the volume is read-only), and
# trusts the project's own config, since the project's code runs there anyway.
ENV MISE_DATA_DIR=/opt/mise \
    MISE_OFFLINE=1 \
    MISE_AUTO_INSTALL=0 \
    MISE_TRUSTED_CONFIG_PATHS=/workspace \
    MISE_IDIOMATIC_VERSION_FILE_ENABLE_TOOLS=node,python,go,ruby,java,deno,bun,erlang,elixir \
    PATH=/opt/mise/shims:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

WORKDIR /workspace
CMD ["/bin/bash"]
