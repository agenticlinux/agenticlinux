#!/bin/bash
# Check the licences of the dependencies against deny.toml.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo deny check licenses
