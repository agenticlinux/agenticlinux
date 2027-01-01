# The AgenticDesktop guest image: the distribution's bootc image with cloud-init, rootless
# podman and the OpenShell CLI and gateway, trimmed to boot in seconds. build.sh
# installs it into an xfs, UEFI disk with bootc (qcow2); see README.md. Build from
# build.sh, which passes the --build-contexts for guest/ and the repository root.
ARG BOOTC=quay.io/fedora/fedora-bootc:45

# The OpenShell RPMs, downloaded and checked
FROM ${BOOTC} AS openshell
RUN --mount=type=bind,from=repo,source=dnf-install.sh,target=/dnf-install.sh /dnf-install.sh git-core
COPY fetch-openshell.sh /
RUN /fetch-openshell.sh /rpms

# The Dashboard, as in the main Dockerfile
FROM quay.io/ai-openshell/console:0.1.6@sha256:192db97497b80e2ed4122a4cb138bc957332b47db783c62d04121776030ee8d6 AS openshell-console

FROM ${BOOTC} AS build
# podman and what it needs are in the base image already; named so that the build
# fails when a release drops one
RUN --mount=type=bind,from=repo,source=dnf-install.sh,target=/dnf-install.sh \
    --mount=type=bind,from=openshell,source=/rpms,target=/rpms \
    /dnf-install.sh --setopt=install_weak_deps=False cloud-init podman crun conmon netavark aardvark-dns \
      passt shadow-utils sudo /rpms/*.rpm
# Unused by a VM that only runs rootless podman, about a third of the tree: firmware,
# microcode, user-mode emulators, the AWS SDK, directory-service and file-sharing clients
RUN dnf remove -y '*-firmware' linux-firmware-whence 'qemu-user-static*' microcode_ctl \
      python3-botocore python3-boto3 python3-s3transfer \
      sssd-ad sssd-ipa sssd-krb5 sssd-ldap sssd-nfs-idmap sssd-common sssd-common-pac sssd-krb5-common \
      'samba-*' libsmbclient
COPY rootfs/ /
COPY --from=openshell-console /usr/local/bin/console /usr/bin/openshell-console
COPY --from=openshell-console /srv/static /usr/share/openshell-console
COPY --from=repo usr/share/licenses/openshell-console/LICENSE /usr/share/licenses/openshell-console/LICENSE
COPY --chmod=0755 --from=guest provision.sh /usr/lib/agenticdesktop/provision.sh
# vmmbox's mount point for a macOS home; see the main Dockerfile
COPY --from=repo usr/lib/tmpfiles.d/agenticlinux-users.conf /usr/lib/tmpfiles.d/
# cloud-init's units (after trim-units.sh), /Users and the system groups
RUN --mount=type=bind,source=trim-units.sh,target=/trim-units.sh \
    --mount=type=bind,from=repo,source=cloud/prepare.sh,target=/prepare.sh \
    /trim-units.sh && /prepare.sh && \
    systemctl --global preset podman.socket openshell-gateway.service agenticdesktop-gateway-register.service && \
    systemctl --global is-enabled podman.socket openshell-gateway.service agenticdesktop-gateway-register.service
# No boot menu: the entry boots at once
RUN sed -i -e 's/^set timeout=1$/set timeout=0/' -e 's/^set timeout_style=menu$/set timeout_style=hidden/' \
      /usr/lib/bootupd/grub2-static/grub-static-pre.cfg && \
    grep -q '^set timeout=0$' /usr/lib/bootupd/grub2-static/grub-static-pre.cfg
# Before the initramfs, which takes a copy
COPY --from=repo usr/lib/systemd/system.conf.d/10-agenticlinux-mounts.conf /usr/lib/systemd/system.conf.d/
RUN --mount=type=bind,source=initramfs.sh,target=/initramfs.sh /initramfs.sh
# A deployed file is dated 1970, so Python would take every .pyc for outdated and cloud-init compile its modules
RUN python3 -m compileall -qf -j0 --invalidation-mode unchecked-hash /usr/lib/python3.* /usr/lib64/python3.*
# dnf leaves caches and logs in /var and /tmp (bootc container lint warns about them)
RUN dnf clean all && rm -rf /var/cache/* /var/lib/dnf /var/log/* /tmp/* /tmp/.[!.]*
# No manuals or translations on a machine that is only ever used through ssh and commands
RUN rm -rf /usr/share/doc /usr/share/man /usr/share/info && \
    find /usr/share/locale -mindepth 1 -maxdepth 1 ! -name 'en*' ! -name locale.alias -exec rm -rf {} +

# File capabilities (newuidmap's) are set again from the rpmdb: the repacking below drops them
RUN --mount=type=bind,from=repo,source=setcap-from-rpmdb.sh,target=/setcap-from-rpmdb.sh /setcap-from-rpmdb.sh
RUN bootc container lint

# The finished tree repacked into a few layers of ostree objects (rechunk.sh). bootc keeps
# every layer of the image it installs: from the base image's layers what a later layer
# removes (firmware, emulators) would stay on the disk, and one plain layer of 2 GB takes
# bootc a quarter of an hour to import. build.sh writes this stage out as an OCI layout.
FROM ${BOOTC} AS rechunk
RUN --mount=type=bind,from=build,target=/rootfs \
    --mount=type=bind,from=repo,source=rechunk.sh,target=/tmp/rechunk.sh \
    /tmp/rechunk.sh

FROM scratch AS chunked
COPY --from=rechunk /out /
