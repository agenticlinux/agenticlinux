#!/bin/bash
# Runs inside the image build: masks the units a VM that only runs rootless podman
# and the OpenShell gateway has no use for, and the timers that would wake it.
# Only units that exist are masked.
set -euo pipefail

units=(
  firewalld.service chronyd.service auditd.service sssd.service sssd-kcm.socket ModemManager.service
  avahi-daemon.service avahi-daemon.socket irqbalance.service mdmonitor.service
  lvm2-monitor.service lvm-devices-import.service lvm-devices-import.path lvm2-lvmpolld.socket dm-event.socket
  clevis-luks-askpass.path udisks2.service systemd-oomd.service systemd-oomd.socket
  systemd-homed.service systemd-homed-activate.service systemd-pstore.service systemd-tpm2-clear.service
  systemd-confext.service systemd-sysext.service rpmdb-rebuild.service selinux-autorelabel-mark.service
  authselect-apply-changes.service kdump.service rpcbind.service rpcbind.socket nfs-client.target
  multipathd.service multipathd.socket zram-swap.service systemd-zram-setup@.service
  fstrim.timer dnf-makecache.timer dnf5-makecache.timer logrotate.timer raid-check.timer
  rpm-ostree-countme.timer bootc-fetch-apply-updates.timer bootc-fetch-apply-updates.service
  bootloader-update.service rpm-ostreed.service rpm-ostreed-automatic.timer
  systemd-sysupdate-notify-bootctl.socket systemd-sysupdate-notify-pcrlock.socket systemd-sysupdate-notify-sysext.socket
  systemd-report.socket systemd-report-basic.socket systemd-report-cgroup.socket systemd-report-files.socket
  systemd-report-sign-plain.socket systemd-report-sign-tpm2.socket systemd-report-sign-tsm.socket
  kmsconvt@.service
  atomic-update-ca-trust.service ldconfig.service systemd-hwdb-update.service systemd-binfmt.service
  proc-sys-fs-binfmt_misc.mount proc-sys-fs-binfmt_misc.automount systemd-journal-catalog-update.service
  bootc-generic-growpart.service
  systemd-vconsole-setup.service
)
for u in "${units[@]}"; do
  if systemctl list-unit-files "$u" --no-legend 2>/dev/null | grep -q .; then
    systemctl mask "$u"
  else
    echo "no such unit, not masked: $u"
  fi
done

# Nothing in the VM needs the graphical target, and it is one more unit to order
systemctl set-default multi-user.target

# The packaged units wait for the network (cloud-init's stage that writes the keys
# and creates the user, and sshd): the seed is a local disk, and a client needs
# sshd first. An empty After= in a drop-in does not remove the packaged lines, so
# the units are copied to /etc without them.
install -d /etc/systemd/system
sed -e '/^After=systemd-networkd-wait-online.service$/d' -e '/^After=NetworkManager.service$/d' \
    -e '/^After=NetworkManager-wait-online.service$/d' \
    /usr/lib/systemd/system/cloud-init-network.service > /etc/systemd/system/cloud-init-network.service
sed -e 's/^After=network.target sshd-keygen.target$/After=sshd-keygen.target/' \
    /usr/lib/systemd/system/sshd.service > /etc/systemd/system/sshd.service
if grep -q 'NetworkManager' /etc/systemd/system/cloud-init-network.service ||
   grep -q 'network.target' /etc/systemd/system/sshd.service; then
  echo 'the packaged units changed: update the sed lines' >&2
  exit 1
fi
