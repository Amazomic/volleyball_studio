#!/bin/bash
set -euo pipefail
repo="$1"
s="$repo/scripts/linux-installer/start-studio.sh"
grep -q '/usr/bin/zenity' "$s"
grep -q 'start_progress' "$s"
grep -q 'download_progress' "$s"
grep -q 'Checking NVIDIA CUDA' "$s"
grep -q 'zenity' "$repo/scripts/linux-installer/build-packages.sh"
! grep -q 'APPIMAGE_EXTRACT_AND_RUN' "$repo/scripts/linux-installer/build-packages.sh"
echo "PASS native progress and mount-free packaging contract"

work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
export HOME="$work/home" XDG_DATA_HOME="$work/data" XDG_CACHE_HOME="$work/cache"
export SNAP="$work/snap" VOLLEY_ZENITY="$work/snap/studio/tools/bin/zenity"
export DISPLAY=:99 WAYLAND_DISPLAY='' ZENITY_CALLS="$work/zenity-calls"
mkdir -p "$HOME" "$XDG_DATA_HOME/volleyball-studio" "$(dirname "$VOLLEY_ZENITY")"
cp "$s" "$SNAP/studio/start-studio"
printf 'v1.01\n' >"$SNAP/studio/version.txt"
printf '%040d\n' 0 >"$SNAP/studio/source-sha.txt"
printf '#!/bin/bash\nprintf "%%s\\n" "$*" >>"$ZENITY_CALLS"\n' >"$VOLLEY_ZENITY"
chmod +x "$VOLLEY_ZENITY"
data_root="$XDG_DATA_HOME/volleyball-studio"
(
  exec 9>"$data_root/launcher.lock"
  flock -n 9
  for _ in 1 2;do
    timeout 3 bash "$SNAP/studio/start-studio" 9>&- >"$work/launch-output" 2>&1
    [[ ! -e "$ZENITY_CALLS" && ! -e "$data_root/releases" ]]
    [[ -z "$(find "$data_root" -maxdepth 1 -name '.progress.*' -print -quit)" ]]
    ! grep -q 'Try again' "$work/launch-output"
  done
  rc=0
  timeout 3 bash "$SNAP/studio/start-studio" --no-browser 9>&- >"$work/cli-output" 2>&1 || rc=$?
  [[ "$rc" == 75 ]]
)
flock -n "$data_root/launcher.lock" true
echo "PASS duplicate desktop launch exits quietly; CLI reports lock contention; lock released"
