# AgenticDesktop guest image

The VM that AgenticDesktop (and `vmmbox run agenticlinux:desktop`) starts: the distribution's
bootc image (`quay.io/fedora/fedora-bootc:45`) with cloud-init, rootless podman and the OpenShell
CLI and gateway, trimmed to boot fast, installed into an xfs root with UEFI boot like the other
cloud assets. An ordinary cloud-init VM: vmmbox seeds it at the first boot (user, ssh key, home
share) through NoCloud. It is not the AgenticLinux desktop, and unlike `cloud/` it never stages
another OS.

| file (per architecture) | what |
|---|---|
| `agenticlinux-desktop-<arch>.qcow2` | the disk: GPT with BIOS-boot, ESP and an xfs root, zlib-compressed qcow2, 32 GiB virtual, about 620 MB |
| `agenticlinux-desktop-<arch>.qcow2.sha256` | its checksum |

## Build and check

```sh
agenticdesktop/image/build.sh <outdir>                 # Docker only
VMMBOX=<vmmbox> agenticdesktop/image/test.sh <outdir>  # shellcheck, files, a boot through vmmbox
agenticdesktop/guest/test-provision.sh                 # provision.sh against a scratch root
env VMMBOX=<vmmbox> agenticdesktop/image/bench.sh <outdir> [n]   # boot times through vmmbox
```

`build.sh` (CI runs it on `ubuntu-24.04` and `ubuntu-24.04-arm`; `DOCKER_DEFAULT_PLATFORM=linux/arm64`
builds the other architecture, emulated):

1. `docker build` of the `Dockerfile`: the base image plus packages (`/dnf-install.sh`, as `cloud/Dockerfile`
   does), the OpenShell RPMs (`fetch-openshell.sh`, checked against the release's checksum file), the files in
   `rootfs/`, `guest/provision.sh`, `trim-units.sh` and `initramfs.sh`; then `bootc container lint`.
2. The finished tree is repacked by `rpm-ostree compose build-chunked-oci` (`rechunk.sh`) into an OCI layout.
   bootc keeps every layer of an image it installs, so without this the 636 MiB of firmware, emulators and
   libraries removed in the Dockerfile would still be on the disk from the base image's layers (1.35 GB instead
   of 0.62 GB), and one plain 2 GB layer takes bootc 15 minutes to import against 7 seconds for chunked layers.
3. `install.sh`: `bootc install to-disk --via-loopback` in a privileged container (the repository's
   `install-disk.sh` without its `docker system prune -af`; the root is xfs from `usr/lib/bootc/install`),
   with `--karg systemd.wants=sshd.service`; then `qemu-img convert -c`.

A build takes 1 to 2.5 minutes with a warm cache (x86_64, idle host), 4 to 10 without. Needs `docker`, `qemu-img` and
a host that allows `docker run --privileged` with loop devices.

`test.sh` runs shellcheck on every script, `test-provision.sh`, checks the qcow2, and boots it through
vmmbox (private `VMMBOX_HOME`, `XDG_RUNTIME_DIR` and home, the image served from 127.0.0.1;
`VARIANT=base` serves it as another variant for a vmmbox that does not know `desktop`). In the guest
(`test/guest-checks.sh`) it checks: root is xfs, SELinux enforcing, cloud-init finished with neither
warnings nor errors and is switched off for later boots, the system is `running` with no failed unit, `provision.sh` (markers, a second run
changes nothing and takes under 250 ms through sudo), `podman.socket` and the gateway user unit active,
`openshell --version`, two `podman run --rm docker.io/library/alpine echo hi` with no line but pull progress
(no warning), no failed user unit; then it prints `systemd-analyze`, the critical chain, blame and
`cloud-init analyze`, restarts the VM and checks that no cloud-init unit ran in the restart and the gateway is active again without provisioning.
Without a vmmbox or KVM only the static checks run.

## What is in it

- Packages: the base image's, plus cloud-init, the OpenShell CLI and gateway (no policy prover); podman,
  crun, conmon, netavark, aardvark-dns, passt, shadow-utils and sudo are in the base image and named in the
  Dockerfile so that the build fails if a release drops one.
- Removed: all `*-firmware` packages and `linux-firmware-whence`, `microcode_ctl`, `qemu-user-static*`,
  `python3-botocore`/`boto3`/`s3transfer`, the sssd and samba clients, `/usr/share/{doc,man,info}` and
  translations: about 0.7 GB of the 2 GB tree.
- `containers.conf.d/10-agenticdesktop.conf`: `cgroup_manager = "cgroupfs"`, `events_logger = "file"`: over a
  plain ssh command rootless podman otherwise warns that there is no systemd user session on first use.
