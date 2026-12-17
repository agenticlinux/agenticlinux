#!/bin/bash
# Downloads the OpenShell CLI and gateway RPMs for this architecture into $1, from
# the newest release that has both, checked against the release's checksum file
# (the same download as the repository's build.sh makes, without the policy prover).
set -euo pipefail

dest=${1:?usage: fetch-openshell.sh <dir>}
url=https://github.com/NVIDIA/OpenShell/releases
arch=$(uname -m)

# release_tags: the release tags, newest first. Retried: GitHub has had outages
# of minutes in the middle of builds.
tags=
for i in $(seq 12); do
  tags=$(git ls-remote --tags --refs --sort=-v:refname "${url%/releases}.git" |
    sed -n 's|.*refs/tags/\(v[0-9.]*\)$|\1|p') && [ -n "$tags" ] && break
  echo "listing the OpenShell releases failed ($i/12)" >&2
  [ "$i" -lt 12 ] && sleep $((i < 3 ? i * 20 : 60))
done
[ -n "$tags" ]

mkdir -p "$dest"
cd "$dest"
tag=
for t in $tags; do
  curl -fsL --retry 12 --retry-delay 20 --retry-all-errors -o sums \
    "$url/download/$t/openshell-checksums-sha256.txt" || continue
  grep -E " openshell(-gateway)?-[0-9][^ ]*\.$arch\.rpm$" sums > rpms.sums || true
  if [ "$(wc -l < rpms.sums)" = 2 ]; then
    tag=$t
    break
  fi
done
[ -n "$tag" ]
while read -r _ f; do
  curl -fsSL --retry 12 --retry-delay 20 --retry-all-errors -O "$url/download/$tag/$f"
done < rpms.sums
sha256sum -c rpms.sums
rm -f sums rpms.sums
echo "OpenShell $tag"
