#!/bin/bash
# The contents of the installer's image; run by Dockerfile.
set -euxo pipefail

export HOME=/tmp
# shellcheck source=build-lib.sh
. /tmp/build-lib.sh
# shellcheck disable=SC1091,SC2034 # read by install_16k
RELEASE=$(. /usr/lib/os-release; echo "$VERSION_ID")
install_16k
# the Wi-Fi firmware is the Mac's own, from the ESP
dnf -y install NetworkManager-wifi NetworkManager-tui wpa_supplicant wireless-regdb
# kmscon would take tty1 from the setup
dnf -y remove kmscon
# firmware for hardware no Mac has
# shellcheck disable=SC2046
dnf -y remove $(rpm -qa --qf '%{NAME}\n' 'amd*-firmware' 'intel*-firmware' 'nvidia*-firmware')
# dracut takes /root, a dangling link into /var during a build
mkdir -p /var/roothome
build_initramfs

# for this image only: the variant has its own defaults
systemctl disable sshd.service bootc-fetch-apply-updates.timer rpm-ostree-countme.timer
systemctl mask systemd-firstboot.service systemd-homed-firstboot.service
systemctl enable getty@tty1.service NetworkManager.service \
  agenticlinux-relabel.service agenticlinux-setup.service
# bootc-dev/bootc#2402: an automounted /boot loses the staged image
ln -s /dev/null /etc/systemd/system/boot.automount

dnf clean all
rm -rf /var/cache /var/lib/dnf /var/log/* /run/dnf /tmp/* /tmp/.[!.]*
