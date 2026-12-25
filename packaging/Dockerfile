# The Linux container a Mac builds the Windows installer and the Linux
# packages in, which `make exe` and `make linux` run there. Ubuntu 22.04, as
# the Linux packages run only on distros as new as the one they're built on.
FROM ubuntu:22.04
ARG TARGETARCH
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        build-essential ca-certificates curl file gcc-mingw-w64-x86-64 nsis libvulkan1 mesa-vulkan-drivers \
        libegl1 libgl1-mesa-dri \
    && rm -rf /var/lib/apt/lists/*

# On an Apple silicon Mac the container is arm64, and the Linux packages are
# for x86_64 PCs, so it cross-builds them, with an x86_64 linker.
RUN if [ "$TARGETARCH" = arm64 ]; then \
        apt-get update \
        && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
            gcc-x86-64-linux-gnu g++-x86-64-linux-gnu libc6-dev-amd64-cross \
        && rm -rf /var/lib/apt/lists/*; \
    fi
ENV LINUX_TARGET=x86_64-unknown-linux-gnu \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc
