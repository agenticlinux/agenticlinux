# Adopting bootguard: from the bootguard directory, docker build -f examples/Dockerfile .
# BASE must be a bootc image with dnf and a Rust new enough for Cargo.toml.
ARG BASE=quay.io/fedora/fedora-bootc:45

# Build on the base itself so that the binary links against the libc it runs on.
FROM ${BASE} AS build
RUN dnf -y install cargo gcc lz4 make && dnf clean all
# /root is a dangling symlink in bootc images during a build, so cargo cannot
# keep its cache there.
ENV CARGO_HOME=/tmp/cargo
WORKDIR /src
COPY . .
RUN cargo test --locked && make build && make install DESTDIR=/out

FROM ${BASE}
COPY --from=build /out/ /
RUN systemctl enable bootguard-boot.service bootguard-check.service bootguard-arm.service
RUN bootc container lint
