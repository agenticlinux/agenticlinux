# shellcheck shell=bash
# Sourced by build.sh and asahi/image.sh, under set -euxo pipefail.

# Run a command up to 12 times, waiting 20 s, 40 s, then a minute between tries:
# ten minutes in all. Four minutes of 20 s tries was not enough for a GitHub
# outage that failed two builds (git ls-remote of NVIDIA/OpenShell).
retry() {
  local i
  for i in $(seq 12); do
    "$@" && return
    echo "${*:1:2} failed ($i/12)" >&2
    [ "$i" -lt 12 ] && sleep $((i < 3 ? i * 20 : 60))
  done
  return 1
}

# Patient retries: GitHub Releases has had multi-minute outages mid-build
curl() { command curl -fsSL --retry 12 --retry-delay 20 --retry-all-errors "$@"; }
# And dnf the same. Its own retries are immediate and per mirror, so a stall
# on a single-host repository (nvidia.github.io fed one package at under 1000
# bytes/s for 30 s, four times in a row) fails the transaction. Nothing is
# installed until every package has downloaded, so re-running is safe.
#
# RPM Fusion's vlc-plugins-freeworld and libheif-freeworld are never installed.
# Each is built against one release of the package it extends the day that comes
# out, and EPEL's follows days to weeks later. vlc-plugins-freeworld then
# requires a vlc-libs nothing provides (CentOS's multimedia group names it, so
# kde-desktop failed however often it was retried), and libheif-freeworld 1.23.6
# a libheif that EPEL has at 1.23.7 (kf6-kimageformats: every centos-kde build).
# They also supplement those packages, so once EPEL catches up any transaction
# would pull them in: they are excluded from all of them, and the image is the
# same whichever repository is ahead.
#
# A failed attempt also drops the cached repository metadata. dnf keeps what it
# downloaded for the rest of the build, so a retry plans the same transaction
# again, and when the metadata is stale that fails the same way every time: one
# build's was from before Fedora replaced fzf 0.74.4 with 0.74.5, every mirror
# answered 404 for 0.74.4, and all 12 attempts asked for it again while the
# other builds, minutes apart, found 0.74.5. The output goes to stderr: callers
# capture stdout.
dnf_try() {
  command dnf --exclude=vlc-plugins-freeworld --exclude=libheif-freeworld "$@" && return
  command dnf clean metadata >&2 || true
  return 1
}
dnf() { retry dnf_try "$@"; }

# For a variant that brings its own kernel. protect_running_kernel: the build
# host may be running the base's.
remove_stock_kernel() {
  # shellcheck disable=SC2046
  dnf -y --setopt=protect_running_kernel=false remove $(rpm -qa 'kernel' 'kernel-core' 'kernel-modules*')
}
# KVER, from the one kernel installed. The modules directory ends in +16k or
# +64k, which is what dracut takes.
installed_kernel() {
  local kernels=(/usr/lib/modules/*/)
  [ "${#kernels[@]}" = 1 ] || { echo "expected one kernel, found: ${kernels[*]}" >&2; exit 1; }
  KVER=$(basename "${kernels[0]}")
  # shellcheck disable=SC2034 # read by build.sh
  kv="" kr=""
}

# Needs RELEASE (Fedora's); build.sh also sets desktop.
install_16k() {
  # Fedora's kernel is replaced by kernel-16k, with the Asahi project's
  # platform packages (firmware, m1n1 and U-Boot updaters, Mesa, audio), as in
  # its own images
  curl -o /etc/yum.repos.d/asahi-bootstrap.repo \
    "https://copr.fedorainfracloud.org/coprs/g/asahi/fedora-remix-branding/repo/fedora-${RELEASE}/group_asahi-fedora-remix-branding-fedora-${RELEASE}.repo"
  dnf -y install asahi-repos
  rm /etc/yum.repos.d/asahi-bootstrap.repo # asahi-repos has the same repository
  # U-Boot outranks Fedora's, but dnf ignores that for installed packages (pins below)
  sed -i 's/^priority=.*/priority=5/' /usr/share/dnf5/repos.d/group_asahi-u-boot.repo
  remove_stock_kernel
  platform="asahi-platform-metapackage asahi-platform-metapackage-core asahi-platform-metapackage-mesa asahi-platform-metapackage-audio"
  [ "${desktop:-}" != kde ] || platform="$platform asahi-platform-metapackage-plasma"
  # shellcheck disable=SC2086
  dnf -y install $platform alsa-ucm-asahi fedora-asahi-remix-scripts asahi-bless tiny-dfr grub2-efi-aa64-modules \
    uboot-images-armv8 asahi-fwupdate dracut-asahi update-m1n1 aajohan-comfortaa-fonts
  # Pin what is installed to each Asahi repository's newest build (U-Boot, kernel tools)
  rpm -qa --qf '%{NAME}\n' | sort -u > /tmp/installed.names
  for repo in kernel u-boot; do
    pins=$(dnf -q repoquery --repo="copr:copr.fedorainfracloud.org:group_asahi:$repo" --latest-limit=1 \
        --qf '%{name} %{epoch}:%{version}-%{release}.%{arch}\n' |
      awk 'NR==FNR{have[$1]=1;next} ($1 in have) && $2 !~ /\.src$/ {print $1"-"$2}' /tmp/installed.names -)
    # shellcheck disable=SC2086
    [ -z "$pins" ] || dnf -y install --allowerasing $pins
  done
  rm /tmp/installed.names
  # U-Boot loads EFI/BOOT/BOOTAA64.EFI, which wants grubaa64.efi beside it, as
  # the Asahi installer lays it out; Fedora's is only under EFI/fedora
  for efidir in /usr/lib/efi/grub2/*/EFI; do
    install -Dm644 "$efidir/fedora/grubaa64.efi" "$efidir/BOOT/grubaa64.efi"
  done
  # bootc has no /boot/dtb, and its files have no mtime: gzip would warn and
  # update-m1n1 exit
  # shellcheck disable=SC2016
  printf '%s\n' 'DTBS=/usr/lib/modules/${KVER:-$(uname -r)}/dtb' \
    'gzip() { command gzip -n "$@"; }' >> /etc/sysconfig/update-m1n1
  installed_kernel
}

# For the kernel installed_kernel found
build_initramfs() {
  dracut --no-hostonly --kver "$KVER" --reproducible --add ostree --tmpdir /tmp -f /tmp/initramfs.img
  install -m600 /tmp/initramfs.img "/usr/lib/modules/$KVER/initramfs.img"
}
