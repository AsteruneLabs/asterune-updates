#!/usr/bin/env bash
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
tag="${1:-asterune-updates:latest}"
engine="$(command -v docker || command -v podman)"
"$engine" build -f "$here/deploy/Dockerfile" -t "$tag" "$here"
echo "built $tag"
