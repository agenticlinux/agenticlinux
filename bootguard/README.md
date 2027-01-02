# bootguard

Automatic rollback for a failed bootc update, whether it is applied at once
(`bootc upgrade --apply`) or staged and applied at a later reboot or poweroff.

A newly applied deployment gets a limited number of boot attempts. If it does not
come up healthy within them, the machine returns to the previous deployment by
itself and remembers not to try that image again. This covers failures that never
reach userspace (bad kernel or initramfs, kernel panic, root cannot be mounted)
and failures after it (failed or hung health checks, hung boot, emergency mode).

It is a single Rust binary, a Makefile and four systemd units, for any
bootc-based distribution (see [Adopting bootguard in your image](#adopting-bootguard-in-your-image)).
It supports two boot stacks: ostree with GRUB, and bootc's composefs backend with
systemd-boot (see [Boot stacks](#boot-stacks)). It replaces
[greenboot](https://github.com/fedora-iot/greenboot-rs); do not install both.
See [Compared with greenboot](#compared-with-greenboot).

## Compared with greenboot

Same qemu setup and failing images for both tools (Fedora, greenboot 0.16.4,
bootc 1.16.13, XFS root, GRUB). "Worked around" means greenboot with its rollback
trigger fixed (`Conflicts=final.target`) and an XFS freeze after each `grubenv`
edit; on ext4 only the first is needed.

| # | Failure | greenboot as shipped | greenboot, worked around | bootguard |
|---|---|---|---|---|
| 1a | Garbage kernel | Stuck at the GRUB menu | Rolled back | Rejected before reboot, or rolled back |
| 1b | Truncated kernel | Not run | Firmware hangs | **Rejected before reboot** |
| 2 | Kernel panic | Not run | **Hangs forever** | Rolled back |
| 3 | Initramfs cannot mount root | Not run | **Stuck in the emergency shell** | Rolled back |
| 4a | Health check fails | **Reboot loop, never rolls back** (32 boots in 7 min) | Rolled back | Rolled back |
| 4b | Hang before health checks | Not run | **Hangs forever** | Rolled back |
| 4c | Emergency mode (bad fstab) | Not run | **Stuck** (root is locked) | Rolled back |
| 4d | Health check hangs | Not run | **Stays on the bad image** | Rolled back |

"Not run" rows were not tried against stock greenboot. Its rollback trigger never
runs there, so even 4a, the case it is designed for, fails.

Why greenboot misses these:

- **Its rollback trigger never runs.** The unit has no `Conflicts=final.target`, so
  `fallback=1` and the next-deployment id are never written. GRUB has nothing to
  fall back to. On ext4, after three failed checks greenboot stops with "no
  next-deployment-id set" and stays on the bad image.
- **GRUB reads a stale `grubenv` on XFS.** It cannot replay the journal, so counter
  decrements were lost (stuck at 2 for 40 boots).
- **Its counter starts only after a health check fails in userspace.** A boot that
  never reaches userspace is never counted. Adding `panic=5`, `rd.emergency=reboot`
  or a systemd job timeout to greenboot only turned hangs into endless reboot
  loops (27, 18+ and repeating boots, none rolled back).
- **No timeouts and no pre-reboot validation.** A hanging check blocks forever, and
  a bad image is only discovered by booting it.

What bootguard does about each: it arms the counter before the first boot and lets
GRUB count every attempt (2, 3, 4b, 4c); preflights the staged image (1a, 1b, 2, 3,
4c); runs a watchdog and per-check timeouts (4b, 4c, 4d); writes `grubenv` in place
and checkpoints `/boot` (XFS); and remembers rejected digests so an update timer
does not re-apply them.

## Boot stacks

The flow below is the same on both; only the boot counter differs. The stack is
detected from `bootc status` at run time.

| | ostree + GRUB | composefs + systemd-boot |
|---|---|---|
| Counter | `bg_counter` in `grubenv`, decremented by a snippet in `custom.cfg` | The boot entry's name: `x+3.conf`, renamed `x+2-1.conf` by systemd-boot on each attempt |
| Arm | Write the counter before ostree finalizes | Rename the staged entry in `/boot/loader/entries.staged` before bootc finalizes |
| Exhausted | GRUB boots entry 1 | The entry is bad (`+0-3`) and sorts last, so the previous deployment boots |
| Confirm | Clear the variables | Strip the counter from the entry |
| Make rollback permanent | `bootc rollback` | Already permanent: the bad entry stays demoted |
| Discard a staged update | Remove `/run/ostree/staged-deployment` | Remove `/run/composefs/staged-deployment` and `entries.staged` |
| Preflight reads | The staged ostree deployment | The staged image, mounted read-only with `mount.composefs` |

systemd-boot is only supported by bootc's composefs backend; bootc refuses it on
the ostree backend (`bootupd is required for ostree-based installs`), and ostree
keeps its kernels on a filesystem systemd-boot cannot read. A composefs image needs
`systemd-boot-unsigned` and an initramfs built with bootc's dracut module
(`dracut --omit ostree --add bootc`).

`systemd-bless-boot.service` is masked (`dist/etc/systemd/system`): it would bless a
boot without our health checks, and Fedora's SELinux policy denies its rename on
the FAT ESP anyway. bootguard does the rename itself, from `/usr/bin`, which runs
unconfined.

## How it works

1. **Arm (shutdown, before the update is finalized).** Preflight the staged image.
   If it is bad, discard it. Otherwise start a trial with 3 boot attempts.
2. **Count (bootloader).** GRUB or systemd-boot decrements the counter on every
   boot attempt and, at zero, boots the previous deployment. A boot that never
   reaches userspace is still counted.
3. **Assess (early boot).** On the trial deployment, start the watchdog. On the
   previous deployment after a fallback, make the rollback permanent and reject
   the image. If ostree could not finalize it, it never got to boot: show ostree's
   message and let it be tried again.
4. **Check (after `multi-user.target`).** Pass: confirm the trial. Fail: reboot for
   another counted attempt, or roll back now on the last one.
5. **Watchdog.** A trial boot not confirmed within `TRIAL_TIMEOUT` is rebooted.

A local SELinux module can stop a newer image's policy from building, and then ostree
cannot finalize the update. Build such modules into the image instead of loading them
on the machine.

One binary, `/usr/bin/bootguard`, four units:

| Unit | When | Command |
|---|---|---|
| `bootguard-arm.service` | Shutdown, before `ostree-finalize-staged` or `bootc-finalize-staged` | `arm` |
| `bootguard-boot.service` | `sysinit.target` | `boot` |
| `bootguard-check.service` | After `multi-user.target`, trial only | `check` |
| `bootguard-watch.service` | Started by `boot`, trial only | `watch` |

### Preflight

`arm` refuses a staged image if any of these fail:

- **Kernel**: valid PE32+, EFI zboot or bzImage structure, not truncated (a raw
  arm64 `Image` only needs its header).
- **Initramfs**: a sequence of cpio archives, plain or compressed, with zero padding
  between them, as the kernel takes it. Each compressed one must pass its integrity
  test (`zstd`, `gzip`, `xz`, `lz4`, `bzip2`; skipped with a note if not installed,
  and for `gzip` and `xz` so is all that follows), and `070702` checksums must match.
  Other data is refused. If no archive is compressed, one must hold an
  executable `init` or a symlink (its target is not followed).
- **`root=`** in `usr/lib/bootc/kargs.d/*.toml` (parsed as TOML, honouring
  `match-architectures`) must name an existing device.
- **fstab** (staged, booted and image copies): local-device entries must exist
  unless `nofail`, `noauto` or `bind`.
- **The tool**: the image must contain an executable `/usr/bin/bootguard` (or, when
  `LEGACY_NAME` is set, `/usr/bin/<LEGACY_NAME>`; see
  [Upgrading from the former name](#upgrading-from-the-former-name)). Without it a
  trial boot could never be confirmed.

A refused image is unstaged, recorded in `/var/lib/bootguard/rejected`,
and announced in `/etc/motd.d/bootguard`. If the registry still serves
it, the next `bootc upgrade` stages it again and `arm` discards it again. A new
digest is tried normally.

### Health checks

1. `REQUIRED_UNITS` must be active; with `FAIL_ON_FAILED_UNITS=true`, no unit may
   have failed (an unanswerable `systemctl` counts as failure).
2. `check/required.d/*` run in order; the first failure fails the boot.
3. `check/wanted.d/*` run; failures are only logged.
4. `green.d/*` run on success, `red.d/*` on failure.

Scripts live in `/usr/lib/bootguard/` and `/etc/bootguard/`
(`/etc` overrides by filename; a non-executable override masks the vendor script),
must be executable, and are killed with their process group after `CHECK_TIMEOUT`,
so a hanging check is a failed check.

### Fail-closed behaviour

- A trial whose counter is missing or unreadable is treated as used up.
- If the boot counter cannot be written and checkpointed, `grub.cfg` does not source
  `custom.cfg`, or `bootc status` fails or shows no booted deployment, the update
  is not applied.
- A required check directory that cannot be read fails the boot. So does an
  unreadable `kargs.d` or fstab in preflight.
- Commands whose output we read (`bootc status`, ...) time out after 30 s, and ones
  we only check for success (`bootc rollback`, mounts, `systemctl`) after 60 s, so a
  hung `bootc` cannot stall the boot service that starts the trial's watchdog.
- If a trial boot cannot be assessed (for example the new image's `bootc` is broken),
  it is still guarded: the bootloader's own counter shows a trial is armed, so the
  watchdog starts and each attempt is counted until the bootloader falls back.
- Rolling back is idempotent: if a half-finished rollback left a stale counter, the
  next boot does not swap the failed deployment back to default.
- If a passing trial cannot be cleared in the bootloader state (after retries), it is
  not confirmed, so the watchdog keeps running.
- The watchdog stops only on confirmation and escalates `reboot`, `--force`,
  `--force --force`, then a direct `reboot(2)`. It ignores emergency mode isolation.
  If it cannot be started, the trial is rebooted so GRUB counts the attempt.

### Kernel arguments

`30-bootguard.toml` adds `panic=5 rd.shell=0 rd.emergency=reboot rd.retry=30`, so a
panic or initramfs failure reboots (and is counted) instead of hanging. These are
**always on**: a genuine fault outside an upgrade reboots instead of giving an
emergency shell. Delete the file to opt out; early failures then hang.

## State

| Where | What |
|---|---|
| grubenv `bg_counter`, `bg_target`, `fallback` | Attempts left (`-1` = used up), digest under trial, GRUB entry-1 fallback on load failure (bootguard owns `fallback` during a trial, as greenboot does) |
| `/boot/grub2/custom.cfg` | GRUB snippet between `# BEGIN/END bootguard` (the former name, if one is set); other content kept |
| `/boot/loader/entries/*+N-M.conf` | systemd-boot: the trial's boot entry; N tries left, M done |
| `/var/lib/bootguard/` | `rejected` (digest, time, reason), `last-event.txt`, `trial` (systemd-boot: image digest and composefs id under trial) |
| `/run/bootguard/` | `trial` and `confirmed` markers |

`grubenv` is rewritten in place and `/boot` is then frozen and thawed, because GRUB
reads the file by block list and cannot replay an XFS/ext4 journal. The systemd-boot
ESP is FAT, which has no journal, so a `sync` after the rename is enough.

## Configuration

Defaults: `/usr/lib/bootguard/bootguard.conf`. Override in
`/etc/bootguard/bootguard.conf` (`KEY=VALUE`). Each directory may also hold
`bootguard.conf.d/*.conf`, read in name order after the directory's own file, so an
image can add settings without editing the default file and an administrator can
override single keys. Later files win; `/etc` comes after `/usr/lib`.

| Key | Default | Meaning |
|---|---|---|
| `ENABLED` | `true` | Master switch for `arm`. |
| `PREFLIGHT` | `true` | Check a staged update before rebooting into it. |
| `MAX_ATTEMPTS` | `3` | Boot attempts for the new deployment (1 to 20). |
| `TRIAL_TIMEOUT` | `600` | Seconds before the watchdog reboots (minimum 10). |
| `CHECK_TIMEOUT` | `120` | Seconds each check script may run. |
| `REQUIRED_UNITS` | empty | Units that must be active. |
| `FAIL_ON_FAILED_UNITS` | `false` | Any failed unit fails the boot. |
| `LEGACY_NAME` | empty | Set by an image that shipped the tool under another name; see [Upgrading from the former name](#upgrading-from-the-former-name). Read only from `/usr/lib/bootguard/`. |

## Commands

```
bootguard status      # deployments, trial variables, rejected digests
bootguard preflight   # check the staged update; exit 1 on failure
bootguard clear       # clear trial state and stop the watchdog
bootguard setup       # install the GRUB snippet
bootguard boot|arm|assess|check|watch   # run by systemd
```

Logs: `journalctl -t bootguard`.

## Adopting bootguard in your image

Build bootguard on the image's own base, so that the binary links against the
distribution it runs on, install it with `make install`, enable three units and lint
the result. This is `examples/Dockerfile` (build it from this directory with
`docker build -f examples/Dockerfile .`):

```dockerfile
FROM quay.io/fedora/fedora-bootc:45 AS build
RUN dnf -y install cargo gcc lz4 make
ENV CARGO_HOME=/tmp/cargo
COPY . /src
WORKDIR /src
RUN cargo test --locked && make build && make install DESTDIR=/out

FROM quay.io/fedora/fedora-bootc:45
COPY --from=build /out/ /
RUN systemctl enable bootguard-boot.service bootguard-check.service bootguard-arm.service
RUN bootc container lint
```

`CARGO_HOME` is set because `/root` is a dangling symlink in bootc images while an
image is built, so cargo cannot keep its cache there. Building needs Rust 1.85 or newer (the dependencies need edition 2024), `gcc` and
`make`. The dependencies are `libc`, `serde`, `serde_json` and `toml`.

`make install` honours `DESTDIR` and `PREFIX` and does not enable anything: that is
the image's job (the `systemctl enable` line), or the administrator's on a mutable
system. `make uninstall` removes the files below and the enablement links to the
units under `$(SYSCONFDIR)/systemd/system`. It installs:

| File | Purpose |
|---|---|
| `$(PREFIX)/bin/bootguard` | The binary. |
| `$(PREFIX)/lib/systemd/system/bootguard-{arm,boot,check,watch}.service` | The units, with `ExecStart`/`ExecStop` rewritten to `$(PREFIX)/bin`. |
| `/usr/lib/bootguard/bootguard.conf` | Vendor defaults. |
| `/usr/lib/bootc/kargs.d/30-bootguard.toml` | Kernel arguments (see [Kernel arguments](#kernel-arguments)). |
| `/etc/systemd/system/systemd-bless-boot.service` | Symlink to `/dev/null`, masking the stock blessing (see [Boot stacks](#boot-stacks)). |

The last three paths do not move with `PREFIX`: the binary reads its vendor config
from `/usr/lib/bootguard`, and bootc reads `kargs.d` only under `/usr/lib`. A staged
image is checked for `/usr/bin/bootguard`, so images install with the default
`PREFIX=/usr`. `make uninstall` removes the same files.

Needs either an ostree system on GRUB whose `grub.cfg` sources `custom.cfg` (the
Fedora default), or a composefs system on a systemd-boot that supports boot
counting; otherwise `arm` refuses to apply updates. Arming happens in the
deployment that is running when the update is applied, so the first update that
introduces the tool is not protected. To disable, set `ENABLED=false`, run `clear`,
and remove the marked block from `custom.cfg`.

### systemd's `/boot` automount

On an ostree disk without `/boot` in fstab (BIOS boot from `bootc install to-disk`,
for one), `systemd-gpt-auto-generator` puts an idle-unmounting automount of the EFI
system partition over `/boot`. The boot directory is then out of reach at shutdown,
so `arm` refuses every update and says so. Mask the unit in the image, which leaves
an `x-systemd.automount` entry for `/boot` in fstab working:

```dockerfile
RUN ln -s /dev/null /usr/lib/systemd/system/boot.automount
```

No update can reach a machine that is already installed: run
`sudo systemctl mask boot.automount` on it once, and reboot.

## Upgrading from the former name

Only images that shipped this tool as `agenticlinux-bootguard` need this section.
That release named the binary `/usr/bin/agenticlinux-bootguard`, the units
`agenticlinux-bootguard-*.service` and its directories under `/etc`, `/var/lib` and
`/run` after itself. Machines running it update unattended, and the update is
armed by the old binary of the running deployment and judged by the new binary
afterwards, so both names have to work across one update, and across a rollback in
either direction.

**What the old binary does to the new image.** At shutdown, the old `arm` preflights
the staged image and refuses it unless it contains an executable
`/usr/bin/agenticlinux-bootguard`. An image without that path would be rejected by
every machine in the field, for good. bootguard does not provide the file; the image
does, as a symlink:

```dockerfile
RUN ln -s bootguard /usr/bin/agenticlinux-bootguard
```

**What the image tells bootguard.** One setting in the vendor config turns on the
handling of the former name:

```dockerfile
RUN mkdir -p /usr/lib/bootguard/bootguard.conf.d && \
    echo 'LEGACY_NAME=agenticlinux-bootguard' > /usr/lib/bootguard/bootguard.conf.d/10-legacy.conf
```

With `LEGACY_NAME=X`, bootguard additionally:

1. accepts `/usr/bin/X` as the tool in a staged image, so `arm` does not refuse an
   older image that carries only the former binary (a rollback or `bootc switch` to
   an old image);
2. reads configuration from `/etc/X/bootguard.conf` (and its `bootguard.conf.d`)
   after the vendor files and before `/etc/bootguard`, and check and hook scripts
   from `/usr/lib/X` and `/etc/X`. Priority, lowest first: `/usr/lib/X`,
   `/usr/lib/bootguard`, `/etc/X`, `/etc/bootguard`;
3. reads rejected digests from both `/var/lib/bootguard` and `/var/lib/X`, and
   writes `rejected` and `last-event.txt` to both, creating `/var/lib/X`, so an older
   image's binary after a rollback does not stage the same bad image again. On
   systemd-boot the `trial` record stays in `/var/lib/X` only, where the old binary
   wrote it and reads it;
4. names its GRUB block in `custom.cfg` after `X` (`# BEGIN X v1` ... `# END X`),
   byte for byte as the old binary wrote it. The old binary recognises a block
   by those markers and its text; with another name it would append a second block
   after a rollback, and the boot counter would decrement twice per boot;
5. removes `/etc/motd.d/X` as well as `/etc/motd.d/bootguard` when a trial is
   confirmed.

The `grubenv` variables (`bg_counter`, `bg_target`, `fallback`) and the systemd-boot
entry counters are the same in both names, so the new binary reads a trial the old
one armed and the other way round. `LEGACY_NAME` is read only from
`/usr/lib/bootguard`, because it describes the image, not the machine.

**Units.** The new image must not ship working `agenticlinux-bootguard-*.service`
units (two would arm every update twice); it ships `bootguard-*.service` and enables
them as above. On a machine that ran the old image,
the old enablement symlinks live in `/etc/systemd/system` (for example in
`sysinit.target.wants` and `ostree-finalize-staged.service.requires`). ostree merges
`/etc` three ways on every update: a file that the old image shipped, that the
administrator did not change, and that the new image no longer ships is removed. The
old symlinks are in that class and the new ones arrive in the same merge. A symlink
the administrator touched is kept and points to a unit that no longer exists; a
`.requires` entry to a missing unit makes the unit that requires it fail to start,
so check `ls -l /etc/systemd/system/*.requires` after the first update and remove
dangling links. An image can also ship a unit named `agenticlinux-bootguard-arm.service`
that only runs `/usr/bin/true`, so that a surviving `.requires` link is satisfied;
AgenticLinux does.

**Tests.** The unit tests cover each hand-off: the symlink layout of `/usr/bin` that
the old `arm` checks; a GRUB trial armed by the old binary (variables and block)
read, not duplicated and cleared; the systemd-boot trial record; rejected digests as
a union with write-through; old `/etc/X` configuration and scripts with the
priority above; both tool names, and neither name present, in a staged image; and
the `custom.cfg` block byte for byte against a frozen copy of the old one.

## Testing

`make check` runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`
and `cargo test --locked`. The tests cover the `grubenv` codec, preflight, the trial
state machine, script discovery, config parsing and the former-name hand-offs (see
[Upgrading from the former name](#upgrading-from-the-former-name)). They run on
scratch directories: unit tests redirect every absolute path into one, so they need
no root and touch nothing on the machine.

The scripts in `ci/` are what continuous integration runs:

| Script | What it does |
|---|---|
| `ci/adopt.sh BASE` | Builds `examples/Dockerfile` on `BASE`, which runs `cargo test --locked` and `bootc container lint`, then checks the binary and that the three units are enabled. Passed on `quay.io/fedora/fedora-bootc:45` and `quay.io/centos-bootc/centos-bootc:stream10`. |
| `ci/check-install.sh` | Runs `make install` into a scratch `DESTDIR`, compares the file list and modes with `ci/installed-files.txt`, then runs `make uninstall` and checks nothing is left. |
| `ci/distro-test.sh IMAGE` | In docker, installs the distribution's own Rust, then `cargo test --locked` and `make build`. Passed with Fedora 45 and CentOS Stream 10; a distribution whose Rust is older than 1.85 is reported as skipped. |
| `ci/licenses.sh` | `cargo deny check licenses` against `deny.toml`. |

Recovery was verified under qemu on aarch64 with HVF (no emulation), on a Fedora
bootc image (the `base` variant of AgenticLinux) with an XFS root and GRUB, and
again on a composefs root with systemd-boot (below). These runs predate the rename to
`bootguard` and ran the binary under its former name.
Each failing image is a small layer on the good image, applied with `bootc upgrade
--apply` from a fresh disk; the results are the bootguard column above. A rollback
counted as permanent only if a plain reboot stayed on the previous deployment.
Cases that preflight rejects were also run with `PREFLIGHT=false` to exercise the
runtime path: 1a falls back in GRUB, 2 and 3 roll back after three failed boots,
4c is recovered by the watchdog, and 1b hangs the qemu firmware. A healthy upgrade
is confirmed, a re-staged rejected image is discarded, and a later good update
still applies. An image with `bootc` removed (so its trial cannot be assessed) falls
back after three counted attempts on both stacks.

| Configuration | Cases run | Result |
|---|---|---|
| ext4 root | Control, 1a, 2, 3, 4a, 4b, 4c, 4d, preflight rejections | Same as XFS |
| Secure Boot | Control, 1a, 2, 3, 4a, 4b, 4c, a kernel with a bad signature | Same as without it |
| composefs + systemd-boot (ext4 root) | Control, 1a, 1b, 2, 3, 4a, 4b, 4c, 4d; 1a, 2, 3, 4c again with `PREFLIGHT=false` | Same results; preflight rejects 1a, 1b, 2, 3 and 4c before any reboot; the rest roll back on systemd-boot's own counter |

Secure Boot used edk2 stable202408 built with `SECURE_BOOT_ENABLE` and the Red Hat
and Microsoft keys enrolled (guest: `SecureBoot=1`, `SetupMode=0`, lockdown
`integrity`). A tampered kernel that is structurally valid passes preflight, but
shim refuses it (`bad shim signature`) and the armed GRUB fallback rolls back.

On systemd-boot a healthy upgrade is also confirmed (the counter is stripped), a
re-staged rejected image is discarded at shutdown, and a later good update applies.

## Limitations

- Only ostree + GRUB and composefs + systemd-boot. The recovery runs above were on
  aarch64 and one Fedora-based image; recovery on x86_64 and with BIOS is untested.
- bootc's composefs backend is experimental, and moving to it needs image changes
  (see [Boot stacks](#boot-stacks)). On systemd-boot, 1b (truncated kernel) was only
  run with preflight on, and Secure Boot is unsupported: Fedora ships only an
  unsigned systemd-boot.
- Preflight does not verify kernel signatures. Under Secure Boot a kernel that fails
  verification is caught at its first boot by the bootloader fallback instead.
- When a failed health check rolls a trial back, the notice is written to the failed
  deployment's `/etc`, so it is not shown after the reboot; it is still recorded in
  `/var/lib/bootguard/last-event.txt`.
- A malformed kernel that passes preflight can hang the firmware, and a kernel that
  hangs without panicking is never caught; both need a hardware watchdog.
- Preflight tests that a compressed initramfs is intact, not what is inside it.
- A passing check proves only what it checks; add checks for your services under
  `check/required.d/`.