- User units: a user preset enables `podman.socket`, `openshell-gateway.service` and a unit that registers the
  gateway with the VM's `openshell`, for every user. Drop-ins keep the state of both out of the shared home
  (`/var/lib/agenticdesktop/<uid>`) and stop the gateway from starting before `provision.sh` has made that
  directory; `user@.service` gets `XDG_CONFIG_HOME` there for every uid, so the user manager never reads units
  from the host's home.
- `/usr/lib/agenticdesktop/provision.sh`: what depends on the host user (state directories, podman storage path,
  env files, subuid/subgid, linger) and starting the units with `--no-block`; the engine runs it once per start
  over ssh with `sudo -n env VMMBOX_USER=.. provision.sh`. It prints `isolation=`, `next_boot=` (always `same`:
  the image holds what a boot applies) and `state=`. A second run writes nothing and only checks that the two units are active, and starts them if not.
- Journal in memory (8 MB; the drop-in is `99-agenticdesktop.conf` so that it sorts after the base image's
  `10-*-persistent.conf`, which would otherwise win and keep a journal on disk to flush at every boot),
  `DefaultTimeoutStopSec=8s`, sshd with keys only and an ed25519 host key.
- cloud-init runs on the first boot only. `cloud-final.service` has a drop-in that creates cloud-init's own marker
  `/etc/cloud/cloud-init.disabled` once the final stage has succeeded (the file is in the VM's disk, never in the
  image): every later boot skips all cloud-init units, which took 2 s of the way to sshd, and vmmbox does not wait for
  cloud-init in a guest that has the marker. vmmbox writes a VM's seed once, when it creates the VM, so there is no
  later seed to apply: what its `bootcmd` does on every boot (the group, the fstab line of the shared home, the sshd
  drop-in) is already in the guest's files after the first boot, and the shared home is mounted by fstab (`nofail`).
  A different host user would need a new VM (`vmmbox rm`): vmmbox does not rewrite an existing VM's seed. A first boot that failed leaves no marker and is tried again.
- `/Users` is a symlink into `/var` for vmmbox's macOS home mount (as `cloud/Dockerfile` does).

## Restart in about 8 s: what the second round of trims did

The first round (below) left a restart at about 11 to 13 s. A second round, measured on a busy host (load average
5 to 12: other jobs; every figure is larger than on an idle host), with the unchanged image and vmmbox as the baseline:

| | baseline (10 runs, load 5 to 10) | now (10 runs, load 5 to 12) |
|---|---|---|
| `agenticdesktop start` of a stopped VM, median (min to max) | 15.4 s (13.9 to 24.5) | 8.1 s (7.9 to 16.2) |
| `agenticdesktop start`, image pulled, VM created | 17.3 s (14.7 to 23.4) | 12.2 s (10.8 to 12.8) |

What each change did (guest `systemd-analyze` and `vmmbox` timings of restarts, alternating or round-robin runs, load 8 to 14;
only the differences that are larger than the spread are claimed):

| change | effect |
|---|---|
| cloud-init off after the first boot (`cloud-final.service.d`: marker file) | the chain `cloud-init-main` (1.6 to 2.4 s) -> `local` (0.3 s) -> `network` (0.2 s) before sshd is gone: userspace 6.5 s -> 4.0 s in the same VM with and without the marker |
| vmmbox: no `cloud-init status --wait` when the marker exists, and the home check in the login that proves ssh works | "ssh command ok" to "command finished" 3.5 to 6 s -> 0.2 s (it was 1.5 s on an idle host: a Python start and one more ssh login) |
| `systemd.tty.term.console=dumb` and the column/row arguments (kargs) | systemd asks the serial console for its size and terminfo (escape sequence, then a timeout) in every `systemd` it starts, 0.3 s or more each time, and agetty again: initrd 3.4 s -> 2.3 to 2.8 s, userspace 3.6 s -> 2.4 to 2.9 s |
| `modules_load=xfs` (kargs) | loading `xfs.ko` takes 1 to 2 s on this CPU (a module of 10 MB with return-thunk and ftrace patching) and the root mount waited for it: loaded at the start of the initrd it overlaps with the wait for the device: initrd 2.4 s -> 1.4 s |
| journald drop-in renamed `99-...` | the base image's `10-*-persistent.conf` had overridden the image's `Storage=volatile`: a journal on disk, and `systemd-journal-flush` (0.13 s) in the chain to `sysinit.target`; the file was inert before |
| default target `multi-user.target`, `systemd-vconsole-setup` masked | not separately measurable (a few ms each) |
| Engine: `Configuring` only when `provision.sh` reports a change | no time; a restart no longer shows "configuring" |

