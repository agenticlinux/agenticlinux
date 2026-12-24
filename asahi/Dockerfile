# The small system the Apple Silicon installer writes to disk (build.sh); it
# stages the chosen variant and is replaced by it. Build from the repository root.
ARG FEDORA=45
FROM quay.io/fedora/fedora-bootc:${FEDORA}
COPY build-lib.sh /tmp/
COPY asahi/setup.sh /usr/libexec/agenticlinux-setup
COPY agenticdesktop/image/rootfs/usr/libexec/agenticdesktop-growfs /usr/libexec/
COPY cloud/agenticlinux-stage.service asahi/agenticlinux-setup.service asahi/agenticlinux-relabel.service \
     /usr/lib/systemd/system/
COPY asahi/stage.conf /usr/lib/systemd/system/agenticlinux-stage.service.d/asahi.conf
COPY asahi/preset /usr/lib/systemd/system-preset/10-agenticlinux-asahi.preset
COPY usr/lib/systemd/logind.conf.d /usr/lib/systemd/logind.conf.d
COPY usr/lib/systemd/sleep.conf.d /usr/lib/systemd/sleep.conf.d
RUN --mount=type=bind,source=asahi/image.sh,target=/image.sh /image.sh
RUN bootc container lint
