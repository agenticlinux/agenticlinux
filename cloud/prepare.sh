#!/bin/bash
# Image build steps the cloud image and the AgenticDesktop image share (run in
# the Dockerfile, after cloud-init is installed).
set -euo pipefail

# The package leaves some units disabled (cloud-init-network on Fedora 45) and
# names them differently on other releases: enable whichever exist
for u in cloud-init-local cloud-init-main cloud-init-network cloud-init cloud-config cloud-final; do
  systemctl list-unit-files "$u.service" --no-legend | grep -q . || continue
  systemctl enable "$u.service"
done
systemctl is-enabled cloud-init-local.service cloud-final.service

# vmmbox's mount point for a macOS home (the tmpfiles entry makes /var/Users)
ln -s var/Users /Users

# useradd finds system groups only in /etc/group, not in /usr/lib/group
for g in audio video render; do
  grep -q "^$g:" /etc/group || getent group "$g" >> /etc/group
done
