#!/bin/bash
# Runs inside the image build: replaces the base image's initramfs (111 MB: lvm, crypt,
# tpm2, clevis, fips, network, every driver) by one with what a virtio or NVMe guest on
# an xfs root needs. Same dracut as the base image's (ostree and bootc modules).
set -euo pipefail

kvers=(/usr/lib/modules/*/)
[ "${#kvers[@]}" = 1 ] || { echo "expected one kernel, found: ${kvers[*]}" >&2; exit 1; }
kver=$(basename "${kvers[0]}")
export DRACUT_NO_XATTR=1 HOME=/tmp
# /root is a dangling symlink during the build
mkdir -p /var/roothome
# The base image's dracut.conf.d adds lvm, crypt, fips, tpm2, clevis and nss-softokn
# whatever is asked for, so they are omitted by name too.
omit="nss-softokn fips fips-crypto-policies network-manager network net-lib kernel-network-modules
  clevis clevis-pin-file clevis-pin-null clevis-pin-sss clevis-pin-tang clevis-pin-tpm2 crypt crypt-lib
  dm lvm mdraid nvdimm btrfs i18n dbus dbus-broker modsign systemd-pcrextend systemd-battery-check
  tpm2-tss kernel-modules-extra nfs iscsi multipath plymouth qemu qemu-net lunmask resume hwdb
  terminfo memstrack systemd-cryptsetup"
modules="bash systemd systemd-initrd systemd-udevd systemd-modules-load systemd-tmpfiles systemd-sysctl
  dracut-systemd ostree bootc fs-lib kernel-modules rootfs-block udev-rules usrmount base shutdown"
drivers="virtio_pci virtio_blk virtio_scsi virtio_mmio virtio_ring nvme ahci sd_mod xfs overlay erofs loop vfat fat"
# shellcheck disable=SC2086
dracut --reproducible --no-hostonly --no-hostonly-cmdline --no-early-microcode \
  --omit "$omit" --modules "$modules" --drivers "$drivers" --tmpdir /tmp --kver "$kver" -f /tmp/initramfs.img
[[ $(lsinitrd /tmp/initramfs.img) == *system.conf.d/10-agenticlinux-mounts.conf* ]]
install -m 0600 /tmp/initramfs.img "/usr/lib/modules/$kver/initramfs.img"
rm -rf /tmp/initramfs.img /var/roothome
