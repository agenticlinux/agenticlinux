#!/bin/bash
# Install from Ubuntu's own sources only: the runner's third-party ones can
# answer 403, which fails the update. Update first, as stale lists 404; no
# Recommends, to fetch only what is asked for.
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
for i in 1 2 3; do
  # Azure's resolver can time out on *.ubuntu.com for hours: use a public one then
  timeout 30 getent hosts archive.ubuntu.com >/dev/null ||
    sudo resolvectl dns eth0 1.1.1.1 8.8.8.8 || true
  sudo apt-get "${opts[@]}" update &&
    sudo apt-get "${opts[@]}" install -y --no-install-recommends "$@" && exit
  [ "$i" -lt 3 ] || exit 1
  sleep 30
done
