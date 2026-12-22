#!/bin/bash
# As root: the whole test suite on xfs, btrfs and ext4 loop filesystems.
#   sudo env "PATH=$PATH" ci/test-filesystems.sh [FILESYSTEM...]
set -euo pipefail

if [ "$(id -u)" != 0 ]; then
  echo "run as root (see the header of this script)" >&2
  exit 1
fi
cd "$(dirname "$0")/.."

# A directory of our own inside the one given, so nothing already there is touched
base=${STATEGUARD_CI_WORK:-${TMPDIR:-/tmp}}
mkdir -p "$base"
work=$(mktemp -d "$base/stateguard-fs.XXXXXX")
# mktemp makes it private; the tests run as other users inside the mounts
chmod 755 "$work"
mounted=()
loops=()

# Never changes the exit status: a failed cleanup is only reported.
# shellcheck disable=SC2317,SC2329
cleanup() {
  local rc=$? m l
  set +e
  for m in "${mounted[@]}"; do umount "$m" 2>/dev/null || umount -l "$m" || echo "could not unmount $m" >&2; done
  for l in "${loops[@]}"; do losetup -d "$l" 2>/dev/null || echo "could not detach $l" >&2; done
  rm -rf --one-file-system "$work" || echo "could not remove $work" >&2
  exit "$rc"
}
trap cleanup EXIT

filesystems=("$@")
[ ${#filesystems[@]} -gt 0 ] || filesystems=(xfs btrfs ext4)
status=0

for fs in "${filesystems[@]}"; do
  echo "=== $fs ==="
  img=$work/$fs.img
  mnt=$work/mnt-$fs
  truncate -s 3G "$img"
  loop=$(losetup --find --show "$img")
  loops+=("$loop")
  case $fs in
    xfs) mkfs.xfs -q -f -m reflink=1 "$loop" ;;
    btrfs) mkfs.btrfs -q -f "$loop" ;;
    ext4) mkfs.ext4 -q -F "$loop" ;;
    *) echo "unknown filesystem $fs" >&2; exit 1 ;;
  esac
  mkdir -p "$mnt"
  mount "$loop" "$mnt"
  mounted+=("$mnt")
  mkdir -p "$mnt/test" "$mnt/public"
  chmod 755 "$mnt/public"
  extra=()
  case $fs in
    xfs | btrfs) extra=(STATEGUARD_REQUIRE_REFLINK=1) ;;
    ext4) extra=(STATEGUARD_REQUIRE_NO_CLONE=1) ;;
  esac
  if ! env "${extra[@]}" STATEGUARD_TEST_DIR="$mnt/test" STATEGUARD_PUBLIC_DIR="$mnt/public" \
    STATEGUARD_REQUIRE_ROOT_TESTS=1 STATEGUARD_REQUIRE_ACL_TESTS=1 \
    cargo test --locked -- --nocapture --test-threads=4; then
    echo "FAILED on $fs" >&2
    status=1
  fi
  umount "$mnt"
  unset 'mounted[-1]'
  losetup -d "$loop"
  unset 'loops[-1]'
done
exit $status
