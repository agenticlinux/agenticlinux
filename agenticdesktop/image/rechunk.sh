#!/bin/bash
# Runs in the Dockerfile's rechunk stage with the finished image at /rootfs: writes it
# to /out as an OCI layout, repacked into layers of ostree objects, which bootc imports
# in about a minute, and without the files that earlier layers of the base image had.
set -euxo pipefail

mkdir -p /out/blobs/sha256
echo '{"imageLayoutVersion":"1.0.0"}' > /out/oci-layout
echo '{"schemaVersion":2,"manifests":[]}' > /out/index.json
rpm-ostree compose build-chunked-oci --bootc --format-version=2 \
  --max-layers=96 --rootfs=/rootfs \
  --label ostree.bootable=true --label "ostree.linux=$(ls /rootfs/usr/lib/modules)" \
  --output oci:/out:latest
