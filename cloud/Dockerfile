# The image of the cloud-init qcow2 (cloud/build.sh): the distribution's bootc
# image plus cloud-init, which a NoCloud host seeds the account and SSH key
# through, and a service that stages IMAGE once cloud-init has finished; it
# replaces this system at the next boot. Build from the repository root.
ARG BOOTC=quay.io/fedora/fedora-bootc:45
FROM ${BOOTC}
ARG IMAGE
RUN --mount=type=bind,source=dnf-install.sh,target=/dnf-install.sh /dnf-install.sh cloud-init
COPY cloud/agenticlinux-stage.service /usr/lib/systemd/system/
COPY cloud/stage-hint.sh /etc/profile.d/agenticlinux-stage.sh
COPY cloud/cloud-final-stage.conf /usr/lib/systemd/system/cloud-final.service.d/10-agenticlinux-stage.conf
# The distribution's update timer is on: it must not restart this system either
COPY usr/lib/systemd/system/bootc-fetch-apply-updates.service.d /usr/lib/systemd/system/bootc-fetch-apply-updates.service.d
RUN sed -i "s|@IMAGE@|$IMAGE|" /usr/lib/systemd/system/agenticlinux-stage.service
# vmmbox's mount point for a macOS home; see the main Dockerfile
COPY usr/lib/tmpfiles.d/agenticlinux-users.conf /usr/lib/tmpfiles.d/
# cloud-init's units, /Users and the system groups
RUN --mount=type=bind,source=cloud/prepare.sh,target=/prepare.sh /prepare.sh
# bootc-dev/bootc#2402: gpt-auto's idle-unmounting /boot automount leaves the
# staged image unfinalized at shutdown
RUN ln -s /dev/null /etc/systemd/system/boot.automount
RUN bootc container lint
