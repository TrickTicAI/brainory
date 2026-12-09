# This tool image runs a disposable Ubuntu VM; it never installs on the host.
FROM ubuntu:24.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    qemu-system-x86 qemu-utils cloud-image-utils openssh-client curl ca-certificates python3 \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /work