Tried and not kept (no difference beyond the spread, 3 to 5 runs each): `fsck.mode=skip`, `rcupdate.rcu_expedited=1`, `lsm=` without `bpf`.
`selinux=0` (5 round-robin pairs, load 8 to 9): initrd and userspace both about 0.1 to 0.4 s shorter on average, inside the spread of single runs; not adopted, SELinux stays enforcing (a switch for the owner to decide). Guest vCPUs and memory (vmmbox chooses them from the host): 16 vCPUs and 16 GiB:
kernel 1.13 s, 4 and 4 GiB: 0.84 s, 2 and 2 GiB: 0.68 s; the rest of the boot does not change with them.

## The boot chain, and what each trim did (first round)

These figures are from before the second round above (cloud-init ran at every boot, and vmmbox waited for it).

x86_64, KVM, 16 vCPUs, 16 GiB, vmmbox's QEMU 11.0.5, `vmmbox run agenticlinux:<variant> true` through a
private home, on a host with a load of 1 to 5 (an idle part of the day; at a load of 20 to 130 every
number is 2 to 4 times larger). "ssh ok" is vmmbox's `ssh command ok` counted from the QEMU spawn: vmmbox
runs `cloud-init status --wait` first, so it includes the end of cloud-init, and polls ssh in steps
of 0.48 s (the values come in multiples of that). Guest times are `systemd-analyze`.

| | ssh ok | before the kernel | kernel + initrd + userspace |
|---|---|---|---|
| `cloud/Dockerfile` image, restart (3 runs) | 15.4 to 15.9 s | 3.7 to 4.3 s | 1.45 + 3.4 + 5.8 to 6.3 s |
| `cloud/Dockerfile` image, fresh VM | 19.8 s (then 3 GB of staging) | 6.4 s | 1.4 + 3.9 + 10.0 s |
| this image, restart (3 runs) | 11.4 s (one run 12.9) | 1.2 to 1.3 s | 1.10 + 3.1 to 3.4 + 5.2 to 5.8 s |
| this image, fresh VM (2 runs) | 11.5 to 11.7 s | 1.8 to 2.4 s | 1.10 + 3.1 to 3.4 + 5.7 s |

