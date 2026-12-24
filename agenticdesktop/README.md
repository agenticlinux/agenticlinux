# agenticdesktop

A tray app for AgenticLinux, in the style of Podman Desktop. It runs on the host
and owns one VM. It runs the VM only through the
[vmmbox](https://github.com/ericcurtin/vmmbox) CLI, boots the AgenticLinux
desktop image in it (`agenticlinux:desktop`: an ordinary cloud-init image with an XFS root,
no installer, no second boot),
and connects the host to what is inside:

- the host's `podman` talks to the VM's rootless podman;
- the host's `openshell` talks to the OpenShell gateway in the VM;
- the web UIs of OpenClaw, OpenCode, Hermes and OpenShell open in the host's browser with a click,
  the agents each in an OpenShell sandbox;
- `agenticdesktop shell`, `podman` and `openshell` run the VM's own tools;
- with the launchers (below), a plain `podman` or `openshell` in any terminal
  works against the VM while the app runs.

## Install

You need vmmbox with `ps --json` (newer than 0.1.46; with an older one
`agenticdesktop status` says "update vmmbox"). The default image, `agenticlinux:desktop`,
also needs a vmmbox whose AgenticLinux variants include `desktop`; with an older one
`AGENTICDESKTOP_IMAGE=agenticlinux:base` keeps the old behaviour (see below):

- macOS: `brew install ericcurtin/tap/vmmbox`
- Windows: `scoop bucket add vmmbox https://github.com/ericcurtin/scoop-bucket`, then `scoop install vmmbox`

vmmbox needs QEMU with KVM (Linux), HVF (macOS, Apple silicon) or WHPX (Windows),
and the OpenSSH client. The host needs no `podman` or `openshell` of its own: `podman` and `openshell` in a terminal run the
VM's (see the launchers below), much as Podman Desktop's `podman` is the one of its machine.

| Host | Package | Notes |
|------|---------|-------|
| macOS (Apple silicon) | `.dmg` or Homebrew cask | ad hoc signed, not notarized |
| Windows (x64, ARM64) | `.msixbundle` or Scoop manifest | the bundle is unsigned: `Add-AppxPackage -AllowUnsigned` as administrator |
| Linux (x86_64, aarch64) | tarball with `install.sh`, or Homebrew formula | the tray needs a StatusNotifierItem host (GNOME needs its AppIndicator extension) |

The Homebrew and Scoop packages depend on vmmbox. The `.dmg` and the `.msix`
bundle a vmmbox release pinned in `packaging/vmmbox.pin`. The pin names 0.1.46,
which has no `ps --json`, so bump it before relying on the bundled copy.

The packages are only workflow artifacts. Nothing is published.

The MSIX registers `agenticdesktop.exe`, `podman.exe` and `openshell.exe` as one
execution alias extension with three names. What `argv[0]` is when a program
starts through an alias has not been tried on a real Windows host. To check, run
`agenticdesktop launchers status` and `podman launchers status` in a new terminal.
The second should not print `started as (argv[0])` lines. To try launcher mode
anyway, set `AGENTICDESKTOP_ARGV0=podman` and run `agenticdesktop.exe --version`,
then clear it.

### The two Windows programs

| Program | Subsystem | What it is |
|---------|-----------|------------|
| `agenticdesktop.exe` | console | the command line. A terminal waits for it. It is the one on `PATH`. With no command it starts the tray and returns. |
| `agenticdesktop-tray.exe` | GUI | only the tray, no console window, no arguments. Shortcuts and the Start menu use it. |

Keep them in one directory. Never point a shortcut at `agenticdesktop.exe`: it
would open a console window. Linux and macOS have one program that runs the tray
itself.

## Use

```sh
agenticdesktop                 # the tray app: boots the VM and keeps it connected
agenticdesktop daemon          # the same lifecycle with no tray
agenticdesktop status [--json] # state, VM, how to reach podman and OpenShell
agenticdesktop start           # starts a daemon in the background, waits until Ready, prints `Ready in <s> s`
agenticdesktop stop            # power the VM off in under 30 s (under a second with the desktop image); also quits a running app
agenticdesktop restart         # waits until the VM is Ready again, prints `Ready in <s> s`
agenticdesktop shell           # a shell in the VM
agenticdesktop podman ps -a    # the VM's podman, in the current directory
agenticdesktop openshell sandbox list   # the VM's openshell
agenticdesktop launchers install [DIR]  # podman and openshell launchers; also: remove, status
agenticdesktop --version
```

The tray menu has two items, **Open** and **Quit**. A left click on the tray icon on
Linux, and a double click on Windows, is Open. Open shows the web UI in the default
browser: the state (Pulling image, Starting, Configuring, Ready,
Shutting down, or Error with a reason; Staging the full OS only for the old image), a progress bar for the image download
(and the old image's OS staging), and whether Podman and OpenShell are ready: nothing to copy, `podman` and
`openshell` in a terminal just work (see the launchers below). `status` and the log say more.
It also has an icon each for the [agents' web UIs](#agents-web-uis).

The web UI is served on `127.0.0.1:17672` (any free port when that is taken; the log says
which), to this host only, and refuses requests whose `Host` is not its own. Opening an agent's UI
also takes a key, which the page gets for the single-use code in the address Open gives the browser.
The page polls `/api/status` once a second. The bar of the image download follows the file vmmbox is
writing, which vmmbox itself reports only on a terminal. The OS staging inside the VM is the share
of the image's layers (by compressed size, from `skopeo inspect`) that are in the guest's ostree
repository, looked at every few seconds; once all are there the page says it is installing,
which has no total and shows no percentage. (The staging is for the old `agenticlinux:base` image only.)

- `start` waits for Ready. It believes the status only of the daemon it started or one that is still alive.
- `restart` waits for the restart it asked for, counted by the `restarts` counter in the status file, not for an older Ready.
- `stop` prints `stopped` only when vmmbox says the VM is off.
- Only one instance runs (a lock in the state directory). Failures go to the log and the status, never a dialog. An error retries after 30 s, doubling to 5 minutes. `agenticdesktop restart` retries at once.

### Agents' web UIs

The icons under **Web UIs** open OpenClaw's Control UI, OpenCode's web app, Hermes' Webapp and the
[OpenShell Dashboard](https://github.com/ai-openshell/console) in a new tab, signed in; the tab
shows the progress. They need the VM Ready and a page opened from the tray's **Open** (for `daemon`,
from the `web UI:` link in the log, which works once). The page loads their logos from the projects'
repositories on GitHub.

OpenClaw, OpenCode and Hermes are not installed in the VM. The first click on one pulls its
project's container image and runs it in an OpenShell sandbox (`agd-openclaw`, `agd-opencode`,
`agd-hermes`). That takes a few minutes: the downloads are 140 MB (OpenCode), 700 MB (OpenClaw) and
1.4 GB (Hermes). The bar follows the image's bytes, then moves by the time the later steps usually
take. Later clicks, also after a restart, use the same sandbox.

| Icon | Port, here and in the VM | Image | Signed in by |
|------|--------------------------|-------|--------------|
| OpenClaw | 17680 | `ghcr.io/openclaw/openclaw` | a one-time pairing link (`openclaw dashboard`) |
| OpenCode | 17673 | `ghcr.io/anomalyco/opencode` (2.6.7) | a one-time pairing link (`POST /api/pair`) |
| Hermes | 17675 | `docker.io/nousresearch/hermes-agent` | a one-time launch link |
| OpenShell | 17674 | in the VM's image | a cookie the app's own gate checks |

- **What an agent can reach.** A sandbox has none of your files. It connects only to model providers
  (Anthropic, OpenAI and ChatGPT, OpenRouter, Google, xAI, Mistral, Groq, DeepSeek) and, for
  OpenCode and Hermes, to OpenCode's and Nous's own services. `agenticdesktop openshell policy`
  allows more (see OpenShell's documentation); `agenticdesktop openshell sandbox upload` and
  `download` copy files in and out.
- **Models and credentials** are set up in each UI, and stay in its sandbox.
- **Versions.** `src/apps.rs` pins the images by digest. A sandbox keeps the image it was made from.
  To move to a newer pin, delete it (`agenticdesktop openshell sandbox delete agd-opencode`), which
  also deletes its sessions and credentials.
- **The Dashboard** runs with its login off and reaches the gateway with the CLI's client
  certificate, so it can do whatever `openshell` in the VM can. In the VM it listens on loopback
  only. The app serves its port here itself, lets in only the browser it handed the key to, and
  refuses requests from other origins' pages (except a plain visit). It presses **Continue as
  developer**, all there is to signing in without a login, for you. The browser's cookie for it is
  not tied to a port: a server another user runs on a loopback port would receive it if you visited
  that server.
- **Windows** does not have the Dashboard yet: its ssh forwards only to a TCP port, which any local
  user could reach past the gate. The agents' UIs have logins of their own and are forwarded.
- **An older VM image** has no Dashboard, and the app says so. With the old `agenticlinux:base`
  image, run `sudo bootc upgrade --apply` in the VM. A desktop VM has to be made again (`vmmbox rm
  agenticlinux`, which deletes its disk and the sandboxes on it).

### State directory

There is one private directory per OS account. It is chosen from the uid alone and
no environment variable is read, so a tray, a shell and ssh all meet in it:

- Unix: `/run/user/<uid>/agenticdesktop` when `/run/user/<uid>` is a directory of the user, else `/tmp/agenticdesktop-<uid>`.
- Windows: the temp dir, which is already per user.

It is created with mode 0700 and checked at every use: a real directory, owned by
the user, with no group or other bits. If not, the app refuses and says so. There
is no fallback. Files in it are named `agenticdesktop-<uid>.*` (lock, log, status
json, last-stop json). They are opened without following symlinks and must be
regular files of the user. `XDG_RUNTIME_DIR` and `USER` no longer matter.

`stop` and `restart` reach a running app through two request files there,
`agenticdesktop-<uid>-quit` and `-restart`, polled every 40 ms (two failed renames per look). The app claims a
request by renaming it to its own path before reading it. A pending quit is taken
before a pending restart. A request that is not a regular file of the user
(symlink, FIFO, someone else's) is dropped unread. A restart asked for while
another restart's power off runs is counted by it. If the lock or the control
thread cannot be set up, the app does not start.

### Launchers: plain podman and openshell

`podman` and `openshell` in a terminal run the VM's own, like `agenticdesktop podman ...` and
`agenticdesktop openshell ...`: the program is a multi-call binary. A `podman` or `openshell`
that is a link or copy of `agenticdesktop` (or the MSIX alias) is a launcher: it checks the file
stem of `argv[0]` and runs launcher mode (`src/launcher.rs`). The tray program never acts as a
launcher. The host's own `podman` and `openshell` (Docker's link to its CLI, an old OpenShell,
a gateway of its own) are never run, never configured and never in the way; the launcher
reads the app state like `status` does, then:

| App | The launcher |
|-----|--------------|
| Ready | runs the VM's tool with the arguments as they were typed (your home, shared with the VM, is the current directory there) |
| anything else | says `agenticdesktop is not running (state: X)...` and exits 1 |

The app makes them itself when it starts (unix, not a package with aliases) in
`~/.local/share/agenticdesktop/bin`, a directory with nothing else in it, and puts that directory
first on `PATH` in new shells with a marked block in `~/.zshrc` (for zsh users),
`~/.bashrc` and `~/.bash_profile` (those that exist). A terminal opened before that, or one that
has run `podman` already (shells remember where it was), needs `hash -r` or a new tab once.

`agenticdesktop launchers install [DIR]` makes them (and the `PATH` block), `remove` takes them
away (and the block) and `status` shows them. `DIR` is `~/.local/share/agenticdesktop/bin` on Linux
and macOS and the directory of `agenticdesktop.exe` on Windows. It only replaces or removes what is
ours. Any other `podman` or `openshell` in `DIR` is refused and left alone.

| Host | How it gets them |
|------|------------------|
| Linux tarball | `install.sh` links them into `PREFIX/bin` (`INSTALL_LAUNCHERS=0` skips; `--uninstall` removes them) |
| Linux, Homebrew | run `agenticdesktop launchers install` |
| Windows, MSIX | the three aliases, no files |
| Windows, Scoop | the install hooks run `launchers install` and `remove` |
| macOS | the app, when it starts |

### Environment

| Variable | Meaning |
|----------|---------|
| `AGENTICDESKTOP_IMAGE` | what `vmmbox run` takes: `agenticlinux:desktop` (default), `agenticlinux:base` (the old cloud-init image that stages the full OS), `agenticlinux:kde`, ... The VM is named `agenticlinux` whatever the variant. |
| `AGENTICDESKTOP_TIMING` | `1`: `start` and `restart` also print the phases of the start (see "Timings"). The log has them always. |
| `AGENTICDESKTOP_VMMBOX` | the vmmbox to use. Without it: next to this executable, `PATH`, `/opt/homebrew/bin`, `/home/linuxbrew/.linuxbrew/bin`, `/usr/local/bin`, Scoop's shims. |
| `AGENTICDESKTOP_OPENSHELL_PORT` | the host's loopback port for the gateway (default 17671) |
| `AGENTICDESKTOP_SSH` | a program to use instead of searching, or `none` for a host without it |
| `AGENTICDESKTOP_ARGV0` | Windows only, a testing hook: a name (`podman`, `openshell`) taken as `argv[0]` for launcher detection. While it is set, `agenticdesktop.exe` runs as that launcher. |

## How it works

The engine (`src/engine.rs`) is one thread with a state machine. The tray, the
daemon and the tests only watch it and send it Quit or Restart.

1. **Boot or adopt.** `vmmbox ps -a --json` says what exists. A running VM is adopted. Otherwise `vmmbox run <image>` pulls (only if the image is missing), creates and starts it; it returns once the guest has let it log in over ssh. A VM that exists keeps the image it was made from, unless `AGENTICDESKTOP_IMAGE` names one: an old `agenticlinux:base` VM takes the old path below with no setting at all.
2. **Configuring (desktop image).** The guest is an ordinary cloud-init VM: vmmbox's first-boot seed creates the host's account (name, uid, gid), installs the ssh key and mounts the shared home. What belongs to AgenticDesktop is done by `/usr/lib/agenticdesktop/provision.sh` in the image, which the engine runs once per start, as root, in one ssh login (`vmmbox run <image> bash -c ...`, which also waits while the guest still refuses ssh): `sudo -n env VMMBOX_USER=<name> VMMBOX_UID=<uid> VMMBOX_GID=<gid> VMMBOX_HOME=<host home as the guest sees it> /usr/lib/agenticdesktop/provision.sh`. The script is idempotent and takes a few milliseconds when nothing changes. It writes the per-user state and config files outside the shared home (next section), sets linger, starts `podman.socket` and `openshell-gateway.service` without waiting for them (a user preset in the image enables them for every user) and registers the gateway for the VM's own `openshell` (a user unit ordered after the gateway). It prints status lines (`isolation=`, `next_boot=`, `state=`) that the engine reads. A guest without the script, a script that fails, and one that prints no status are each an Error that says so. The host's side comes up beside it: both forwarders start (steps 5 and 6), then podman and the gateway are asked together every 15 ms through the forwards, until podman answers `GET /_ping` with `200 OK` and the gateway answers a TLS hello. A listening socket is not proof. Ready is published in the same change as the last answer. If they do not answer within 90 s the state is Error: with podman's journal lines when podman is the one that is silent, naming the gateway otherwise. While Ready, podman is asked every 30 s, and two failed asks in a row turn the state into Error. A host with no OpenSSH client asks inside the guest instead (one `vmmbox run` each, so slower).
3. **Old image (`agenticlinux:base`).** The cloud-init image is small and stages the full OS in the background (`agenticlinux-stage.service`, `bootc switch`). A probe in the VM tells whether the full OS is running. When a deployment is staged and the unit is done, the engine stops and runs the VM again. A failed stage unit is an Error that points at `journalctl -u agenticlinux-stage`. While the download runs, the state is Staging with its age and size. Then idempotent scripts write the isolation files (next section), enable linger, enable and start `podman.socket` and `openshell-gateway`, wait for the gateway on 127.0.0.1:17670 in the VM, and register it for the VM's own `openshell`. Ready needs the same two answers. To switch an old VM to the desktop image: `agenticdesktop stop`, `vmmbox rm agenticlinux` (the VM's own disk goes; your shared home does not), then `agenticdesktop start`. To stay on the old image for a new VM: `AGENTICDESKTOP_IMAGE=agenticlinux:base`.
4. **States.** Desktop image: Checking, then Pulling image (only when the image is not on disk yet; the bar follows the downloaded file), Starting (a created or stopped VM, until Ready), Configuring (only when `provision.sh` reports that it changed something: a created VM, a new user), Ready. A start of a VM that is already provisioned stays Starting until Ready; an adopted one stays Checking (its waiting for the answers shows as detail text). There is no Staging and no second boot.
5. **Podman on the host.** vmmbox picks a new ssh port at each boot. On unix a supervised `ssh -N -L` forwards the VM's podman socket to `<state dir>/podman.sock` for `DOCKER_HOST=unix://...` clients that are not the launcher's (an IDE, say). If the state directory cannot be used, the cache dir's `agenticdesktop` is tried, then `/tmp/agenticdesktop-<uid>`. The socket path is at most 99 bytes, always in a verified private directory, never a shared path. Nothing is registered with a host `podman`.
6. **OpenShell on the host.** A supervised `ssh -N -L 127.0.0.1:17671:127.0.0.1:17670` (`AGENTICDESKTOP_OPENSHELL_PORT` changes the host's port) puts the gateway on the host, for clients that are not the launcher's. Forwarders restart with backoff (200 ms, doubling up to 30 s), and at once when the VM's ssh port changes. Nothing is registered with a host `openshell`.
7. **Quit** (tray Quit, `agenticdesktop stop`, SIGTERM, SIGINT, SIGHUP, a Windows console close or logoff) stops the forwarders, then powers the VM off. The process exits after that. A second Quit waits for the first. If the app is killed hard, the next start adopts the running VM.

### The VM and your home directory

vmmbox shares the host user's home with the VM. On Linux the VM account's home is
the host's home. The app keeps its data out of it, with files written by sudo under
`/etc` and `/var/lib` of the VM only, in
`/var/lib/agenticdesktop/<uid>/{config,state,data,containers}`:

- podman's storage (graphroot, set by `/etc/containers/storage.rootless.conf.d/<uid>/50-agenticdesktop.conf`);
- the XDG directories of podman and the gateway: drop-ins in `/etc/systemd/user` for `podman.service` and `openshell-gateway.service` read `.env` files there. The gateway unit is `ProtectSystem=strict`, so its drop-in makes the directory writable and repeats `ExecStartPre`;
- for `podman.service` only, `CONTAINERS_CONF_OVERRIDE` names a `podman-service.conf` with `image_volume_mode = "ignore"` (in `/usr/lib/agenticdesktop` of the desktop image, `/etc/agenticdesktop` on the old one): containers made through the API get no anonymous volume for an image's `VOLUME`, which OpenShell refuses. podman in the VM's terminal behaves as usual;
- `agenticdesktop podman` and `openshell` load the same `.env` files. They set `XDG_CONFIG_HOME` and `XDG_DATA_HOME`, so a containers `storage.conf` in the shared home is not read by them or by the units. They refuse to run in a VM that is not set up yet (run `agenticdesktop start`);
- `agenticdesktop shell` is a plain shell, so a `storage.conf` or openshell config in the shared home still applies there.
- A command run over ssh has no login session, and rootless podman then warns that there is no systemd user session. The image configures podman's `cgroupfs` manager and file event log for that. The app also sets `XDG_RUNTIME_DIR=/run/user/<uid>` (and `DBUS_SESSION_BUS_ADDRESS` when `/run/user/<uid>/bus` exists) in `agenticdesktop podman`, `openshell` and `shell` when the login brought none.

User services of the host account are kept out of the VM too:

- user services of the host account (in `~/.config/systemd/user`, for example its gateways) are not run in the VM. The VM's user manager gets `XDG_CONFIG_HOME=/var/lib/agenticdesktop/<uid>/config` from `/etc/systemd/system/user@<uid>.service.d/50-agenticdesktop.conf`, so it finds no units in the shared home;
- the app's own units (`podman.socket`, `podman.service`, `openshell-gateway.service`) are in `/usr/lib` and `/etc/systemd/user` and keep working;
- this applies from the next boot of the VM, because the user manager is already running when the app writes the drop-in.

The same provisioning writes `DefaultTimeoutStopSec=8s` drop-ins for the system and
user managers, also from the next VM boot, so a power off is quick.

### Timings

Every start records how long each phase took, in milliseconds since the start of the cycle (a
restart counts from the request, with its power off). The log has one line per phase
(`timing: podman_answers at 2039 ms (warm start)`), `agenticdesktop status` a `Last start` line, and
`status --json` a `timing` object (all fields optional; `null` when there was no start yet):

| Field | Phase |
|-------|-------|
| `kind` | `cold` (no VM yet), `warm` (a stopped VM), `adopted` (a running VM), `legacy` (the old image) |
| `power_off_ms` | a restart's power off |
| `vm_found_ms` | `vmmbox ps` answered |
| `pulled_ms` | the image and the QEMU bundle were downloaded (only when this start pulled) |
| `vm_up_ms` | `vmmbox run` returned: the VM runs and the guest accepted an ssh login |
| `provisioned_ms` | `provision.sh` ran in the guest (desktop image only; the guest has started podman's socket and the gateway) |
| `ssh_ok_ms` | the first forwarder's ssh connection is up |
| `forwarders_ready_ms` | both forwards are bound on the host (never missing in a Ready start that forwards) |
| `podman_answers_ms`, `gateway_answers_ms` | the first successful ask of each, through its own forward once that is bound (they run at once, so either can come first, and `forwarders_ready_ms` may fall between them) |
| `ready_ms` | Ready was published; at most one probe interval after the later answer |

`start` and `restart` print `Ready in <seconds> s` measured by the command itself, a few
milliseconds more than `ready_ms` (the daemon's start and one look at the status file, every 10 ms).
With `AGENTICDESKTOP_TIMING=1` they also print the phases. How to read them: `vm_up_ms` is
vmmbox (QEMU, the guest boot, sshd); `provisioned_ms - vm_up_ms` is one ssh login that runs
`provision.sh` (the forwarders bind during it, so `ssh_ok_ms` and `forwarders_ready_ms` usually fall
before `provisioned_ms`); what follows until the answers is the guest's own services coming up.
The app adds no waiting of its own to that.

`bench/bench.sh` repeats starts and prints the median, minimum and maximum of every phase:

```sh
AGENTICDESKTOP=$PWD/target/release/agenticdesktop VMMBOX=vmmbox bench/bench.sh -n 10            # cold, warm, adopted
AGENTICDESKTOP=... VMMBOX=... bench/bench.sh -n 10 --warm                                       # one mode
VMMBOX_HOME=/scratch/vmmbox-home AGENTICDESKTOP=... VMMBOX=... bench/bench.sh --first-install -n 3
```

Cold removes the VM and the app's state files (not the pulled image or the QEMU bundle); warm
stops the app (and so the VM) before each start; adopted kills the app and its ssh forwards
without stopping the VM; `--first-install` deletes `VMMBOX_HOME` before each run (give it a scratch
directory). It needs python3 for the JSON.

### Power off in under 30 seconds

One bounded path (`src/poweroff.rs`) serves Quit, `stop`, `restart` and the daemon's
shutdown. The budget is 30 s from the request to "the VM is off":

- `vmmbox stop` asks the guest to power off, and (old image only) a guest-side step stops the app's user units and syncs the disks (5 s at most). The desktop image stops its units and syncs in its own shutdown (short stop timeouts), and the step costs a login, so it is skipped;
- the guest gets 15 s to go gracefully, then `vmmbox stop` is killed;
- if QEMU still runs, it gets SIGTERM, up to 5 s, then SIGKILL, up to 5 s (`taskkill /T /F` on Windows), after checking that the pid is a QEMU;
- with QEMU gone, `virtiofsd` gets 2 s to exit by itself, then SIGTERM and SIGKILL, 1 s each (macOS and Linux).

With the desktop image a power off takes about half a second (vmmbox's own). A forced stop is a power cut for the guest, and the next boot replays its journals.
The log says what happened, and `agenticdesktop status` has a `Last stop:` line
(`status --json` has `stopped_forced`, `last_stop_seconds` and `last_stop`). A QEMU
that survives SIGKILL is reported as an Error and `stop` exits 1.

## Layout

The library is toolkit-free: lifecycle, the tray's menu model (`src/view.rs`), the
vmmbox driver (a `Driver` trait with the real CLI and a fake), the ssh arguments and
the status text. The tray is a thin front-end: `src/sni.rs` (Linux, through ksni) and
`src/tray.rs` (macOS and Windows). Two executables use the library: `src/main.rs`
(`agenticdesktop`) and `src/tray_main.rs` (`agenticdesktop-tray`). `src/launcher.rs`
and `src/launchers.rs` are launcher mode and the `launchers` command, `src/control.rs`
is the request files, and `src/files.rs` is the state directory. `src/apps.rs` is what starts each
agent's web UI in the VM, and `src/gate.rs` the loopback ports they are served on.

## Troubleshooting

- **`vmmbox not found`**: install it, or set `AGENTICDESKTOP_VMMBOX`. **`too old (no ps --json)`**: update it.
- **Staging seems stuck** (old image only): the full OS is several GB. In `agenticdesktop shell`, run `journalctl -fu agenticlinux-stage` and `bootc status`.
- **Error: `the VM's image has no /usr/lib/agenticdesktop/provision.sh`** or `could not provision the VM`: the VM was made from an image without the script, or the script failed (the message has its output). `agenticdesktop stop`, `vmmbox rm agenticlinux`, then `agenticdesktop start` makes the VM again from the current image.
- **A launcher says `agenticdesktop is not running`**: the app is not Ready. Run `agenticdesktop start`.
- **Plain `podman` is still the host's own**: this terminal predates the launchers' `PATH` entry, or has run `podman` before. Open a new tab, or `hash -r`. `agenticdesktop status` says which `podman` comes first.
- **OpenShell says the gateway is not running**: in `agenticdesktop shell`, run `systemctl --user status openshell-gateway`. Another gateway may hold the host port; set `AGENTICDESKTOP_OPENSHELL_PORT`.
- **Slow power off**: after 15 s QEMU is ended and the log says `VM did not power off in 15 s, stopped it forcibly`. If it happens at every stop, look at what runs at guest shutdown (`journalctl -b -1 -u user@1000.service`). The 8 s drop-ins apply from the next guest boot. If QEMU crashes at teardown, it may leave a large `core.<pid>` file in the home. Delete it.
- **Windows, which exe**: if output appears after the prompt, or `agenticdesktop start` returns at once, the command is not the console `agenticdesktop.exe` (check `Get-Command agenticdesktop`). If a console window flashes when the tray starts, a shortcut runs the wrong exe.
- **Windows, closing and signing out**: Windows gives a closing program only a few seconds, and a clean power off can take longer. Quit from the tray or run `agenticdesktop stop` before signing out or shutting down.
- **`refusing to use ...: it has mode 755`** (or `is owned by uid ...`, `is not a real directory`): the state directory is not private to you. If it is yours, `chmod 700` it. If not, remove it. The log is in the same directory.

## Not verified

The desktop image path was run on Linux x86_64 with KVM only. Not run: macOS (HVF), Windows
(WHPX), aarch64, the tray front-ends and the packages (Windows has no unix sockets in std, so
there podman is asked through the guest and only the gateway through the forwarded port). The
old `agenticlinux:base` path is unchanged and covered by the tests with the fake vmmbox only.
The four web UIs were run in a real VM of the desktop image, with the Podman driver, on Linux
x86_64. Not run: a chat with a model in OpenClaw or Hermes.

## Building and testing

```sh
cd agenticdesktop
cargo test                      # no display needed
cargo build --release
cargo run                       # the tray; needs a desktop session
cargo run -- daemon             # headless
```

The release build makes `agenticdesktop` and `agenticdesktop-tray`. Windows ships
both. Linux and macOS package only `agenticdesktop`.

- The unit tests use a fake `Driver`: the desktop start (provisioning once per start, for the right account; a missing script, a failing one and one that prints no status), and the old image taking its own path. The old image's guest scripts also run for real with bash against a scratch directory standing in for `/etc` and `/var/lib`.
- `tests/daemon.rs` runs the real binary against a fake vmmbox: boot, adoption, staging then restart (old image), the desktop image's start (one provisioning run, no staging, `Ready in`, the timing in `status --json`, an image without `provision.sh`), `status` while starting, Quit by signal or `stop`, a `vmmbox stop` that never returns and a fake QEMU that is ended, and `start`, `restart` and `stop` against stale and slow state (Unix only).
- `tests/launcher.rs` (Unix only) runs the binary as `podman` and `openshell` in front of fake host clients that must never run, a fake status file and lock: the VM's tool with the arguments untouched, the not-ready message, and `launchers install` and `remove`. `tests/exes.rs` checks the Windows exe subsystems.
- Hidden, debug-only hooks keep tests from leaving daemons: `AGENTICDESKTOP_TEST_EXIT_AFTER_SECS` and `AGENTICDESKTOP_TEST_STOP_BUDGET_MS`.
- `packaging/version.sh` prints `<MAJOR>.<MINOR>.<commit count>` (`--apply` writes it into `Cargo.toml` and `Cargo.lock`). `packaging/render.sh` renders the Homebrew and Scoop templates from a checksum file.
- CI (`.github/workflows/agenticdesktop.yml`) runs `cargo fmt --check`, clippy with `-D warnings` and the tests on Linux, macOS and Windows, builds release binaries, and packages the tarballs, `.dmg` and `.msixbundle` as workflow artifacts kept for 3 days.

Apache-2.0, like the rest of the repository.
