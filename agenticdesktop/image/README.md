# AgenticDesktop guest image

The VM that AgenticDesktop (and `vmmbox run agenticlinux:desktop`) starts: the distribution's
bootc image (`quay.io/fedora/fedora-bootc:45`) with cloud-init, rootless podman and the OpenShell
CLI, gateway and Dashboard, trimmed to boot fast, installed into an xfs root with UEFI boot like the
other cloud assets. An ordinary cloud-init VM: vmmbox seeds it at the first boot (user, ssh key,
home share) through NoCloud. It is not the AgenticLinux desktop, and unlike `cloud/` it never stages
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
VMMBOX=<vmmbox> agenticdesktop/image/bench.sh <outdir> [n]   # boot times through vmmbox
```

`build.sh` (CI runs it on `ubuntu-24.04` and `ubuntu-24.04-arm`; `DOCKER_DEFAULT_PLATFORM=linux/arm64`
builds the other architecture, emulated):

1. `docker build` of the `Dockerfile`: the base image plus packages (`/dnf-install.sh`, as `cloud/Dockerfile`
   does), the OpenShell RPMs (`fetch-openshell.sh`, checked against the release's checksum file), the files in
   `rootfs/`, `guest/provision.sh`, `trim-units.sh` and `initramfs.sh`, and the repository's `cloud/prepare.sh`
   (cloud-init units, `/Users`, system groups) and `setcap-from-rpmdb.sh`; then `bootc container lint`.
2. The finished tree is repacked by `rpm-ostree compose build-chunked-oci` (the repository's `rechunk.sh`, run without `VARIANT`) into an OCI layout.
   bootc keeps every layer of an image it installs, so without this the 636 MiB of firmware, emulators and
   libraries removed in the Dockerfile would still be on the disk from the base image's layers (1.35 GB instead
   of 0.62 GB), and one plain 2 GB layer takes bootc 15 minutes to import against 7 seconds for chunked layers.
3. The repository's `install-disk.sh` with `OCI_DIR` (no `docker save`, no `docker system prune -af`):
   `bootc install to-disk --via-loopback` in a privileged container (the root is xfs from `usr/lib/bootc/install`),
   with `--karg systemd.wants=sshd.service`; then `qemu-img convert -c`.

A build takes 1 to 2.5 minutes with a warm cache (x86_64, idle host), 4 to 10 without. Needs `docker`, `qemu-img` and
a host that allows `docker run --privileged` with loop devices.

`test.sh` runs shellcheck on every script, `test-provision.sh`, checks the qcow2, and boots it through
vmmbox (private `VMMBOX_HOME`, `XDG_RUNTIME_DIR` and home, the image served from 127.0.0.1;
`VARIANT=base` serves it as another variant for a vmmbox that does not know `desktop`). In the guest
(`test/guest-checks.sh`) it checks: root is xfs, SELinux enforcing, cloud-init finished with neither
warnings nor errors and is switched off for later boots, the system is `running` with no failed unit, `provision.sh` (markers, a second run
changes nothing), `podman.socket` and the gateway user unit active,
`openshell --version`, two `podman run --rm docker.io/library/alpine echo hi` with no line but pull progress
(no warning), no failed user unit; then it prints `systemd-analyze`, the critical chain, blame and
`cloud-init analyze`, restarts the VM and checks that no cloud-init unit ran in the restart and the gateway is active again without provisioning.
Without a vmmbox or KVM only the static checks run.

## What is in it

- The OpenShell Dashboard (`openshell-console`), for AgenticDesktop's OpenShell icon.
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
  from the host's home. `podman.service` also reads `/usr/lib/agenticdesktop/podman-service.conf`
  (`image_volume_mode = "ignore"`: OpenShell refuses the anonymous volume of an image's `VOLUME`);
  the CLI does not.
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

## The boot trims

Each cuts a wait on the way to sshd; the measurements are in the pull request's report, not here.

- **Initramfs** (`initramfs.sh`): 23 MB instead of 111 MB, with only what a virtio or NVMe guest on an xfs root
  needs (no lvm, crypt, tpm2, clevis, fips, network). `modules_load=xfs` loads the xfs module at the start of it.
- **Kernel arguments** (`usr/lib/bootc/kargs.d/10-agenticdesktop.toml`): `quiet`, `audit=0` and `tsc=reliable`.
  `install-disk.sh` adds that the serial console is `dumb`. SELinux stays enforcing.
- **Boot loader**: the grub menu timeout is 0. `/` is a bind mount of the deployment, not composefs (`prepare-root.conf`).
- **Units**: about 50 masked (`trim-units.sh`), `multi-user.target` as the default, and `cloud-init-network` and `sshd`
  copied to `/etc` without their wait for NetworkManager (an empty `After=` in a drop-in does not remove it).
- **Mounts**: systemd's limit of five mount events a second is raised, in the initramfs too (`10-agenticlinux-mounts.conf`).
- **Python**: the `.pyc` files are not compared by date (a deployed file's is 1970), or cloud-init compiles every module.
- **cloud-init**: only the NoCloud datasource and a few modules; switched off after the first boot (see above).
- **Journal** in memory: the drop-in is `99-...` so that it sorts after the base image's persistent-journal setting.
- **Root grow** 25 s after the boot (`agenticdesktop-growfs.timer`), off the login path. The disk starts at 32 GiB,
  the cloud image's size, so that xfs's allocation groups (and the grow) stay small. `bootc-generic-growpart.service` is masked.
- **Chunked layers** (`rechunk.sh`): see the build steps above.

Tried without a clear gain: `fsck.mode=skip`, `mitigations=off`, `selinux=0`, `rcupdate.rcu_expedited=1`,
masking the systemd generators, fewer vCPUs or less memory.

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
