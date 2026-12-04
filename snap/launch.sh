#!/usr/bin/env bash
set -euo pipefail
: "${SNAP:?}" "${SNAP_USER_COMMON:?}" "${SNAP_USER_DATA:?}" "${SNAP_REVISION:?}"
gate="${SNAP_COMMON:?}/refresh-gate"
if [[ ! -f "$gate/lifetime.lock" || -L "$gate/lifetime.lock" ]];then
  echo "Studio refresh coordination is not initialized." >&2
  exit 1
fi
exec 7<"$gate/lifetime.lock"
if ! flock -s -n 7 || [[ -e "$gate/request" || "$(readlink "$SNAP/../current")" != "$SNAP_REVISION" ]];then
  echo "Volleyball Studio is updating. Open it again after the update." >&2
  exit 75
fi
export XDG_DATA_HOME="$SNAP_USER_COMMON/share"
export XDG_CACHE_HOME="$SNAP_USER_COMMON/cache"
export XDG_CONFIG_HOME="$SNAP_USER_COMMON/config"
export VOLLEY_ZENITY="$SNAP/studio/tools/bin/zenity"
export LD_LIBRARY_PATH="${SNAP_LIBRARY_PATH:-/var/lib/snapd/lib/gl}${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
unset VOLLEY_LINUX_DEB
mkdir -p "$XDG_DATA_HOME" "$XDG_CACHE_HOME" "$XDG_CONFIG_HOME"
exec "$SNAP/studio/start-studio" "$@"
