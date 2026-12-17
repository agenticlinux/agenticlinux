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

FROM ${BOOTC} AS build
# podman and what it needs are in the base image already; named so that the build
# fails when a release drops one
RUN --mount=type=bind,from=repo,source=dnf-install.sh,target=/dnf-install.sh \
    --mount=type=bind,from=openshell,source=/rpms,target=/rpms \
    /dnf-install.sh --setopt=install_weak_deps=False cloud-init podman crun conmon netavark aardvark-dns \
      passt shadow-utils sudo /rpms/*.rpm
# What a VM that only runs rootless podman never uses, and that is about a third of the tree:
# device firmware, CPU microcode, the user-mode emulators, the AWS SDK that came with the
# cloud tools, and the directory-service and file-sharing clients
RUN dnf remove -y '*-firmware' linux-firmware-whence 'qemu-user-static*' microcode_ctl \
      python3-botocore python3-boto3 python3-s3transfer \
      sssd-ad sssd-ipa sssd-krb5 sssd-ldap sssd-nfs-idmap sssd-common sssd-common-pac sssd-krb5-common \
      'samba-*' libsmbclient
COPY rootfs/ /
COPY --chmod=0755 --from=guest provision.sh /usr/lib/agenticdesktop/provision.sh
# vmmbox's mount point for a macOS home; see the main Dockerfile
COPY --from=repo usr/lib/tmpfiles.d/agenticlinux-users.conf /usr/lib/tmpfiles.d/
RUN ln -s var/Users /Users
# The package leaves some units disabled (cloud-init-network on Fedora 45) and
# names them differently on other releases: enable whichever exist
RUN --mount=type=bind,source=trim-units.sh,target=/trim-units.sh /trim-units.sh && \
    for u in cloud-init-local cloud-init-main cloud-init-network cloud-init cloud-config cloud-final; do \
      systemctl list-unit-files "$u.service" --no-legend | grep -q . || continue; \
      systemctl enable "$u.service" || exit 1; \
    done && \
    systemctl --global preset podman.socket openshell-gateway.service agenticdesktop-gateway-register.service && \
    systemctl --global is-enabled podman.socket openshell-gateway.service agenticdesktop-gateway-register.service
# No boot menu: the entry boots at once
RUN sed -i -e 's/^set timeout=1$/set timeout=0/' -e 's/^set timeout_style=menu$/set timeout_style=hidden/' \
      /usr/lib/bootupd/grub2-static/grub-static-pre.cfg && \
    grep -q '^set timeout=0$' /usr/lib/bootupd/grub2-static/grub-static-pre.cfg
RUN --mount=type=bind,source=initramfs.sh,target=/initramfs.sh /initramfs.sh
# useradd finds system groups only in /etc/group, not in /usr/lib/group
RUN for g in audio video render; do \
      grep -q "^$g:" /etc/group || getent group "$g" >> /etc/group || exit 1; \
    done
# dnf leaves caches and logs in /var and /tmp (bootc container lint warns about them)
RUN dnf clean all && rm -rf /var/cache/* /var/lib/dnf /var/log/* /tmp/* /tmp/.[!.]*
# No manuals or translations on a machine that is only ever used through ssh and commands
RUN rm -rf /usr/share/doc /usr/share/man /usr/share/info && \
    find /usr/share/locale -mindepth 1 -maxdepth 1 ! -name 'en*' ! -name locale.alias -exec rm -rf {} +

# File capabilities (newuidmap's, which rootless podman needs) are set again from the rpmdb:
# the base image keeps them in ostree's metadata, which the repacking below would drop
RUN rpm -qa --qf '[%{FILECAPS}\t%{FILENAMES}\n]' | grep -v -e '^(none)' -e $'^\t' | \
      while IFS=$'\t' read -r cap f; do if [ -e "$f" ]; then setcap "$cap" "$f"; fi; done && \
    [[ $(getcap /usr/bin/newuidmap) == *cap_setuid* ]]
RUN bootc container lint

# The finished tree repacked into a few layers of ostree objects (rechunk.sh). bootc keeps
# every layer of the image it installs: from the base image's layers what a later layer
# removes (firmware, emulators) would stay on the disk, and one plain layer of 2 GB takes
# bootc a quarter of an hour to import. build.sh writes this stage out as an OCI layout.
FROM ${BOOTC} AS rechunk
RUN --mount=type=bind,from=build,target=/rootfs \
    --mount=type=bind,source=rechunk.sh,target=/tmp/rechunk.sh \
    /tmp/rechunk.sh

FROM scratch AS chunked
COPY --from=rechunk /out /