`bench.sh` (counted from the start of `vmmbox run`, 3 runs): fresh VM 11.2 s median to the first ssh command (the
port opens at 10.9 s, at the end of the boot: sshd is ordered after cloud-init's key installation), restart 11.0 s.

The provisional targets (first command about 5 s, restart 3 to 4 s) are **not met** on this host: 11.5 s and
11.4 s. What is left is mostly fixed cost of the stack, see the timeline below. The disk of a fresh VM is an
overlay on the pulled image (a vmmbox that does this; the earlier ones copied it), so a fresh VM's creation takes milliseconds, whatever the
image's size; with a copying vmmbox it would be the time to copy 620 MB.

What each change did (restart, 3 runs each, same VM, one change reverted at a time):

| change | effect |
|---|---|
| minimal initramfs (`initramfs.sh`: 23 MB instead of 111 MB: no lvm, crypt, tpm2, clevis, fips, network, drivers but virtio, nvme, ahci, xfs, overlay, erofs) | ssh ok 13.0 s without it, 11.0 s with: grub reads 88 MB less before the kernel (1.1 s), the kernel unpacks it faster (0.15 s), a little less in userspace (0.3 s). The initrd phase itself (3.2 s) does not change |
| bootloader menu timeout 0 (`grub-static-pre.cfg`) | the 1 s of the menu, by configuration (not isolated) |
| `/` as a bind mount of the deployment, not composefs (`prepare-root.conf`) | `findmnt -no FSTYPE /` prints xfs as the contract asks; the time was not isolated (composefs is a mount of the same files) |
| about 50 masked units (`trim-units.sh`) | restart: userspace 5.4 s without the masks, 5.1 s with (0.25 s). First boot: `atomic-update-ca-trust` 2.9 s, `ldconfig` 0.8 s, `systemd-hwdb-update` 0.75 s and `systemd-binfmt` 0.5 s run once per deployment (blame of a first boot with them) and are masked; the rest (chronyd, sssd, avahi, lvm, mdmonitor, oomd, homed, fstrim and dnf timers, bootc and rpm-ostree update units, the report sockets, ...) are small |
| `cloud-init-network` and `sshd` do not wait for NetworkManager (`trim-units.sh` copies the packaged units to `/etc` without those lines; an empty `After=` in a drop-in does not remove them) | userspace 5.4 s with the packaged units, 5.1 s without (0.2 s) |
| cloud-init: `datasource_list: [NoCloud]`, network config disabled, 4 + 1 + 1 modules, `preserve_hostname`, ed25519 host key only | the packaged lists run 25 modules. cloud-init is still the longest serial chain of the boot (`main` 1.7 s, `local` 0.23 s, `network` 0.5 s), and 1.0 s of it is Python importing (`requests` 0.23 s, `netinfo`, `util`): not changeable from the image. `set_hostname` is dropped (the hostname is in `/etc/hostname`) because it runs before the system bus exists and left a WARNING in `cloud-init status` |
| removed packages, one chunked layer set | 1.35 GB to 0.62 GB (download and the backing file) |
| root grow, 25 s after the boot (`agenticdesktop-growfs.timer`) | at boot it would cost: `growpart` 0.75 s and `xfs_growfs` 8 to 512 GiB **9 s** when the image is 8 GiB (xfs adds an allocation group of the size it was made with each 1.9 GB), **1.9 s** when it is 32 GiB (the image's size). The first login and `provision.sh` do not wait for it. `bootc-generic-growpart.service` (base image, `Before=basic.target`) is masked for the same reason; cloud-init's `growpart` module was not tried (the root is a bind mount of an ostree deployment) |

Kernel arguments (`usr/lib/bootc/kargs.d/10-agenticdesktop.toml`, with `console=`, `no_timer_check` and
`nousershstk` from the install and `systemd.wants=sshd.service`): `quiet loglevel=3 audit=0
systemd.show_status=0 tsc=reliable 8250.nr_uarts=1 cryptomgr.notests systemd.tty.term.console=dumb
systemd.tty.columns.console=80 systemd.tty.rows.console=25 modules_load=xfs` (the last four are the second round). SELinux stays as the base image has
it (enforcing): `selinux=0` gains 0.2 s of userspace and was not adopted. Tried and no effect beyond the noise
(±0.15 s): `init_on_alloc=0 init_on_free=0`, `fsck.mode=skip`, `mitigations=off`, `lsm=` without `bpf`,
`rd.systemd.mask=initrd-udevadm-cleanup-db.service`, `maxcpus=2`; and masking 17 system generators in
`/etc/systemd/system-generators` (the generators' phase drops from 0.76 to 0.16 s, `graphical.target` stays at
4.7 s: not adopted). `mem=2G` cuts the kernel from 1.1 to 0.7 s
(the memory set-up of a 16 GiB guest; vmmbox chooses the size). NetworkManager stays (the base image has no
systemd-networkd): it takes 0.15 s and its wait-online 0.23 s, and no longer gates sshd.

Where a restart's 11 s go (kernel monotonic clock): grub and firmware 1.2 s; kernel 1.1 s; the initrd's systemd
starts at 1.1 s and spends 1.2 s before its first generator (the same 1.1 s again in the real root, then 0.76 s
in its generators: gaps in systemd's own start-up that none of the arguments above changed); root device
and xfs mount in the initrd 1.6 s; the real root's udev coldplug until `dev-vda3.device` 2.7 s;
`cloud-init-main` 1.7 s, `local` 0.23 s, `network` 0.15 to 0.5 s; `user-sessions`; `cloud-final` 0.3 s (vmmbox waits
for it). These overlap in part, so they do not add up to the 11 s.

## Notes for vmmbox

- The home is shared at the host's own path. When that path is below `/home/<user>` (a test home), cloud-init
  leaves the parent directories owned by root; `test/guest-checks.sh` chowns the home first.
- `vmmbox stop` of an idle VM takes 0.7 to 0.8 s; once, after a boot with a provisioning run and an image
  pull, 7 s (not investigated).

## Not verified

aarch64: the Docker build (packages, initramfs, lint, repack) ran under qemu-user on an x86_64 host, but
`bootc install` cannot: it enters the host's mount namespace (`setns: Invalid argument`), which qemu-user does
not emulate, so no aarch64 disk was made or booted; the CI job on `ubuntu-24.04-arm` has not run. macOS and Windows hosts,
`bench.sh` and `test.sh` in CI (the CI job runs the static checks only: there is no pinned Linux vmmbox),
other first-boot orders of the engine (the checks run `provision.sh` the way the engine is specified to),
the grow beyond 512 GiB disks, a disk smaller than 32 GiB (vmmbox derives its disk size from the host's
volume: a host with under 64 GB free would give 32 GiB, and a smaller one cannot boot this image).
