# Contributing to AgenticLinux

Contributions of any size are welcome: code, docs, bug reports, and testing on
hardware we lack.

## Where to start

Look through the [issues](https://github.com/agenticlinux/agenticlinux/issues), or
open one to ask a question or suggest a change.

Test reports are a good first contribution, and need no code. Our CI cannot boot the
image on these, so tell us what works as well as what does not:

- **Apple Silicon Macs**, with the [`16k-` variants](README.md#16k-kernels). CI only
  smoke-tests them in a container.
- **NVIDIA DGX Spark and other Arm servers**, with the
  [`64k-` variants](README.md#64k-kernels). Also only tested in a container.
- **Any other aarch64 machine**, with the regular variants. CI boots only the
  x86_64 images.

## Build and test

Most changes are in one of these places:

| To change | Edit |
|---|---|
| A package | [packages.txt](packages.txt), if both Fedora and CentOS Stream (with EPEL and RPM Fusion) have it; otherwise `build.sh` |
| A config file | `usr/`, which is copied over the image's `/usr` |
| A build step | [build.sh](build.sh) |
| Update health checks and automatic rollback | [bootguard/](bootguard/README.md) |
| Undo for files in `/var` | [stateguard/](stateguard/README.md) |

**bootguard and stateguard** are Rust programs with their own tests, and you can work
on them without building an image. They build only on Linux, so you need Linux (a VM is
fine), `make`, a C compiler for linking, and Rust 1.85 or newer, with `rustfmt` and
`clippy`. In `bootguard/` or `stateguard/`, run:

```sh
make check
```

**The image** is large and slow to build. Our CI allows four hours to build and test
one variant, and the KDE build needs about 62 GB of disk space. First enable Docker's
containerd image store, as [Building](README.md#building) in the README shows. Then,
from the top of the repository, build the default variant, `base`, which has no
graphical interface:

```sh
docker build --target chunked -o type=tar,dest=image.tar .
docker load -i image.tar   # loads it as agenticlinux:base
```

Run the smoke test in a container of it. It downloads a small model and runs an
agent on it, so it takes a while too:

```sh
docker build -f test/Dockerfile --build-arg IMAGE=agenticlinux:base -t agenticlinux:smoke .
docker run --rm agenticlinux:smoke smoke-vm
```

[Building](README.md#building) also shows how to build a variant with a graphical
interface.

**What CI does:** a pull request that changes `bootguard/` or `stateguard/` runs that
tool's checks, from a fork too. Pull requests do not build the image: that happens
after a merge to `main` and on a schedule. So please build and smoke-test one variant
if you change the image. If you cannot, open the pull request anyway and say that it
is untested.

## Send a change

1. Fork the repository and create a branch.
2. Make your change, as one commit per pull request. Do not add binary files.
3. Open the pull request, ready for review rather than as a draft. In a few
   sentences, say what changed and how you tested it.
4. To address review feedback, amend the commit and force-push your branch.

## Report a bug

Open an [issue](https://github.com/agenticlinux/agenticlinux/issues) with what you
did, what you expected and what happened. Please include:

- the variant, for example `kde` or `16k-gnome`
- the output of `bootc status`
- your hardware: the machine or CPU, and the GPU if it matters
