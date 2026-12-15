#!/usr/bin/env bash
set -euo pipefail
out="$(realpath -m "$1")"
[[ ! -e "$out" ]]
mkdir -p "$out"
repo="$(cd "$(dirname "$0")/.." && pwd -P)"
docker run --rm --mount "type=bind,source=$out,target=/out" --mount "type=bind,source=$repo/snap/stage-gui-files.sh,target=/stage-gui-files.sh,readonly" debian:12-slim bash -c '
set -euo pipefail
apt-get update -qq
DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends zenity adwaita-icon-theme libglib2.0-bin shared-mime-info >/tmp/apt.log 2>&1 || { tail -50 /tmp/apt.log; exit 1; }
bash /stage-gui-files.sh /out/staged
cp -a /out/staged/. /out/
rm -rf /out/staged
chown -R $(stat -c %u /out):$(stat -c %g /out) /out
'
