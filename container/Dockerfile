# agent-sandbox base image
#
# Pinned archlinux base (the official image, matching the host). Arch is
# rolling, so the pin is by manifest digest: re-pinning is an explicit act
# (bump the digest, rebuild — existing containers keep the old image until
# recreated, per DESIGN.md "Lifecycle / drift").
#
# The image carries the stock tools (git, ripgrep, python + pip; pacman is
# already in the base image). Toolchains (base-devel, cmake, node, cargo, …)
# arrive via `fetch` at runtime and persist with the container.
#
# Build:  podman build -t agent-sandbox/base:local container/

ARG ARCHLINUX_DIGEST=sha256:42217d5f09e11d3fe7ad3b309b7fde891d458464dab5d674e629073765610427
FROM docker.io/library/archlinux@${ARCHLINUX_DIGEST}

# Stock tools. (hostname: Arch ships it in inetutils — too heavy for one
# utility; /proc/sys/kernel/hostname is the reference instead.)
RUN pacman -Sy --noconfirm --needed git ripgrep python python-pip \
    && rm -rf /var/cache/pacman/pkg/*

# The agent user: uid/gid 1000 (matches the host user, so keep-id makes
# project files owned by the host user on both sides — no dubious-ownership),
# home /home/agent, shell /bin/bash.
RUN groupadd -g 1000 agent \
    && useradd -u 1000 -g 1000 -m -d /home/agent -s /bin/bash agent

USER agent