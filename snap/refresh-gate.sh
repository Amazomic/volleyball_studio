#!/usr/bin/env bash
set -euo pipefail
: "${SNAP_COMMON:?}" "${SNAP_REVISION:?}"
gate="$SNAP_COMMON/refresh-gate"
umask 022
case "$1" in
  initialize)
    mkdir -p -- "$gate"
    [[ -d "$gate" && ! -L "$gate" && -O "$gate" ]]
    chmod 755 "$gate"
    [[ ! -L "$gate/lifetime.lock" ]]
    if [[ ! -e "$gate/lifetime.lock" ]];then
      : >"$gate/lifetime.lock"
    fi
    [[ -f "$gate/lifetime.lock" && -O "$gate/lifetime.lock" ]]
    chmod 644 "$gate/lifetime.lock"
    rm -f -- "$gate/request"
    ;;
  drain)
    [[ -d "$gate" && ! -L "$gate" && -O "$gate" ]]
    [[ -f "$gate/lifetime.lock" && ! -L "$gate/lifetime.lock" && -O "$gate/lifetime.lock" ]]
    exec 7<"$gate/lifetime.lock"
    stage="$(mktemp "$gate/.request.XXXXXXXX")"
    accepted=false
    cleanup(){
      rm -f -- "$stage"
      if ! $accepted;then rm -f -- "$gate/request";fi
    }
    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM
    printf '%s\n' "$SNAP_REVISION" >"$stage"
    chmod 644 "$stage"
    mv -T -- "$stage" "$gate/request"
    if ! flock -x -w 20 7;then
      echo 'Volleyball Studio is still working. Finish the active tasks and retry the update.' >&2
      exit 1
    fi
    accepted=true
    ;;
  *)
    exit 2
    ;;
esac
