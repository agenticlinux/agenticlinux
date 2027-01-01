# AgenticLinux: a bootc Linux OS built for working with AI agents, with Docker
# Engine, Docker Sandboxes, OpenShell, Kata Containers, llmman, nvkectl, GPU
# runtimes (Vulkan, ROCm, NVIDIA/CUDA) and a developer toolset preinstalled.
#
# BASE is the upstream bootc image a variant is built from and VARIANT the
# variant's name (the public tag). The pairs, also in the workflow's table:
#   fedora45-X, X one of kde gnome sway cosmic xfce budgie base
#     quay.io/fedora-ostree-desktops/{kinoite,silverblue,sway-atomic,
#     cosmic-atomic,xfce-atomic,budgie-atomic,base-atomic}:45
#     (the plain name, kde, is a tag of fedora45-kde, and builds locally
#     against whatever release BASE is)
#   centos-kde centos-gnome centos-base
#     quay.io/centos-bootc/centos-bootc:stream10 (build.sh installs the
#     graphical interface; CentOS has no images with one)
#   16k-fedora45-X, X as above (and 16k-X for the plain name)
#     the same images, with a 16 KiB-page kernel swapped in by build.sh
#   64k-fedora45-X, X as above (and 64k-X for the plain name)
#     the same, with a 64 KiB-page kernel built from Fedora's source:
#     KERNEL=kernel64k builds it here (hours); --build-context kernel=<dir>
#     takes the RPMs it built, as Build 64k does
# REPO_URL is the project's home: the OS identity files point at it and the
# logo is downloaded from its release assets. VERSION is the version bootc
# status shows.
#
# The default target has over 250 layers, too many for Docker's overlay2
# store. The published one is the chunked target, the same image repacked
# (rechunk.sh) as an OCI layout:
#   docker build --target chunked -o type=tar,dest=image.tar . &&
#     docker load -i image.tar
ARG BASE=quay.io/fedora-ostree-desktops/base-atomic:45
# The 64k variants' kernel RPMs: a stage or image; the other variants have none
ARG KERNEL=nokernel
ARG FEDORA=45
# rpm-ostree for the repacking; CentOS's hangs in a container build
ARG RECHUNKER=quay.io/fedora/fedora-bootc:45

FROM scratch AS nokernel

# Pin the kernel's version with KERNEL_NVR, e.g. 7.2.15-300.fc45
FROM quay.io/fedora/fedora:${FEDORA} AS kernel64k-build
ARG KERNEL_NVR=
RUN --mount=type=bind,source=kernel64k.sh,target=/kernel64k.sh KERNEL_NVR="$KERNEL_NVR" /kernel64k.sh

FROM scratch AS kernel64k
COPY --from=kernel64k-build /out/ /

FROM ${KERNEL} AS kernel

# Each is built on the variant's own base, to link against it, and installed with its
# Makefile. HOME is /tmp as in build.sh: /root is a dangling symlink in these images.
FROM ${BASE} AS bootguard
RUN --mount=type=bind,source=dnf-install.sh,target=/dnf-install.sh /dnf-install.sh cargo lz4 make
ENV HOME=/tmp CARGO_NET_RETRY=12
COPY bootguard /src
RUN cd /src && cargo test --locked && make build && make install DESTDIR=/out

FROM ${BASE} AS stateguard
RUN --mount=type=bind,source=dnf-install.sh,target=/dnf-install.sh /dnf-install.sh cargo make acl attr
ENV HOME=/tmp CARGO_NET_RETRY=12
COPY stateguard /src
RUN cd /src && cargo test --locked && make build && make install DESTDIR=/out

# nvkectl, the CLI of NVIDIA Kubernetes Engine: upstream publishes no binary,
# so this builds the newest release tag (NVKE_VERSION pins one), static, for
# every variant. Go fetches the toolchain go.mod needs when Fedora's is older;
# fetching is what fails, so the whole build is retried.
FROM quay.io/fedora/fedora:${FEDORA} AS nvkectl
ARG NVKE_VERSION=
RUN --mount=type=bind,source=dnf-install.sh,target=/dnf-install.sh /dnf-install.sh golang git-core make
RUN for i in $(seq 12); do rm -rf /src; \
      v=${NVKE_VERSION:-$(git ls-remote --tags --refs --sort=-v:refname https://github.com/dsx-ai-factory/nvke.git | \
        sed -n 's|.*refs/tags/\(v[0-9.]*\)$|\1|p' | head -n 1)}; \
      [ -n "$v" ] && git clone --depth 1 --branch "$v" https://github.com/dsx-ai-factory/nvke.git /src && \
        make -C /src/cli build && break; \
      [ "$i" -lt 12 ] || exit 1; echo "nvkectl build failed, retrying in 20 s ($i/12)" >&2; sleep 20; \
    done

# OpenShell's dashboard (Apache-2.0), the web UI AgenticDesktop's OpenShell icon
# opens. A dashboard 0.1.x is for gateways 0.1.x (OpenShell itself is the newest
# release, see build.sh). Its licence is a copy in usr/share/licenses: update it
# with the tag.
FROM quay.io/ai-openshell/console:0.1.6@sha256:192db97497b80e2ed4122a4cb138bc957332b47db783c62d04121776030ee8d6 AS openshell-console

FROM ${BASE} AS image
ARG VARIANT=base
ARG REPO_URL=https://github.com/ericcurtin/agenticlinux

COPY usr /usr
COPY packages.txt build.sh build-lib.sh setcap-from-rpmdb.sh /tmp/
# mounted, not copied: the kernel RPMs would stay in a layer
RUN --mount=type=bind,from=kernel,target=/run/kernel VARIANT="$VARIANT" REPO_URL="$REPO_URL" /tmp/build.sh

COPY --from=bootguard /out/ /
COPY --from=stateguard /out/ /
COPY --from=nvkectl /src/cli/bin/nvkectl /usr/bin/nvkectl
COPY --from=openshell-console /usr/local/bin/console /usr/bin/openshell-console
COPY --from=openshell-console /srv/static /usr/share/openshell-console
# COPY usr has it already; named so that the build fails without it
COPY --chmod=644 usr/share/licenses/openshell-console/LICENSE /usr/share/licenses/openshell-console/LICENSE
# vmmbox's mount point for a macOS home; the root is read-only, so it is a
# symlink into /var, as /home is
RUN ln -s var/Users /Users
# Earlier images' bootguard arms this update and wants /usr/bin/agenticlinux-bootguard:
# see bootguard/README.md, "Upgrading from the former name".
RUN systemctl enable bootguard-boot.service \
                     bootguard-check.service \
                     bootguard-arm.service \
                     stateguard.socket \
                     stateguard-deployment.service \
                     stateguard-deployment-sync.service

RUN bootc container lint

FROM ${RECHUNKER} AS rechunk
ARG VARIANT=base
ARG VERSION=
RUN --mount=type=bind,from=image,target=/rootfs \
    --mount=type=bind,source=rechunk.sh,target=/tmp/rechunk.sh \
    VARIANT="$VARIANT" VERSION="$VERSION" /tmp/rechunk.sh

FROM scratch AS chunked
COPY --from=rechunk /out /

FROM image
