#!/bin/bash
# The base images keep file capabilities (newuidmap's, which rootless podman
# needs) in ostree's own metadata, which BuildKit does not apply, so the
# repacking in rechunk.sh would drop them. Set them again from the rpmdb.
set -euo pipefail

rpm -qa --qf '[%{FILECAPS}\t%{FILENAMES}\n]' | grep -v -e '^(none)' -e $'^\t' |
  while IFS=$'\t' read -r cap f; do
    if [ -e "$f" ]; then setcap "$cap" "$f"; fi
  done
[[ $(getcap /usr/bin/newuidmap) == *cap_setuid* ]]
