<p align="center">
  <img src="https://github.com/ericcurtin/agenticlinux/releases/download/assets/agenticlinux-logo-256.png" alt="AgenticLinux logo" width="160">
</p>

<h1 align="center">AgenticLinux</h1>

A Linux OS built for working with AI agents. The agents themselves are not in
the image: you [install the ones you want](#agents). Everything around them is
there on first boot: [herdr](https://herdr.dev) to run agents side by side,
[CodexBar](https://codex.bar) to keep an eye on their usage limits, Google
Chrome, [llmman](https://github.com/llmmanorg/llmman) to run models locally or
connect any agent to any provider, [Docker Engine](https://docs.docker.com/engine/)
(rootful and [rootless](https://docs.docker.com/engine/security/rootless/)) and
[Docker Sandboxes](https://docs.docker.com/ai/sandboxes/),
[OpenShell](https://github.com/NVIDIA/OpenShell) and
[Kata Containers](https://katacontainers.io) to run agents in isolation,
[QEMU](https://www.qemu.org) with KVM for full virtual machines,
[nvkectl](https://docs.nvidia.com/nvke/) to run GPU Kubernetes clusters (and
`agenticlinux-k8s` for a single-node one on your own machine),
GPU runtimes for Vulkan, ROCm and NVIDIA/CUDA, and a full developer
toolset.

AgenticLinux is a [bootc](https://bootc-dev.github.io/bootc/) image: the whole
OS ships as a container, so updates are atomic and rollback is one command.
It keeps itself up to date: every image downloads updates in the background and
never restarts by itself, so an [update](#updates) is used from your next restart. If
the updated system does not start properly, it rolls back to the previous image by itself.

[stateguard](stateguard/README.md) adds the same for your data: an undo for what
an agent does to files in `/var`. Home directories are not covered by default.
It is built from Fedora 45 packages on the
[fedora-ostree-desktops](https://quay.io/organization/fedora-ostree-desktops)
images, or from CentOS Stream 10 packages (with EPEL) on the
[centos-bootc](https://quay.io/repository/centos-bootc/centos-bootc) image,
and available for x86_64 and aarch64.

## Quick start

1. Pick an image from the tables below: `base` has no graphical interface;
   others, such as `kde` or `gnome`, have one. Download its ISO for your
   architecture from the
   [latest release](https://github.com/ericcurtin/agenticlinux/releases/latest),
   boot it and install as usual.
2. Add yourself to the `docker` group, then log out and back in (or use
   [rootless Docker](#docker) instead):

   ```sh
   sudo usermod -aG docker "$USER"
   ```

3. Install an agent, for example Codex. `npm` installs into your home directory,
   so without `sudo`:

   ```sh
   npm install -g @openai/codex
   ```

4. Run it on a local model, or on any hosted provider:

   ```sh
   llmman launch codex --model qwen3.8
   llmman launch codex --provider openrouter --model qwen/qwen3-coder
   ```

Each variant is an image tag, `docker.io/ericcurtin044/agenticlinux:<tag>`. The
plain name is the default and is Fedora 45; the `fedora45-` tags name the
release explicitly.

| Interface  | Fedora 45                   |
|------------|-----------------------------|
| none       | `base`, `fedora45-base`     |
| KDE Plasma | `kde`, `fedora45-kde`       |
| GNOME      | `gnome`, `fedora45-gnome`   |
| Sway       | `sway`, `fedora45-sway`     |
| COSMIC     | `cosmic`, `fedora45-cosmic` |
| Xfce       | `xfce`, `fedora45-xfce`     |
| Budgie     | `budgie`, `fedora45-budgie` |

CentOS Stream 10, with EPEL, has a base image and two with a graphical
interface:

| Interface  | CentOS Stream 10 |
|------------|------------------|
| none       | `centos-base`    |
| KDE Plasma | `centos-kde`     |
| GNOME      | `centos-gnome`   |

The `16k-` variants are the Fedora 45 variants with a 16 KiB-page kernel, for Apple
Silicon Macs (see [16k kernels](#16k-kernels)):

| Interface  | 16k, Fedora 45                      |
|------------|-------------------------------------|
| none       | `16k-base`, `16k-fedora45-base`     |
| KDE Plasma | `16k-kde`, `16k-fedora45-kde`       |
| GNOME      | `16k-gnome`, `16k-fedora45-gnome`   |
| Sway       | `16k-sway`, `16k-fedora45-sway`     |
| COSMIC     | `16k-cosmic`, `16k-fedora45-cosmic` |
| Xfce       | `16k-xfce`, `16k-fedora45-xfce`     |
| Budgie     | `16k-budgie`, `16k-fedora45-budgie` |

The `64k-` variants are the same with a 64 KiB-page kernel, for the NVIDIA DGX
Spark and other Arm servers (see [64k kernels](#64k-kernels)):

| Interface  | 64k, Fedora 45                      |
|------------|-------------------------------------|
| none       | `64k-base`, `64k-fedora45-base`     |
| KDE Plasma | `64k-kde`, `64k-fedora45-kde`       |
| GNOME      | `64k-gnome`, `64k-fedora45-gnome`   |
| Sway       | `64k-sway`, `64k-fedora45-sway`     |
| COSMIC     | `64k-cosmic`, `64k-fedora45-cosmic` |
| Xfce       | `64k-xfce`, `64k-fedora45-xfce`     |
| Budgie     | `64k-budgie`, `64k-fedora45-budgie` |

The variants carry the same packages on both distributions, so the list is
what CentOS Stream 10, EPEL 10 and RPM Fusion have: GNOME and KDE Plasma are
the graphical interfaces that exist there, and Kata Containers and the Kubernetes node
components are on Fedora only. CentOS Stream's kernel tracks the next RHEL 10
minor release.

## Agents

No agent is in the image; install each one when you need it. `npm install -g` puts
it in `~/.local`, whose `bin` directory is on your `PATH`. Image
[updates](#updates) leave it alone, so update it yourself, with the same command.
A `prefix` in your own `~/.npmrc` still wins.

### Signing in

On a local model, through `llmman launch`, the agents need no account.
Otherwise sign in the way the agent documents, or, before
`llmman launch --provider ...`, export the provider's key (`OPENROUTER_API_KEY`,
...); `llmman providers` shows which are set. Credentials stay in your home
directory, which updates leave alone too.

## Graphical apps

**CodexBar** shows the agents' usage limits and spend in the tray, or with
`codexbar usage` in a terminal. It starts at login (see its Settings); GNOME
needs a tray extension for the icon.

The apps live in the read-only `/usr`, so nothing in them can update itself
in place: they are updated with the image, like everything else.

## Docker

Two daemons, with separate images and containers:

- **Rootful**: the system `docker.service`, for members of the `docker`
  group. It is the CLI's `default` context and has the NVIDIA runtime
  (`--gpus all`).
- **Rootless**: a daemon per user, without root privileges. Set it up once
  (add `--force` if you are in the `docker` group):

  ```sh
  dockerd-rootless-setuptool.sh install
  ```

  This starts it as a systemd user service and switches the CLI to its
  `rootless` context. Switch back with `docker context use default`. To
  keep it running after logout, run `sudo loginctl enable-linger "$USER"`.

## AgenticDesktop

[agenticdesktop](agenticdesktop/README.md) runs AgenticLinux in a VM on macOS,
Windows or Linux, from the tray. Its status page has an icon each for OpenClaw,
OpenCode, Hermes and OpenShell. A first click on an agent pulls its container
image and runs it in an OpenShell sandbox.

## Sandboxes

- **Docker Sandboxes** (`sbx`) runs an agent in a microVM with its own Docker
  daemon and network, sharing only the project directory. Sign in with
  `sbx login`. See Docker's
  [documentation](https://docs.docker.com/ai/sandboxes/).
- **OpenShell** runs an agent under a policy for its files, system calls and
  network access. The gateway is a systemd user service, off until you start
  it:

  ```sh
  systemctl --user enable --now openshell-gateway
  openshell gateway add --local https://127.0.0.1:17670
  openshell sandbox create
  ```

  For rootless Podman also run `systemctl --user enable --now podman.socket`.
  See OpenShell's [documentation](https://docs.nvidia.com/openshell/).
  Its web UI, the [OpenShell Dashboard](https://github.com/ai-openshell/console),
  is included. [AgenticDesktop](#agenticdesktop) opens it from its VM, behind a
  gate. Do not run it here with its login off: it acts with your certificate, and
  any user of the machine can reach a loopback port.
- **Kata Containers** (Fedora variants) runs each container in its own
  lightweight VM, through `containerd-shim-kata-v2` for containerd, CRI-O and
  Kubernetes (not set up for Docker). Its initrd is built at boot, for the
  running kernel. `kata-runtime check` tells whether the machine can run it.
- **nvkectl** is the CLI of [NVIDIA Kubernetes Engine](https://docs.nvidia.com/nvke/)
  (a preview), which creates GPU Kubernetes clusters on bare metal. NVIDIA
  publishes no binary, so the image builds the newest release. The tools it
  drives (`nerdctl`, `kind`, `helm`, `kubectl`, `clusterctl`) are installed
  too, at the versions NVKE pins; see its
  [installation guide](https://docs.nvidia.com/nvke/documentation/install-nvke/plan-your-installation).
- **Kubernetes** (Fedora variants) is a single-node GPU cluster on your own
  machine: Fedora's Kubernetes 1.36 node components (the line NVKE pins),
  `kubelet`, `kubeadm` and `crictl`, beside `kubectl` and `helm`. The kubelet is
  off until you create the cluster:

  ```sh
  sudo agenticlinux-k8s up      # kubeadm, flannel, then the NVIDIA GPU Operator
  agenticlinux-k8s status       # the node, the gpu-operator pods, allocatable GPUs
  sudo agenticlinux-k8s down    # kubeadm reset and clean-up; asks first, --yes skips
  ```

  `up` needs the NVIDIA driver loaded (`nvidia-smi` works), refuses a host that
  already runs kubeadm, and takes a few minutes. It enables containerd's CRI (in
  `/etc/containerd/config.toml`, only if that is still the packaged default),
  installs flannel and GPU Operator `v26.7.3` (NVKE's version, without the driver
  and toolkit, which the image has), and lets the node run workloads. The
  kubeconfig goes to `~/.kube/config`, or `~/.kube/agenticlinux-k8s.conf` if you
  have one already; then the `kubectl` commands below need
  `KUBECONFIG=~/.kube/agenticlinux-k8s.conf`. Once `status` shows a GPU
  allocatable, ask for one:

  ```sh
  kubectl apply -f - <<EOF
  apiVersion: v1
  kind: Pod
  metadata:
    name: gpu-test
  spec:
    restartPolicy: Never
    containers:
    - name: cuda
      image: nvidia/cuda:12.9.2-base-ubuntu24.04
      command: ["nvidia-smi"]
      resources:
        limits:
          nvidia.com/gpu: 1
  EOF
  kubectl logs gpu-test
  kubectl delete pod gpu-test
  ```

  This is for one machine; NVKE (`nvkectl`) provisions multi-node clusters and is
  not replaced by it. CentOS Stream variants have neither the Kubernetes packages
  nor `agenticlinux-k8s`.

## Never sleeps

The machine never suspends, hibernates or sleeps, so agents keep running around
the clock: closing the lid or sitting idle does nothing (the screen may still
turn off). A critically low battery shuts the machine down instead.

- Drop-ins in `/usr/lib/systemd/logind.conf.d` and `sleep.conf.d`
  (`10-agenticlinux-never-sleep.conf`) ignore the lid and idle action and
  refuse suspend and hibernation.
- `sleep`, `suspend`, `hibernate`, `hybrid-sleep` and `suspend-then-hibernate`
  `.target` are masked.
- KDE and GNOME (and Budgie) default to no idle sleep.

To undo it, do both systemd steps, then the power settings of your graphical
interface, if the image has one, and reboot:

```sh
# 1. replace the drop-ins: a file of the same name in /etc wins
sudo mkdir -p /etc/systemd/logind.conf.d /etc/systemd/sleep.conf.d
sudo ln -s /dev/null /etc/systemd/logind.conf.d/10-agenticlinux-never-sleep.conf
sudo ln -s /dev/null /etc/systemd/sleep.conf.d/10-agenticlinux-never-sleep.conf
# 2. unmask the targets
sudo systemctl unmask sleep.target suspend.target hibernate.target \
                      hybrid-sleep.target suspend-then-hibernate.target
```

Then in KDE's System Settings, Energy Saving, set the suspend and lid actions
(per power state, and "At critical level" under Advanced Power Settings). GNOME
and Budgie use Settings, Power, Automatic Suspend: set an action and a nonzero
timeout, which the image sets to nothing and 0.

## Install

The ISO is a network installer preset to pull the variant's newest image from
Docker Hub at install time, so the install needs a network connection; disk,
user and locale are chosen in the installer as usual, with plain xfs partitions
as the default.

Or switch an existing bootc system:

```sh
sudo bootc switch docker.io/ericcurtin044/agenticlinux:kde
```

The ISOs are named for the variant (`agenticlinux-kde-x86_64.iso`). The 16k and
64k ones (`agenticlinux-16k-kde-aarch64.iso`) are in the latest release too,
added when their separate workflows finish.

Each ISO has a small cloud-init qcow2 of the same name
(`agenticlinux-kde-x86_64.qcow2`), if its build succeeded, for a VM host that
seeds cloud-init. With [vmmbox](https://github.com/ericcurtin/vmmbox) (newer than
0.1.41) the variant is the version, `base` by default:

```sh
vmmbox run agenticlinux bash          # or agenticlinux:kde, agenticlinux:gnome
```

The qcow2 boots as a cloud image within a minute. A full disk would be 8-10 GB,
so instead it stages the variant's newest image from Docker Hub in the background
at first boot, a few minutes (`journalctl -u agenticlinux-stage`). Once
`bootc status` shows it staged, `vmmbox stop agenticlinux` and run it again to
boot AgenticLinux. `cloud/` builds it; `/Users` is a symlink into `/var` for
vmmbox's macOS home mount.

`agenticdesktop/` (a tray app) runs one such VM and connects the host's `podman`
and `openshell` to it. `agenticdesktop/image/` builds a much smaller guest for it,
`agenticlinux-desktop-<arch>.qcow2` (`vmmbox run agenticlinux:desktop`): the
distribution's bootc image on an xfs root with cloud-init, rootless podman and the
OpenShell CLI and gateway, and nothing that stages another OS (about 620 MB, a
`.sha256` beside it; the aarch64 image is built in CI and was never booted). See
[agenticdesktop/image/README.md](agenticdesktop/image/README.md).

The root filesystem (which holds `/var`, `/home` and `/root`) defaults to xfs
for both `bootc install` and the ISO.

`/tmp` is not a tmpfs: it is `/var/tmp` mounted over it, so one directory on that
filesystem, not limited by RAM. A build that leaves gigabytes there (a cargo
target directory, a Go build cache) cannot fill memory and break everything
else that writes to `/tmp`. Like a tmpfs it is emptied on shutdown and reboot
(`agenticlinux-clean-var-tmp.service`), but not after a crash or power loss, and
systemd-tmpfiles removes files older than 10 days while it runs. `/var/tmp` is
the same directory: keep nothing there that must survive a reboot.

The images are not signed: pulling one, from the ISO, `bootc switch` or an
automatic update, relies on Docker Hub over HTTPS.

## Updates

The whole OS is one image, rebuilt every 4 hours (the `16k-` and `64k-` variants
every 12) and on every push to `main`; the variant's tag (`kde`) is the newest. `/etc`
and `/var` (so your home directory) carry over between images.

Updates are automatic, in every image. bootc's timer,
`bootc-fetch-apply-updates.timer`, checks an hour after boot and then eight hours
after each earlier check, each time plus a random delay of up to two hours. A check
downloads the newest image and stages it beside the running one, while everything
keeps running. The machine never restarts by itself: the update is applied when you
next restart it or shut it down. If a newer image is staged before that, it replaces
the one that was waiting.

**Nothing in an update takes effect until you restart, security fixes included.** So
restart now and then a machine that is always on. To see whether an update is waiting
(it is the staged image):

```sh
sudo bootc status
```

To use a waiting update now, restart. This stops whatever is running, agents included:

```sh
sudo systemctl reboot
```

To fetch the newest image without waiting for a check, and restart into it at once:

```sh
sudo bootc upgrade --apply
```

Without `--apply` it only stages the image, as the timer does.

To turn automatic updates off:

```sh
sudo systemctl disable --now bootc-fetch-apply-updates.timer
```

A machine then gets no updates, security fixes included, until someone runs
`sudo bootc upgrade` and restarts it. To turn them back on:

```sh
sudo systemctl enable --now bootc-fetch-apply-updates.timer
```

Either setting stays through later updates. In the base images (`base`, `centos-base`,
`16k-base` and `64k-base`) the timer used to be off: the update to an image that has it
on turns it on, once.

To go back to the previous image at the next restart (the same again undoes it):

```sh
sudo bootc rollback
```

With automatic updates on, a later check stages the newest image again, and the restart
after that boots it: turn them off first to stay on the older image. `/var` is shared by
both images, so a rollback does not undo changes to your data. [stateguard](#undo) does
undo changes to data in `/var`: it keeps it as each image left it, and can put files
back. Home directories are not covered by default.

A failed update rolls back by itself. The new image gets three boot attempts,
and if it does not come up healthy the machine returns to the previous image and
never boots the bad one again; see [bootguard](bootguard/README.md). An image
from before bootguard was renamed from `agenticlinux-bootguard` hands over to this
one by itself; the image keeps the former name working for that. An image its
preflight rejects is discarded as the machine shuts down, which then starts the image
it already ran. While the variant's tag still serves a rejected image, a later check
stages it again and the next shutdown discards it again.

A virtual machine installed with `bootc install to-disk` from an older image needs
`sudo systemctl mask boot.automount` and a reboot once, because no update can reach
it: systemd's automount hides `/boot` when the update is to be applied.

OpenClaw, OpenCode, goose and goose's graphical app are no longer in the image. An
update leaves their files in your home directory, but the commands and the OpenCode
and Goose apps go away, and a user unit that ran `openclaw` no longer starts. To get
the `goose` command back, in `~/.local/bin`:

```sh
curl -fsSL https://github.com/aaif-goose/goose/releases/download/stable/download_cli.sh | CONFIGURE=false bash
```

Every build is also tagged `<variant>-<version>`, the name of a
[release](https://github.com/ericcurtin/agenticlinux/releases). The version is
the build's, `<default Fedora release>.<date>.<run>`, for the CentOS variants
too. Switch to one to pin it, and back to the variant's tag to follow the newest:

```sh
sudo bootc switch docker.io/ericcurtin044/agenticlinux:kde-45.YYYYMMDD.N
```

A pinned machine receives no new images: that tag is written once, by the build
it names, and only moves if that same build is run again from the start.

## Undo

An agent can delete a database or rewrite a file, and an image rollback does not
touch `/var`.
[stateguard](stateguard/README.md) keeps a numbered history of it, with a
root-owned store that a process running as you cannot read or delete. It is on by
default and takes a checkpoint when the machine moves from one bootc deployment to
another (an update, `bootc switch` or a rollback), holding `/var` as the
outgoing image left it. Nothing is recorded in between unless you ask. A revision
is kept as long as `bootc` keeps its image, and `stateguard log` names that image,
so after `bootc rollback` you can restore the matching revision; nothing is
restored by itself.

```sh
sudo stateguard run -- ./setup.sh   # checkpoint /var, run, checkpoint: note the revision
sudo stateguard log                 # revisions, newest first
sudo stateguard diff 12 13          # what revision 13 changed
sudo stateguard undo 13             # revert that; paths changed again since are reported
sudo stateguard restore 12 /var/srv # or put a directory back as it was at revision 12
stateguard status                   # what is covered, and what is not
```

From a home directory, root's included, add `--root /var` to `run` (before `--`),
`log`, `diff` and `undo`.

Covered by default: `/var`, including Docker named volumes. **Home directories are
not covered** (`/home`, `/var/home`, `/root`, `/var/roothome` and any other human
user's home) [unless you turn that on](stateguard/README.md#home-directories). Not
covered either: caches, trash, `/tmp`, `/var/tmp`, logs, crash dumps, container image
and layer storage, virtual machine disk images, sockets and devices, and another
filesystem mounted inside `/var`. On the default xfs a checkpoint clones files instead
of copying them. The oldest history is dropped when what only it keeps passes 10% of
the disk, or when free space gets low. See [stateguard](stateguard/README.md) for the
limits: it is not a backup, it does not stop root, and it cannot undo what happened
outside the disk.

## 16k kernels

The `16k-` variants are named for the kernel's page size, not the hardware, so other
16 KiB machines can follow. Each is the variant without the
prefix with its kernel swapped for `kernel-16k` and, for Apple Silicon, the
[Asahi project](https://asahilinux.org/fedora/)'s platform packages (firmware,
m1n1 and U-Boot updaters, `asahi-bless` to pick the boot volume, Mesa, audio). The
branding is AgenticLinux's, as for every variant. aarch64 only.

### Apple Silicon Macs

This is [Fedora Asahi Remix](https://asahilinux.org/fedora/)'s installer, unmodified,
with AgenticLinux's image. On a Mac that
[Asahi supports](https://asahilinux.org/docs/platform/feature-support/overview/),
with macOS 13.5 or newer, run this in the macOS Terminal:

```sh
curl -fL https://github.com/agenticlinux/agenticlinux/releases/latest/download/install.sh | sh
```

1. Choose the image (the only difference between the choices) and how much of the
   disk it gets: it needs 33 GB, and 64 GB or more is recommended. The installer
   shrinks macOS, which stays installed with its files.
2. When it says so, shut down, then hold the power button until the startup options
   appear, choose AgenticLinux and follow the prompts.
3. At the first boot, answer the questions (keyboard, Wi-Fi if there is no cable,
   time zone, computer name, user). It then downloads the image, about 6 GB, and
   restarts into it, keeping your user and network.

On a Mac that already has an atomic Fedora Asahi Remix
([guide](https://github.com/fedora-asahi-remix-atomic-desktops/images#how-to-use)),
switch instead:

```sh
sudo bootc switch docker.io/ericcurtin044/agenticlinux:16k-kde
```

In a VM or on an aarch64 machine with UEFI, install from the 16k ISO instead.

`/home` and `/var` carry over and the previous image stays as the rollback, so check
`btrfs filesystem usage /sysroot` first: the image adds about 15 GB for KDE Plasma
(14 GB for `base`), and `compress=zstd:1` halves that. There is no NVIDIA driver,
CUDA or ROCm; the GPU is Apple's. CI builds and smoke-tests these in a container
only, as it has no Apple hardware to boot.

## 64k kernels

The `64k-` variants are named for the kernel's page size too. Each is the variant
without the prefix with its kernel swapped for one with 64 KiB pages, and the NVIDIA
driver built for it. aarch64 only.

Fedora has no 64k kernel (its `kernel.spec` turns the variant off), so CI builds one
from Fedora's kernel source with [kernel64k.sh](kernel64k.sh): Fedora's aarch64
configuration with the page-size options that Fedora's own RT 64k kernel has, and
nothing else changed. CI builds it once per Fedora kernel version, not per variant.
Its modules are signed with a key made for the
build, not Fedora's, so Secure Boot has to be off, as for the NVIDIA module on every
image.

From a running AgenticLinux, or any bootc system, switch and reboot:

```sh
sudo bootc switch docker.io/ericcurtin044/agenticlinux:64k-kde
```

Or install from the 64k ISO (see [Install](#install)); the installer runs on 4 KiB pages
and the installed system boots its 64k kernel.

`/home` and `/var` carry over and the previous image stays as the rollback. To build
one yourself, name the kernel stage, which takes hours:

```sh
docker build --target chunked --build-arg VARIANT=64k-kde --build-arg KERNEL=kernel64k \
  --build-arg BASE=quay.io/fedora-ostree-desktops/kinoite:45 -o type=tar,dest=image.tar .
```

CI builds and smoke-tests these in a container only: no hosted runner has the
hardware, or can boot an arm64 VM.

## GPUs

- Vulkan: Mesa drivers and `vulkaninfo`.
- Apple Silicon: Mesa's Asahi drivers (OpenGL, Vulkan) on the `16k-` variants.
- ROCm (x86_64): HIP runtime, OpenCL, rocBLAS, hipBLAS, hipBLASLt, RCCL,
  `rocminfo`, `rocm-smi`. Containers get GPU access with
  `--device /dev/kfd --device /dev/dri`.
- ROCm on CentOS Stream is EPEL's build: HIP, rocBLAS, hipBLAS, hipBLASLt,
  RCCL, `rocminfo`, `rocm-smi`; EPEL has no ROCm OpenCL.
- NVIDIA: the RPM Fusion driver with the kernel module prebuilt for the
  image's kernel, CUDA driver libraries and `nvidia-container-toolkit`
  registered with Docker (`docker run --gpus all ...`). The module is
  unsigned, so disable Secure Boot or enroll your own MOK. nouveau is
  blacklisted via kernel arguments. On CentOS Stream the driver is RPM
  Fusion's EL10 build, the 580 series. On aarch64 the driver is best effort:
  when RPM Fusion's aarch64 build is broken the image is published without
  it (and with nouveau), see [build.sh](build.sh).

## Building

[packages.txt](packages.txt) lists the RPMs, [build.sh](build.sh) does the
rest, and `usr/` is copied over the image. `nvkectl` is built by the
Dockerfile's `nvkectl` stage from the newest NVKE release tag; pin another with
`--build-arg NVKE_VERSION=v0.23.1`. Each variant's base image is at the
top of the [Dockerfile](Dockerfile); `VARIANT` must match its distribution and, for Fedora, its release. The
published image is the `chunked` target, an OCI layout that Docker only loads
with the containerd image store. Enable it in `/etc/docker/daemon.json`:

```json
{"features": {"containerd-snapshotter": true}}
```

Then:

```sh
docker build --target chunked \
  --build-arg BASE=quay.io/fedora-ostree-desktops/kinoite:45 --build-arg VARIANT=fedora45-kde \
  -o type=tar,dest=image.tar .
docker load -i image.tar   # loads it as agenticlinux:fedora45-kde
```

The smoke test runs in a container of the image; it pulls a small local model
and runs an agent on it, so it takes a while:

```sh
docker build -f test/Dockerfile --build-arg IMAGE=agenticlinux:fedora45-kde -t agenticlinux:smoke .
docker run --rm agenticlinux:smoke smoke-vm
```

CI also boots each x86_64 image in `qemu` with [test/smoke.sh](test/smoke.sh),
which covers what needs a real boot: Docker (rootful and rootless) and podman.
[build.yml](.github/workflows/build.yml) publishes only if every variant passes
on both architectures. A fork needs the `DOCKER_HUB_USER` variable, the
`DOCKER_HUB_PAT` secret, and an `assets` release with the logo files, which
`build.sh` downloads from `REPO_URL`.

## Contributing

Contributors are welcome, whether with code, docs, bug reports or testing on
hardware we lack. See [CONTRIBUTING.md](CONTRIBUTING.md) for where to start.
