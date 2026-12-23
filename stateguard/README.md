# stateguard

Undo for the files that processes change under `/var`. Home directories are not
covered unless you turn that on (see [Home directories](#home-directories)).

stateguard keeps a numbered, append-only history of revisions of the directory
trees it protects. Any revision can be compared with the live tree, read, restored,
or undone: `undo` puts back exactly what one revision changed and leaves everything
else alone. History only moves forward, so an undo is itself a revision and can be
undone.

It exists for machines where software you did not write, such as an AI coding
agent, runs with your permissions. An operating system rollback (`bootc rollback`,
snapshots of `/usr`) does not touch `/var`, which is where a deleted
database, an overwritten file or a wrecked volume lives. stateguard covers that
part, on any Linux filesystem, including xfs and ext4, which have no snapshots.

It is one Rust program plus a small socket-activated service, and it does not need a
particular distribution.

## One minute

An agent is about to work on `~/project` (in [user mode](#user-mode), or with
[home directories](#home-directories) turned on). Wrap it (see
[Automatic checkpoints](#automatic-checkpoints) for what happens without that):

```
$ stateguard run -m "agent session" -- my-agent --task "clean up the repo"
...
stateguard: revision 14 holds what `my-agent --task clean up the repo` changed; undo it with: stateguard undo 14
```

The agent deleted `src/`, rewrote `Cargo.toml` and left a `chmod 000` behind:

```
$ stateguard diff 13 14
D src/
D src/main.rs
M Cargo.toml  (content, mtime)
M build.sh  (mode)
$ stateguard undo 14
restore build.sh  (mode)
restore Cargo.toml  (content, mtime)
create src/
create src/main.rs
undo of revision 14 done; recorded as revision 15
```

Content, modes, owners, times, attributes and hard links are back. `stateguard undo 15`
would bring the agent's changes back again.

## Install

Build and install into a prefix (the same commands on any distribution that has a
Rust toolchain of at least the version in `Cargo.toml`):

```
make build
sudo make install            # PREFIX=/usr by default; honours DESTDIR
sudo systemctl enable --now stateguard.socket stateguard-checkpoint.timer   # or see "Automatic checkpoints"
```

`make install` puts these files in place and enables nothing:

| File | Purpose |
|---|---|
| `$PREFIX/bin/stateguard` | the program |
| `$PREFIX/lib/systemd/system/stateguard.socket`, `stateguard.service` | the service, started on the first connection |
| `$PREFIX/lib/systemd/system/stateguard-checkpoint.{service,timer}` | a checkpoint every 15 minutes, at idle I/O priority |
| `$PREFIX/lib/systemd/system/stateguard-deployment.service`, `stateguard-deployment-sync.service` | checkpoints and retention that follow bootc deployments |
| `/usr/lib/stateguard/config.toml` | vendor defaults |
| `/usr/lib/tmpfiles.d/stateguard.conf` | the state directory `/var/lib/stateguard` (mode 0700) |

For an image-based system, in a Dockerfile:

```dockerfile
COPY stateguard/ /src/stateguard
RUN cd /src/stateguard && make build && make install DESTDIR=/ \
 && systemctl enable stateguard.socket stateguard-checkpoint.timer
```

## Automatic checkpoints

Nothing is automatic until a unit is enabled. There are two choices.

**Periodic.** `stateguard-checkpoint.timer` takes a checkpoint every 15 minutes.
Revisions are kept by count and age.

**With bootc deployments.** Set `[deployments] enabled = true` and enable
`stateguard-deployment.service` and `stateguard-deployment-sync.service` instead of
the timer:

```toml
# /etc/stateguard/config.d/bootc.toml
[deployments]
enabled = true
```

- One revision per tree is taken when the machine moves to another deployment
  (`bootc upgrade`, `bootc switch`, `bootc rollback`), at shutdown, when the next
  boot starts something else: it holds the data as the outgoing deployment left it.
  Nothing is recorded in between unless you ask. The checkpoint is abandoned after
  `shutdown_timeout` seconds so that it cannot hold up the shutdown.
- After a boot, at idle priority and without delaying it, a tree that has no revision
  yet, or that changed deployment without that step (power loss, a boot loader's own
  fallback), gets one. It can include what the new deployment has already written.
- `log` shows each revision's deployment (image, version, digest). After
  `bootc rollback`, restore the revision that names the image you returned to.
  stateguard never restores by itself.
- A revision is kept while bootc still lists its deployment (booted, rollback,
  staged, pinned or other), including revisions you made yourself, and removed with
  its content once bootc no longer does: after the next boot, or at the next
  checkpoint or `prune`. `keep_count` and `keep_days` do not apply. The newest
  revision is always kept. If the status command fails or cannot be read, no
  deployment's revisions are dropped. The size limit and the free-space floor still
  apply, so history can be shorter than bootc's.

Without root or without systemd, use [user mode](#user-mode).

## Commands

Options before or after the command: `--json` (machine-readable output), `--root DIR`
(the protected tree to act on), `--user` and `--config FILE` (user mode). By default the
tree is the one that contains the current directory (or the first path argument), and
if you may use only one, that one (but see [Home directories](#home-directories)). `REV` is
a revision number, `head`, or `head~N`.
Relative paths are relative to the current directory.

| Command | What it does |
|---|---|
| `checkpoint [-m LABEL] [--empty] [--all]` | Records the current state as a new revision and prints its number. If nothing changed it says so and creates nothing; `--empty` forces a revision. `--all`: every tree you may use. |
| `run [-m LABEL] -- COMMAND [ARGS]` | Checkpoint, run COMMAND on your terminal, checkpoint again. The second revision is labelled with the command and its exit status; `undo` of it reverts exactly what the command did. The exit status is the command's. If another checkpoint (an automatic one, or another client) records a revision while COMMAND runs, `run` names the whole range of revisions and says that `restore` of the revision before them puts the tree back as it was before COMMAND. If retention has already removed the state before COMMAND, `run` says so instead. If the first checkpoint fails, COMMAND is not run unless you pass `--force`. |
| `log [-n N] [PATH...]` | Revisions, newest first: number, time (UTC), who asked, counts of added, modified and deleted entries, label. With paths, only revisions that touched them. |
| `diff [REV [REV2]] [PATH...]` | Paths that differ between two revisions; with no REV, between the newest revision and the live tree; with one, between it and the live tree. Directory modification times alone are not reported. |
| `cat REV PATH` | The content of a file at REV on standard output (a symlink prints its target). |
| `restore REV [PATH...] [--to DIR] [--dry-run]` | Makes the tree, or only the paths, equal to REV. The current state is checkpointed first, and the restore is recorded as a revision, so it can be undone. With `--to DIR` nothing live is touched: the state is extracted into DIR, which may not overlap the tree. |
| `undo [REV] [--dry-run] [--force]` | Reverts the change set of REV: every path that differs between REV and its parent goes back to the parent's state. With no REV, the newest change set: unrecorded live changes are checkpointed first and that revision is undone. A path whose live state no longer equals its state in REV was changed again later; it is left alone and reported as a conflict (exit status 3), unless `--force`. A directory is only removed if everything in it goes too. The oldest kept revision cannot be undone because its parent is gone. |
| `status` | For each tree: filesystem and capture method, newest revision, space used, free space and the floor, and what is **not** protected and why. |
| `prune` | Applies retention now. |
| `deployment sync\|shutdown` | What the two deployment units run (root only in system mode). |
| `verify` | Checks the store: every manifest checksum, every content file. Exit status 6 if damaged. |
| `serve` | Runs the service on its socket (what `stateguard.service` does). |

### Exit status

| Status | Meaning |
|---|---|
| 0 | done |
| 1 | other failure; for `restore` and `undo`, some paths could not be changed (listed) |
| 2 | bad command line |
| 3 | `undo` left conflicting paths alone |
| 4 | no space: free space is below the floor and nothing more can be pruned; nothing was recorded |
| 5 | not allowed (not your tree, or a file you could not have read) |
| 6 | the store is damaged or has a format this version does not read |
| 7 | no such revision, path or history |
| 8 | gave up waiting for another stateguard command that was changing the store; only when `STATEGUARD_LOCK_TIMEOUT` is set (see "Waiting for another command") |
| 141 | standard output was closed before the command finished writing (`stateguard log \| head -n 2`); the command stops without a message, as a tool killed by SIGPIPE does |

### JSON output

Every command that prints data takes `--json`. Paths are strings; a path that is
not valid UTF-8 is shown with `\xNN` escapes and carries `path_hex` with its bytes.
New fields can appear; existing ones keep their name and meaning.

`checkpoint`: `{"root", "revision" (number or null), "head", "oldest", "changes": {"added", "modified", "deleted"}, "unprotected", "unstable": [paths], "cloned_files", "copied_files", "copied_bytes", "files", "notes": [text], "seconds"}`. With `--all`, an array of these.

`log`: `[{"revision", "time", "time_unix", "label", "who", "added", "modified", "deleted", "deployment" (null or {"digest","image","version"})}]`.

`diff`: `{"root", "from": rev, "to": rev or "live", "changes": [{"path", "status": "added"|"modified"|"deleted", "type": "file"|"dir"|"symlink", "details": ["content","mode","owner","mtime","xattr","type","target","link"]}]}`.

`restore`, `undo`: `{"root", "dry_run", "operation", "revision", "checkpoint_before" (number or null), "recorded" (number or null), "removed": [change], "written": [change], "conflicts": [{"path","reason"}], "errors": [{"path","reason"}], "extracted_to"}`, where `change` has the shape of a `diff` entry.

`status`: `[{"protected" (false for a home left out, see "Homes on shared or network filesystems"), "not_protected_reason" (text or null), "path", "owner", "store", "filesystem", "capture_method": "reflink"|"copy"|..., "revisions", "newest", "newest_time", "oldest", "content_bytes", "content_allocated_bytes", "manifest_bytes", "free_bytes", "free_floor_bytes", "not_protected": {reason: count}, "not_protected_examples": [{"path","reason"}], "protected_by_other_roots": [paths], "last_scan", "interrupted", "automatic_skip" (text or null)}]`.

`prune`: `[{"root", "revisions_removed", "files_removed", "bytes_freed", "oldest", "newest", "reason"}]`. `verify`: `[{"root", "ok", "revisions", "contents", "problems": [text]}]`.

## How it works

**What a revision records.** For every entry under the tree: path, type (file,
directory, symlink), mode including setuid, setgid and sticky bits, owner and group,
modification time to the nanosecond, size, symlink target, all extended attributes the
caller may read (`security.selinux` and POSIX ACLs are extended attributes and so are
included), the hard link group, and file content. Sockets, FIFOs and device nodes are
not captured; `status` lists them as not protected.

**On-disk format.** One store per protected tree:

```
VERSION                "stateguard-store 1"
revs/N.rev             the entries added, changed or removed by revision N, and its label, time, requester
snaps/N.snap           the complete state after revision N, written every 50 revisions
objects/R/S            file content captured by revision R
first, lock, gc.lock, tmp/, last-scan.json, pending
dropped                revisions removed from between kept ones (their content is gone)
deployments.json       the deployment each revision belongs to
boot.json              the deployment last seen booted
```

A manifest per revision holding only the changes keeps a checkpoint of a large tree
with a few changes small, in space and time. A complete state is a snapshot plus the
changes after it. Manifests are binary, checksummed (CRC-32), written to a temporary
name, synced, renamed, with the directory synced. Content files are never modified
after they are stored. This was chosen over an embedded database to avoid a dependency
that has to be built on every distribution, and over content-addressed storage because
hashing every file is what a checkpoint of a large tree must not do: content is stored
under the number of the revision that captured it and is found through the manifests.
The `VERSION` marker lets a change of format be detected; a store whose marker is
not recognised is refused (exit status 6), not misread.

**Capturing content.** The content of a file is cloned with `ioctl(FICLONE)`
(reflink) when the filesystem can do it between the tree and the store. This is found
by trying, not by filesystem name, and remembered per source device. On xfs with
reflink (the default of current mkfs.xfs), btrfs and bcachefs a checkpoint copies no
file data. Otherwise the file is copied with `copy_file_range`, keeping holes, but not
by an automatic checkpoint: a tree where files cannot be cloned is left out of those,
and `status` says so, unless `capture.automatic_copy` is true. A file
that has not changed costs nothing: change detection uses size, modification time,
change time, inode, mode and owner, as git does. A file modified within two seconds
before a scan began is "racy": its timestamps cannot be trusted, so the next scan
compares its content with what was stored. A file that changes while it is being read
is detected (stat before and after) and read again; if it never settles it is recorded
as found, marked racy, and named in the checkpoint's `unstable` list. A file that is
caught between two writes of a program is recorded as it was at that instant; it did not
change while being read, so nothing is reported. A clone is always a state the file
really had. A copy can be torn without being listed if a write is still going on within one
timestamp tick; the next checkpoint records how the file ends up.

**Restoring.** Every step works relative to directory file descriptors and never
follows a symlink: a symlink where a directory belongs is replaced, and a link swapped
in while a restore runs makes the operation fail instead of leaving the tree. File
content is written beside its destination (as a reflink when possible), given its
owner, attributes, mode and times, synced, and renamed over the old file: a live file
is always entirely old or entirely new. Directories are created complete before they
are used; their times are set last. Before any restore or undo the current state is
recorded, and a marker file says an operation is in progress. If the process is killed,
the store is intact (it is only ever changed by an atomic rename), the next command
records the tree as found, and re-running the restore or undo completes it. This is
tested by killing the process at every failpoint of checkpoint, restore, undo and
prune (`STATEGUARD_FAILPOINT`, used only by the tests) and checking the invariants.

**Retention and space.** History keeps the space of deleted and overwritten data, so
it is bounded, after every checkpoint: by deployment (see
[Automatic checkpoints](#automatic-checkpoints)) or else by `keep_count` and
`keep_days`; by `max_history_percent`, a limit on the content that only history keeps
alive (what deleting it would free), 10% of the filesystem by default so that history
stays a small part of the disk while still holding a few updates' worth of changes
(the trees that have a history share the limit equally);
and by a floor of free space on the store's filesystem. Over the limit or below the
floor, the oldest revisions are dropped until enough content would be freed, never the
newest, and the fact is reported in the checkpoint's output (and so in the journal).
If that cannot reach the floor, the history is already only the newest revision:
checkpoints are then **refused** (exit status 4) until space is freed, and the existing
history stays readable. In copy mode a file that would take free space below the floor
is not captured and is reported as not protected, and every copy counts toward the
limit. Content no revision refers to is removed whenever revisions are dropped.

**One writer at a time.** A lock file serialises everything that changes a store;
readers never see a half-written revision because a revision appears by one rename.
Dropping old revisions waits for running readers.

**Waiting for another command.** A command that needs the store while another one is
changing it waits for as long as that command takes: an automatic checkpoint of a large
tree can hold the store for minutes. After 5 seconds it prints one line on standard error
saying so (standard output, and so `--json`, is not touched), and carries on when the
other command is done. `STATEGUARD_LOCK_TIMEOUT=SECONDS` in a command's environment (in
the service's, for system mode) makes it give up after that many seconds instead, with
exit status 8; `0` or unset means no limit.

**Who may do what (system mode).** The service runs as root and listens on a socket
that anyone may connect to. It learns who is asking from the credentials of the
connection (`SO_PEERCRED`), never from the request. Each protected tree has an owner
and its own store. A caller sees and uses only trees whose owner they are; root uses
all. The store directories are root-only, so a process running as the user cannot
read or delete the history that would undo its damage. All access to the user's tree
on their behalf happens in a worker process (one per connection) that makes its file
system access checks as the user's uid and gid (`setfsuid`, with the user's groups),
so the kernel refuses what the user could not do: a restore cannot write where the
user cannot, and cannot create a file owned by another user. Reading a file from
history requires that the recorded owner, group and mode would have allowed the user
to read it. An ACL can also deny, so a file or directory of another owner that has one is
refused.

## User mode

`stateguard --user --root DIR checkpoint` (or a configuration file, below) protects
directories you choose with a store you own, under `$XDG_STATE_HOME/stateguard`
(`~/.local/state/stateguard`). It needs no privileges and no service. Its limit: whoever
can write the store can delete it, so a process running as you can destroy the history.
Use it for your own protection against mistakes; use system mode against software you
do not trust with your files.

## Configuration

TOML. System mode reads `/usr/lib/stateguard/config.toml`, then
`/usr/lib/stateguard/config.d/*.toml`, then `/etc/stateguard/config.toml`, then `/etc/stateguard/config.d/*.toml` in name order. A
later file overrides earlier keys; arrays (`exclude`, `[[root]]`) are replaced as a
whole. User mode reads `$XDG_CONFIG_HOME/stateguard/config.toml` only. Unknown keys are
errors.

| Key | Default | Meaning |
|---|---|---|
| `[retention] keep_count` | 500 | Newest revisions kept per tree (not with `deployments`). |
| `[retention] keep_days` | 30 | Older revisions are dropped (the newest is kept regardless). 0: no age limit. Not with `deployments`. |
| `[retention] max_history_percent` | 10 | Share of the store's filesystem that content only history keeps may take, split equally between the trees. 0: no limit. |
| `[retention] min_free_percent` | 5 | Free-space floor as a percentage of the store's filesystem. |
| `[retention] min_free_bytes` | `"1G"` | Floor in bytes (`K`, `M`, `G`, `T`). The floor is the larger of the two. |
| `[capture] max_file_size` | `"0"` | Largest file captured by copying, 0 for none. Cloned files are never limited. |
| `[capture] automatic_copy` | `false` | Let automatic checkpoints copy files that cannot be cloned. |
| `[capture] snapshot_every` | 50 | Revisions between complete snapshots. |
| `[deployments] enabled` | `false` | Revisions follow bootc deployments. |
| `[deployments] command` | `["bootc", "status", "--format=json"]` | What reports the deployments. |
| `[deployments] shutdown_timeout` | 120 | Seconds the checkpoint at shutdown may take (the unit stops it at 150). |
| `[homes] enabled` | `false` | Also protect every human user's home directory, each as its owner's tree, except one on a shared or network filesystem. See [Home directories](#home-directories). |
| `[homes] min_uid`, `max_uid` | 1000, 59999 | Users are taken from `/etc/passwd` with a uid in this range, a login shell and an existing home directory. Symlinks in the home path are resolved (`/home` is `/var/home` on bootc systems). They also say whose homes other trees leave out. |
| `[[root]] path, owner, exclude, store` | `/var`, owner 0 (vendor file) | A protected tree, its owner's uid, extra exclusion patterns, and optionally a store directory (to put the store on the same filesystem as the tree). A tree nested inside another has its own store and is left out of the outer one. |
| `exclude` | built in, see below | Exclusion patterns; replaces the built-in list. |
| `exclude_extra` | none | Patterns added to the list. |
| `state_dir` | `/var/lib/stateguard` | Where stores live. |

**Patterns.** `*` matches within one path component, `**` across components, `?` one
character, `[a-z]` a class. A pattern starting with `/` is matched against the absolute
path; one without a `/` against the entry's name at any depth; any other against the
path relative to the tree.

**Built-in exclusions.** Volatile and regenerable places: `/tmp`, `/var/tmp`, `/run`,
`/var/run`, `/var/lock`, `/var/cache`, `.cache`, and trash (`~/.local/share/Trash`,
`.Trash`, `.Trash-*`). Logs are excluded too (all of `/var/log`), as are core and crash
dumps (`/var/lib/systemd/coredump`, `/var/lib/systemd/pstore`, `/var/crash`,
`/var/spool/abrt`) and systemd state that putting back would only confuse
(`/var/lib/systemd/catalog`, `random-seed`, `timers`, `timesync`). Also the store
(`/var/lib/stateguard`); container image and layer storage (`/var/lib/containers`,
Docker's `overlay2`, `image`, `buildkit`, `containerd`, `tmp`, `rootfs`, `network`,
`/var/lib/flatpak`, `~/.local/share/containers/storage`, `~/.local/share/docker`);
virtual machine disk images (`/var/lib/libvirt/images`, `*.qcow2`, `*.vmdk`, `*.vdi`,
`*.vhdx`); and any directory containing a valid `CACHEDIR.TAG`. Docker named volumes
(`/var/lib/docker/volumes`) hold user data and are protected. Excluded paths are not
protected. `status` counts everything that is not protected, by reason: excluded (with
the pattern), special file, over the size limit, cannot be cloned, on another
filesystem, protected by its own tree, home directory, unreadable, below the floor.

### Home directories

Home directories are **not covered** by default: `/home`, `/var/home`, `/root`,
`/var/roothome`, and the home of root and of every human user in `/etc/passwd` (see
`[homes] min_uid`) wherever it is. A tree that contains one, as `/var` does, records and
changes nothing in it, whatever `[homes] enabled` says, also when reached through a
symlink (`/home` on bootc systems) or when an older revision holds files there (`cat` and
`restore --to DIR` still read those). The homes of system accounts, such as
`/var/lib/postgresql`, stay covered. A command run from a home left out this way does not
pick a tree by itself: give it `--root /var` or a path outside homes.

To cover every human user's home, each as its owner's tree (root's stays uncovered):

```toml
# /etc/stateguard/config.d/homes.toml
[homes]
enabled = true
```

To cover one directory only, root's home included, name it as a `[[root]]` with its
`owner`; it is covered whole. `[[root]]` entries replace the vendor file's, so repeat
`/var` beside it.

Earlier versions covered homes; their old histories stay under `/var/lib/stateguard`
until root removes them, and meanwhile still take a share of `max_history_percent`. A
bind mount of a home elsewhere under `/var` is still covered, and a restore or undo can
change the metadata (not the content) of a file in a home that is hard-linked into `/var`.

**Homes on shared or network filesystems.** With `[homes]` on, a home directory it finds
is not protected when the home directory itself is on FUSE (this includes virtiofs and sshfs),
9p, NFS, SMB, CIFS, Ceph or AFS, as statfs reports it. Such a filesystem is another
machine's, usually cannot clone, and a checkpoint would copy all of it into the local
store; a virtual machine whose home is its host's home is the usual case. Automatic
checkpoints and `checkpoint --all` skip it without an error. `status` lists it as not protected with
the filesystem and the reason, and a command run inside it by its user fails with that
reason. To protect such a home anyway, name it in `/etc/stateguard/config.toml`; an
explicit `[[root]]` is protected whatever the filesystem:

```toml
[[root]]
path = "/home/alice"
owner = 1000
```

A mount point inside a tree is not entered: the filesystem under it has its own owner
and capture method, so it is reported as not protected unless it is given its own
`[[root]]`.

## Limits

- **Not a backup.** The history is on the same disk as the data. It protects against
  mistakes, not against the loss of the disk.
- **Not a sandbox or a security boundary against a malicious process running as root.**
  Root can delete the store. It protects against processes running as ordinary users.
- **Changes made and reverted between two checkpoints are not captured.** A file created
  and deleted between two scans never existed as far as the history is concerned. Take
  checkpoints around the work (`run`) as well as the automatic ones.
- **Open databases are captured file by file**, so at best crash-consistent, as if the
  machine had lost power at that moment.
- **Effects outside the filesystem cannot be undone**: network requests, sent mail,
  processes started, changes to other machines, data in a database server.
- **Excluded paths are not protected**, and neither are sockets, FIFOs and device nodes.
- **Home directories are not protected by default** (see [Home directories](#home-directories));
  with `[homes]` on, one on a shared or network filesystem (FUSE, 9p, NFS, SMB, CIFS, Ceph,
  AFS) still needs an explicit `[[root]]`.
- **A path is looked at when it is scanned.** If a restore or undo finds that a path it is
  about to overwrite or remove changed since the state it started from, or was never
  recorded, it leaves that path and reports it. After an interrupted one, files named
  `.stateguard-tmp-N-N` are removed as its leftovers.
- **A process running as you can push old revisions out**, though it cannot reach the store:
  by filling the size limit or, with retention by count, by recording many revisions.
- **The oldest revision kept cannot be undone**, only restored.
- Changing the exclusion patterns makes newly excluded paths look deleted in the next
  revision.

## Existing tools

This is what the documentation of each says; none of them is bad at its own job.

- **snapper, Timeshift and filesystem snapshots (btrfs, ZFS, LVM thin)** capture a
  whole subvolume or dataset at a moment. They need a filesystem or volume layout that
  supports snapshots, which xfs and ext4 on plain partitions do not, and they restore a
  whole snapshot rather than the changes of one process.
- **Overlay-based "try a command" tools** run a command against a copy-on-write layer
  that can be discarded or committed. The command must be started under them, and they
  do not record changes made by anything already running or started by something else.
- **Backup programs (restic, borg)** store deduplicated copies, usually on another
  machine or disk, on a schedule; they are the right answer to losing the machine and
  are not meant to revert the last command's changes in seconds.

stateguard is the combination none of those is: per-change history of arbitrary
processes' changes, on any filesystem, with an undo that reverts one change set.

## Development

`make check` runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and
`cargo test --locked`. Some tests need root (two other users talk to the service) and
skip otherwise; `ci/test-filesystems.sh` (as root) runs the whole suite on loop-mounted
xfs, btrfs and ext4 and requires them. `STATEGUARD_TEST_DIR` chooses the filesystem the
tests use. `cargo test --release --test bench -- --ignored --nocapture` measures scale.
