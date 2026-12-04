#!/usr/bin/env bash
set -euo pipefail
repo="$1"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
export SNAP="$work/mount/5" SNAP_COMMON="$work/common" SNAP_REVISION=5
mkdir -p "$SNAP/bin" "$SNAP/meta/hooks" "$SNAP_COMMON"
ln -s 5 "$work/mount/current"
cp "$repo/snap/launch.sh" "$SNAP/bin/launch"
cp "$repo/snap/refresh-gate.sh" "$SNAP/bin/refresh-gate"
cp "$repo/snap/hooks/"* "$SNAP/meta/hooks/"
export SNAP_USER_COMMON="$work/user" SNAP_USER_DATA="$work/user/5"
mkdir -p "$SNAP/studio"
printf '#!/bin/bash\nprintf "launched\\n" >>"$SNAP_COMMON/launches"\n' >"$SNAP/studio/start-studio"
chmod +x "$SNAP/studio/start-studio"
"$SNAP/meta/hooks/install"
gate="$SNAP_COMMON/refresh-gate"
test -f "$gate/lifetime.lock"
"$SNAP/bin/launch" --no-browser
test "$(wc -l <"$SNAP_COMMON/launches")" = 1
(
  exec 7<"$gate/lifetime.lock"
  flock -s 7
  "$SNAP/meta/hooks/pre-refresh" 7>&- >"$work/busy.log" 2>&1 &
  hook=$!
  for _ in {1..100}; do test -f "$gate/request" && break; sleep .02; done
  test -f "$gate/request"
  rc=0
  "$SNAP/bin/launch" --no-browser 7>&- || rc=$?
  test "$rc" = 75
  test "$(wc -l <"$SNAP_COMMON/launches")" = 1
  rc=0
  wait "$hook" || rc=$?
  test "$rc" != 0
  test ! -e "$gate/request"
)
echo 'PASS busy holder refuses refresh; new launches blocked; failure clears request'
(
  exec 7<"$gate/lifetime.lock"
  flock -s 7
  "$SNAP/meta/hooks/pre-refresh" 7>&- >"$work/idle.log" 2>&1 &
  hook=$!
  for _ in {1..100};do test -f "$gate/request" && break;sleep .02;done
  test "$(cat "$gate/request")" = 5
  exec 7<&-
  wait "$hook"
)
test -f "$gate/request"
rc=0
"$SNAP/bin/launch" --no-browser || rc=$?
test "$rc" = 75
export SNAP_REVISION=6
cp -a "$SNAP" "$work/mount/6"
export SNAP="$work/mount/6"
ln -sfn 6 "$work/mount/current"
"$SNAP/meta/hooks/post-refresh"
test ! -e "$gate/request"
"$SNAP/bin/launch" --no-browser
test "$(wc -l <"$SNAP_COMMON/launches")" = 2
echo 'PASS idle holder drains; gate remains closed until post-refresh; new launch succeeds'

rc=0
SNAP="$work/mount/5" SNAP_REVISION=5 "$work/mount/5/bin/launch" --no-browser || rc=$?
test "$rc" = 75
test "$(wc -l <"$SNAP_COMMON/launches")" = 2
echo 'PASS delayed old-revision launch rejected after refresh'
printf '6\n' >"$gate/request"
mkdir -p "$work/mock-bin"
cat >"$work/mock-bin/snapctl" <<'SH'
#!/bin/bash
case "$*" in
  'get refresh-recover') echo true ;;
  'unset refresh-recover') : ;;
  *) exit 2 ;;
esac
SH
chmod +x "$work/mock-bin/snapctl"
inode="$(stat -c %i "$gate/lifetime.lock")"
PATH="$work/mock-bin:$PATH" "$SNAP/meta/hooks/configure"
test ! -e "$gate/request"
test "$(stat -c %i "$gate/lifetime.lock")" = "$inode"
echo 'PASS explicit recovery clears stale marker without replacing lifetime lock'
