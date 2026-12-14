#!/bin/bash
# apt-get update and install from Ubuntu's own sources only. A hosted runner
# also carries third-party sources (packages.microsoft.com and others) that
# nothing here installs from, and apt-get update fails when any one of them
# does: packages.microsoft.com answered 403 for three attempts in a row, so
# the whole step failed on a repository it never needed.
set -euo pipefail

parts=$(mktemp -d)
trap 'rm -rf "$parts"' EXIT
found=0
for f in /etc/apt/sources.list /etc/apt/sources.list.d/*; do
  [ -f "$f" ] || continue
  # Comments count for nothing: Ubuntu's own sources.list only points at ubuntu.sources
  if grep -vE '^[[:space:]]*#' "$f" | grep -qE 'ubuntu\.com|apt-mirrors\.txt'; then
    cp "$f" "$parts/$(basename "$f")"
    found=1
  fi
done
if [ "$found" -eq 0 ]; then
  echo "no Ubuntu apt source found under /etc/apt" >&2
  exit 1
fi

# A sourceparts file is read only if it ends in .list or .sources
opts=(-o "Dir::Etc::sourcelist=/dev/null" -o "Dir::Etc::sourceparts=$parts")
sudo apt-get "${opts[@]}" update
sudo apt-get "${opts[@]}" install -y --no-install-recommends "$@"
