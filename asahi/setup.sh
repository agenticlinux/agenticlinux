#!/bin/bash
# First boot of the installer's image, on tty1: network and user, then the chosen
# variant is staged and booted. It asks nothing if a user was added to the image.
set -euo pipefail

state=/var/lib/agenticlinux
mkdir -p "$state" /run/agenticlinux/esp
# kernel messages would draw over the questions
dmesg -n 1
# With no /efi, the ESP's automount only fails; the mask carries over to the variant
systemctl -q mask efi.automount
/usr/libexec/agenticdesktop-growfs --fs-only

# The installer's choices differ only in this file on the ESP
uuid=$(tr -d '\0' 2>/dev/null < /proc/device-tree/chosen/asahi,efi-system-partition || true)
if [ -n "$uuid" ]; then
  esp=/dev/disk/by-partuuid/$uuid
else # a UEFI VM
  disk=$(lsblk -no PKNAME "$(findmnt -nvo SOURCE /sysroot)")
  esp=$(lsblk -lnpo NAME,PARTTYPE "/dev/$disk" |
    awk '$2 == "c12a7328-f81f-11d2-ba4b-00a0c93ec93b" { print $1; exit }')
fi
mount -o ro "$esp" /run/agenticlinux/esp
image=$(cat /run/agenticlinux/esp/agenticlinux/image)
umount /run/agenticlinux/esp

users() { awk -F: '$3 >= 1000 && $3 < 60000 { print $1 }' /etc/passwd; }
first_user() { users | sed -n 1p; }

connect() {
  echo "Waiting for the network..."
  nm-online -s -q -t 60 || true
  until nm-online -q -t 10; do
    echo "No network connection. Plug in a cable, or choose a Wi-Fi network."
    read -rp "Press Enter for the Wi-Fi list " _
    nmtui-connect || true
  done
}

# ask <prompt> <default> <command...>: run the command with the answer, until it succeeds
ask() {
  local prompt=$1 default=$2 answer
  shift 2
  while :; do
    read -rp "$prompt [$default]: " answer
    "$@" "${answer:-$default}" && return
  done
}

add_user() {
  local user full
  # useradd finds system groups only in /etc/group, not in /usr/lib/group
  grep -q '^wheel:' /etc/group || getent group wheel >> /etc/group
  while :; do
    read -rp "Your full name: " full
    read -rp "User name: " user
    [[ $user =~ ^[a-z_][a-z0-9_-]*$ ]] && useradd -m -G wheel -c "$full" "$user" && return
    echo "Use lower-case letters, digits, - and _, and a name that is not taken."
  done
}

# The desktops' first-run wizards would ask for a user and settings again
skip_wizards() {
  local user=$1 home
  home=$(getent passwd "$user" | cut -d: -f6)
  # An added user may have no home, or only .ssh in it. cp -a would give the
  # home the mode of /etc/skel
  [ -d "$home" ] || mkdir -m 700 "$home"
  cp -Rn /etc/skel/. "$home"
  mkdir -p "$home/.config"
  echo yes > "$home/.config/gnome-initial-setup-done"
  touch "$home/.config/cosmic-initial-setup-done" /etc/plasma-setup-done
  chown -R "$user:" "$home"
  restorecon -R "$home"
}

user=$(first_user)
if [ -e "$state/asking" ] || [ -z "$user" ]; then
  # asking: an interrupted setup asks again
  touch "$state/asking"
  printf '\nWelcome to AgenticLinux. A few questions, then %s is downloaded.\n\n' "${image##*:}"
  ask "Keyboard layout" us localectl set-keymap
  connect
  ask "Time zone, such as Europe/Dublin" UTC timedatectl set-timezone
  ask "Computer name" agenticlinux hostnamectl set-hostname
  [ -n "$user" ] || add_user
  user=$(first_user)
  until passwd "$user"; do :; done
  mv "$state/asking" "$state/asked"
elif [ -e "$state/asked" ]; then
  connect
else
  # nobody may be at the console: ssh is the way in
  echo "Found the user $user: setting up without questions."
  systemctl enable --now sshd.service
fi
while read -r u; do
  skip_wizards "$u"
done < <(users)

printf '\nDownloading %s (about 6 GB). The computer restarts into it when done.\n\n' "$image"
echo "IMAGE=$image" > /run/agenticlinux/stage.env
# cloud/'s unit, on this console and with that image (stage.conf)
until systemctl start --wait agenticlinux-stage.service; do
  # maybe a network without internet: offer another, or retry after a minute
  if read -t 60 -rp "The download failed. Press Enter to choose another network, or wait a minute to try again. " _; then
    nmtui-connect || true
  elif [ $? -le 128 ]; then # no input, as opposed to a timeout
    sleep 60
  fi
  echo
done
touch "$state/staged"
systemctl reboot
