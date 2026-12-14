# agenticdesktop

A tray app for AgenticLinux, in the style of Podman Desktop. It runs on the host
and owns one VM. It runs the VM only through the
[vmmbox](https://github.com/ericcurtin/vmmbox) CLI, boots the AgenticLinux
cloud-init image in it, and connects the host to what is inside:

- the host's `podman` talks to the VM's rootless podman;
- the host's `openshell` talks to the OpenShell gateway in the VM;
- `agenticdesktop shell`, `podman` and `openshell` run the VM's own tools;
- with the launchers (below), a plain `podman` or `openshell` in any terminal
  works against the VM while the app runs.

## Install

You need vmmbox with `ps --json` (newer than 0.1.46; with an older one
`agenticdesktop status` says "update vmmbox"):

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
agenticdesktop start           # starts a daemon in the background, waits until Ready
agenticdesktop stop            # power the VM off in under 30 s; also quits a running app
agenticdesktop restart         # waits until the VM is Ready again
agenticdesktop shell           # a shell in the VM
agenticdesktop podman ps -a    # the VM's podman, in the current directory
agenticdesktop openshell sandbox list   # the VM's openshell
agenticdesktop launchers install [DIR]  # podman and openshell launchers; also: remove, status
agenticdesktop --version
```

The tray menu has two items, **Open** and **Quit**. A left click on the tray icon on
Linux, and a double click on Windows, is Open. Open shows the web UI in the default
browser: the state (Pulling image, Starting, Staging the full OS, Configuring, Ready,
Shutting down, or Error with a reason), a progress bar for the image download and the
OS staging, and whether Podman and OpenShell are ready: nothing to copy, `podman` and
`openshell` in a terminal just work (see the launchers below). `status` and the log say more.

The web UI is served on `127.0.0.1:17672` (any free port when that is taken; the log says
which), to this host only, and refuses requests whose `Host` is not its own. The page polls
`/api/status` once a second. The bar of the image download follows the file vmmbox is
writing, which vmmbox itself reports only on a terminal. The OS staging inside the VM is the share
of the image's layers (by compressed size, from `skopeo inspect`) that are in the guest's ostree
repository, looked at every few seconds; once all are there the page says it is installing,
which has no total and shows no percentage.

- `start` waits for Ready. It believes the status only of the daemon it started or one that is still alive.
- `restart` waits for the restart it asked for, counted by the `restarts` counter in the status file, not for an older Ready.
- `stop` prints `stopped` only when vmmbox says the VM is off.
- Only one instance runs (a lock in the state directory). Failures go to the log and the status, never a dialog. An error retries after 30 s, doubling to 5 minutes. `agenticdesktop restart` retries at once.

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
`agenticdesktop-<uid>-quit` and `-restart`, polled every 250 ms. The app claims a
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
| `AGENTICDESKTOP_IMAGE` | what `vmmbox run` takes: `agenticlinux` (default), `agenticlinux:kde`, ... The VM is named `agenticlinux` whatever the variant. |
| `AGENTICDESKTOP_VMMBOX` | the vmmbox to use. Without it: next to this executable, `PATH`, `/opt/homebrew/bin`, `/home/linuxbrew/.linuxbrew/bin`, `/usr/local/bin`, Scoop's shims. |
| `AGENTICDESKTOP_OPENSHELL_PORT` | the host's loopback port for the gateway (default 17671) |
| `AGENTICDESKTOP_SSH` | a program to use instead of searching, or `none` for a host without it |
| `AGENTICDESKTOP_ARGV0` | Windows only, a testing hook: a name (`podman`, `openshell`) taken as `argv[0]` for launcher detection. While it is set, `agenticdesktop.exe` runs as that launcher. |

## How it works

The engine (`src/engine.rs`) is one thread with a state machine. The tray, the
daemon and the tests only watch it and send it Quit or Restart.

1. **Boot or adopt.** `vmmbox ps -a --json` says what exists. A running VM is adopted. Otherwise `vmmbox run <image>` pulls, creates and starts it.
2. **Staging (first run).** The cloud-init image is small and stages the full OS in the background (`agenticlinux-stage.service`, `bootc switch`). A probe in the VM tells whether the full OS is running. When a deployment is staged and the unit is done, the engine stops and runs the VM again. A failed stage unit is an Error that points at `journalctl -u agenticlinux-stage`. While the download runs, the state is Staging with its age and size.
3. **Configuring.** Idempotent scripts first write the isolation files (next section), then enable linger, enable and start `podman.socket` and `openshell-gateway`, wait for the gateway on 127.0.0.1:17670 in the VM, and register it for the VM's own `openshell` (inside the VM).
4. **Ready** means the units are up, the gateway answers, and the guest's podman answers `GET /_ping` with `200 OK` on `/run/user/<uid>/podman/podman.sock`. A listening socket is not proof. The ask is repeated for up to 90 s, then the state is Error with the last podman journal lines. While Ready, podman is asked every 30 s, and two failed asks in a row turn the state into Error.
5. **Podman on the host.** vmmbox picks a new ssh port at each boot. On unix a supervised `ssh -N -L` forwards the VM's podman socket to `<state dir>/podman.sock` for `DOCKER_HOST=unix://...` clients that are not the launcher's (an IDE, say). If the state directory cannot be used, the cache dir's `agenticdesktop` is tried, then `/tmp/agenticdesktop-<uid>`. The socket path is at most 99 bytes, always in a verified private directory, never a shared path. Nothing is registered with a host `podman`.
6. **OpenShell on the host.** A supervised `ssh -N -L 127.0.0.1:17671:127.0.0.1:17670` (`AGENTICDESKTOP_OPENSHELL_PORT` changes the host's port) puts the gateway on the host, for clients that are not the launcher's. Forwarders restart with backoff, and at once when the VM's ssh port changes. Nothing is registered with a host `openshell`.
7. **Quit** (tray Quit, `agenticdesktop stop`, SIGTERM, SIGINT, SIGHUP, a Windows console close or logoff) stops the forwarders, then powers the VM off. The process exits after that. A second Quit waits for the first. If the app is killed hard, the next start adopts the running VM.

### The VM and your home directory

vmmbox shares the host user's home with the VM. On Linux the VM account's home is
the host's home. The app keeps its data out of it, with files written by sudo under
`/etc` and `/var/lib` of the VM only, in
`/var/lib/agenticdesktop/<uid>/{config,state,data,containers}`:

- podman's storage (graphroot, set by `/etc/containers/storage.rootless.conf.d/<uid>/50-agenticdesktop.conf`);
- the XDG directories of podman and the gateway: drop-ins in `/etc/systemd/user` for `podman.service` and `openshell-gateway.service` read `.env` files there. The gateway unit is `ProtectSystem=strict`, so its drop-in makes the directory writable and repeats `ExecStartPre`;
- `agenticdesktop podman` and `openshell` load the same `.env` files. They set `XDG_CONFIG_HOME` and `XDG_DATA_HOME`, so a containers `storage.conf` in the shared home is not read by them or by the units. They refuse to run in a VM that is not set up yet (run `agenticdesktop start`);
- `agenticdesktop shell` is a plain shell, so a `storage.conf` or openshell config in the shared home still applies there.

User services of the host account are kept out of the VM too:

- user services of the host account (in `~/.config/systemd/user`, for example its gateways) are not run in the VM. The VM's user manager gets `XDG_CONFIG_HOME=/var/lib/agenticdesktop/<uid>/config` from `/etc/systemd/system/user@<uid>.service.d/50-agenticdesktop.conf`, so it finds no units in the shared home;
- the app's own units (`podman.socket`, `podman.service`, `openshell-gateway.service`) are in `/usr/lib` and `/etc/systemd/user` and keep working;
- this applies from the next boot of the VM, because the user manager is already running when the app writes the drop-in.

The same provisioning writes `DefaultTimeoutStopSec=8s` drop-ins for the system and
user managers, also from the next VM boot, so a power off is quick.

### Power off in under 30 seconds

One bounded path (`src/poweroff.rs`) serves Quit, `stop`, `restart` and the daemon's
shutdown. The budget is 30 s from the request to "the VM is off":

- `vmmbox stop` asks the guest to power off, and a guest-side step stops the app's user units and syncs the disks (5 s at most);
- the guest gets 15 s to go gracefully, then `vmmbox stop` is killed;
- if QEMU still runs, it gets SIGTERM, up to 5 s, then SIGKILL, up to 5 s (`taskkill /T /F` on Windows), after checking that the pid is a QEMU;
- with QEMU gone, `virtiofsd` gets 2 s to exit by itself, then SIGTERM and SIGKILL, 1 s each (macOS and Linux).

A forced stop is a power cut for the guest, and the next boot replays its journals.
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
is the request files, and `src/files.rs` is the state directory.

## Troubleshooting

- **`vmmbox not found`**: install it, or set `AGENTICDESKTOP_VMMBOX`. **`too old (no ps --json)`**: update it.
- **Staging seems stuck**: the full OS is several GB. In `agenticdesktop shell`, run `journalctl -fu agenticlinux-stage` and `bootc status`.
- **A launcher says `agenticdesktop is not running`**: the app is not Ready. Run `agenticdesktop start`.
- **Plain `podman` is still the host's own**: this terminal predates the launchers' `PATH` entry, or has run `podman` before. Open a new tab, or `hash -r`. `agenticdesktop status` says which `podman` comes first.
- **OpenShell says the gateway is not running**: in `agenticdesktop shell`, run `systemctl --user status openshell-gateway`. Another gateway may hold the host port; set `AGENTICDESKTOP_OPENSHELL_PORT`.
- **Slow power off**: after 15 s QEMU is ended and the log says `VM did not power off in 15 s, stopped it forcibly`. If it happens at every stop, look at what runs at guest shutdown (`journalctl -b -1 -u user@1000.service`). The 8 s drop-ins apply from the next guest boot. If QEMU crashes at teardown, it may leave a large `core.<pid>` file in the home. Delete it.
- **Windows, which exe**: if output appears after the prompt, or `agenticdesktop start` returns at once, the command is not the console `agenticdesktop.exe` (check `Get-Command agenticdesktop`). If a console window flashes when the tray starts, a shortcut runs the wrong exe.
- **Windows, closing and signing out**: Windows gives a closing program only a few seconds, and a clean power off can take longer. Quit from the tray or run `agenticdesktop stop` before signing out or shutting down.
- **`refusing to use ...: it has mode 755`** (or `is owned by uid ...`, `is not a real directory`): the state directory is not private to you. If it is yours, `chmod 700` it. If not, remove it. The log is in the same directory.

## Not verified

Not tried on a real VM here: the effect of the user-manager and stop-timeout
drop-ins on a real guest boot, a real power off, and the Windows and macOS
front-ends and packages.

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

- The unit tests use a fake `Driver`. The guest scripts also run for real with bash against a scratch directory standing in for `/etc` and `/var/lib`.
- `tests/daemon.rs` runs the real binary against a fake vmmbox: boot, adoption, staging then restart, `status` while starting, Quit by signal or `stop`, a `vmmbox stop` that never returns and a fake QEMU that is ended, and `start`, `restart` and `stop` against stale and slow state (Unix only).
- `tests/launcher.rs` (Unix only) runs the binary as `podman` and `openshell` in front of fake host clients that must never run, a fake status file and lock: the VM's tool with the arguments untouched, the not-ready message, and `launchers install` and `remove`. `tests/exes.rs` checks the Windows exe subsystems.
- Hidden, debug-only hooks keep tests from leaving daemons: `AGENTICDESKTOP_TEST_EXIT_AFTER_SECS` and `AGENTICDESKTOP_TEST_STOP_BUDGET_MS`.
- `packaging/version.sh` prints `<MAJOR>.<MINOR>.<commit count>` (`--apply` writes it into `Cargo.toml` and `Cargo.lock`). `packaging/render.sh` renders the Homebrew and Scoop templates from a checksum file.
- CI (`.github/workflows/agenticdesktop.yml`) runs `cargo fmt --check`, clippy with `-D warnings` and the tests on Linux, macOS and Windows, builds release binaries, and packages the tarballs, `.dmg` and `.msixbundle` as workflow artifacts kept for 3 days.

Apache-2.0, like the rest of the repository.
