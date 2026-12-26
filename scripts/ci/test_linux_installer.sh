#!/usr/bin/env bash
set -euo pipefail
out="$1"
cache_source="$2"
version="$3"
previous_deb="${4:-}"
device="${VOLLEY_INSTALLER_PROBE:-cuda}"
deb="$out/volleyboll_studio_${version}_online_installer.deb"
[[ -s "$deb" ]]
[[ "$(id -u)" == 0 ]] || { echo "Run inside a disposable Linux test container" >&2;exit 1; }
useradd -m -s /bin/bash volley-smoke
home=/home/volley-smoke
cache="$home/.cache/volleyball-studio/$version"
mkdir -p "$cache"
for file in "$cache_source"/wheels/*.whl "$cache_source/Volleyball-Studio-$version-models.zip";do
  [[ -f "$file" ]]
  name="$(basename "$file")"
  case "$name" in
    Volleyball-Studio-*-models.zip) if [[ -n "$previous_deb" ]];then cp --reflink=auto "$file" "$cache/$name";fi;;
    nvidia_cuda_runtime_cu12-*) head -c 100000 "$file" >"$cache/$name.partial";;
    *) cp --reflink=auto "$file" "$cache/$name";;
  esac
done
chown -R volley-smoke:volley-smoke "$home"
as_user(){ runuser -u volley-smoke -- env VOLLEY_INSTALLER_PROBE="$device" HOME="$home" XDG_DATA_HOME="$home/.local/share" XDG_CACHE_HOME="$home/.cache" "$@"; }
http(){ curl --noproxy '*' -fsS --max-time 180 "$@"; }
json_post(){ local url="$1";shift;http -H 'Content-Type: application/json' --data "$1" "$url"; }
base_data="$home/.local/share/volleyball-studio"
dpkg -i "$deb"
dpkg-query -W -f='${Version}\n' volleyball-studio | grep -qx "${version#v}-2"
if [[ "${VOLLEY_TEST_GUI:-0}" == 1 ]];then
  Xvfb :99 -screen 0 1024x768x24 -ac >/tmp/volley-xvfb.log 2>&1 &
  xvfb_pid=$!
  trap 'kill "$xvfb_pid" 2>/dev/null || true' EXIT
  for _ in {1..50};do DISPLAY=:99 xwininfo -root >/dev/null 2>&1 && break;sleep .1;done
  mkdir -p "$home/test-bin"
  cat >"$home/test-bin/xdg-open" <<'EOF'
#!/bin/bash
printf '%s\n' "$1" >"$HOME/browser-url"
EOF
  chmod +x "$home/test-bin/xdg-open"
  chown -R volley-smoke:volley-smoke "$home/test-bin"
  as_user env DISPLAY=:99 PATH="$home/test-bin:/usr/bin:/bin" /usr/bin/volleyball-studio >/tmp/volley-first-url 2>/tmp/volley-first-progress &
  launch_pid=$!
  visible=false
  for _ in {1..100};do
    if DISPLAY=:99 xwininfo -root -tree 2>/dev/null | grep -q '"Volleyball Studio"';then visible=true;break;fi
    kill -0 "$launch_pid" 2>/dev/null || break
    sleep .1
  done
  $visible || { cat /tmp/volley-first-progress; cat "/launcher.log" || true; echo "No real progress window" >&2;exit 1; }
  [[ ! -s "$home/browser-url" ]]
  echo "PASS real Zenity progress window appears before browser"
  wait "$launch_pid"
  url="$(cat /tmp/volley-first-url)"
  for _ in {1..50};do [[ -s "$home/browser-url" ]] && break;sleep .1;done
  [[ "$(cat "$home/browser-url")" == "$url" ]]
  ! DISPLAY=:99 xwininfo -root -tree | grep -q '"Volleyball Studio"'
  if [[ "$device" == cpu ]];then grep -q 'Checking CPU' /tmp/volley-first-progress;else grep -q 'Checking NVIDIA CUDA' /tmp/volley-first-progress;fi
  grep -q 'Downloading:.*MiB' "$base_data/launcher.log"
  grep -q 'Extracting verified files:.*100% of required files' "$base_data/launcher.log"
  echo "PASS real progress closes, download MiB and percentages logged, $device stage shown, browser handoff occurs after preparation"
else
  url="$(as_user /usr/bin/volleyball-studio --no-browser)"
fi
base="${url%/studio}"
[[ "$url" =~ ^http://127\.0\.0\.1:[0-9]+/studio$ ]]
http "$url" > /tmp/volley-studio.html
grep -q '/studio/lifecycle.js' /tmp/volley-studio.html
http "$base/studio/selection.wasm" > /tmp/volley-studio.wasm
[[ "$(od -An -tx1 -N4 /tmp/volley-studio.wasm|tr -d ' \n')" == 0061736d ]]
release="$(find "$base_data/releases" -mindepth 1 -maxdepth 1 -type d | head -1)"
[[ -f "$release/app/.$device-verified" ]]
if [[ "$device" == cpu ]];then [[ ! -f "$release/app/.cuda-verified" ]];fi
pid="$(http "$base/internal/rewrite-status"|jq -er .pid)"
[[ "$(as_user readlink "/proc/$pid/exe")" == "$release/app/volley-app" ]]
[[ "$(as_user /usr/bin/volleyball-studio --no-browser)" == "$url" ]]
[[ "$(http "$base/internal/rewrite-status"|jq -er .pid)" == "$pid" ]]
[[ -s "$cache/Volleyball-Studio-$version-models.zip" ]]
[[ -z "$(find "$cache" -maxdepth 1 -name '*.partial' -print -quit)" ]]
if [[ -n "$previous_deb" ]];then echo "PASS DEB first launch, pinned local candidate model archive, resumed NVIDIA wheel, $device preflight, embedded WASM, single instance";else echo "PASS DEB first launch, actual GitHub model download, resumed NVIDIA wheel, $device preflight, embedded WASM, single instance";fi
source="$base_data/data/uploads/project_sources/fixture.mp4"
mkdir -p "$(dirname "$source")"
chown -R volley-smoke:volley-smoke "$base_data/data"
as_user "$release/tools/bin/ffmpeg" -hide_banner -loglevel error -nostdin -y -f lavfi -i testsrc2=size=1280x720:rate=30 -f lavfi -i sine=frequency=440:sample_rate=48000 -t 6 -c:v libx264 -pix_fmt yuv420p -c:a aac "$source"
hash="$(sha256sum "$source"|cut -d' ' -f1)"
project="$(json_post "$base/api/project-create" '{"name":"Linux installer inference smoke","videos":["fixture.mp4"]}'|jq -er .project.id)"
for model in ball players;do
  result="$(json_post "$base/api/inference/native/clip-preview" "$(jq -nc --arg project "$project" --arg model "$model" --arg device "$device" '{project_id:$project,video:"fixture.mp4",first_frame:0,model:$model,device:$device}')")"
  echo "$result" >"/tmp/linux-inference-$model.json"
  jq -e '.inferred_frames==9' <<<"$result" >/dev/null
  echo "PASS Linux $device $model, nine actual inferred frames"
done
job="$(json_post "$base/api/montage/native/start" "$(jq -nc --arg project "$project" '{project_id:$project,clips:[{video:"fixture.mp4",start_frame:0,end_frame:89,analysis_offset_sec:0}],encoder:"cpu",layout:"vertical"}')")"
job="$(jq -er .job_id <<<"$job")"
for i in $(seq 1 180);do
  status="$(http "$base/api/montage/native/status")"
  case "$(jq -r .state <<<"$status")" in complete) break;; failed|cancelled) echo "$status" >&2;exit 1;;esac
  sleep 1
done
jq -e --arg job "$job" '.state=="complete" and .id==$job' <<<"$status" >/dev/null
media="$(jq -er .media_url <<<"$status")"
http "$base$media" >/tmp/volley-montage.mp4
"$release/tools/bin/ffmpeg" -hide_banner -loglevel error -i /tmp/volley-montage.mp4 -f null -
[[ "$(sha256sum "$source"|cut -d' ' -f1)" == "$hash" ]]
echo "PASS Linux montage export and decode; source unchanged"
close_tab(){
  local id="$(cat /proc/sys/kernel/random/uuid)"
  json_post "$base/api/studio/browser-session" "$(jq -nc --arg id "$id" '{id:$id,event:"open"}')" >/dev/null
  json_post "$base/api/studio/browser-session" "$(jq -nc --arg id "$id" '{id:$id,event:"close"}')" >/dev/null
  for i in $(seq 1 100);do
    if ! curl --noproxy '*' -fsS --connect-timeout 1 --max-time 2 "$base/internal/rewrite-status" >/dev/null 2>&1;then return 0;fi
    sleep .25
  done
  echo "Process did not exit after last tab close" >&2;return 1
}
close_tab
echo "PASS Linux last-tab graceful shutdown"
dpkg -i "$deb"
dpkg-query -W -f='${Status}\n' volleyball-studio|grep -qx 'install ok installed'
url="$(as_user /usr/bin/volleyball-studio --no-browser)"
base="${url%/studio}"
http "$url" >/dev/null
[[ -f "$release/app/.$device-verified" ]]
[[ "$(sha256sum "$source"|cut -d' ' -f1)" == "$hash" ]]
close_tab
dpkg -r volleyball-studio
[[ -s "$source" && "$(sha256sum "$source"|cut -d' ' -f1)" == "$hash" ]]
if [[ -n "$previous_deb" ]];then
  old_version="$(dpkg-deb -f "$previous_deb" Version)"
  dpkg --compare-versions "$old_version" lt "${version#v}-2"
  dpkg -i "$previous_deb"
  [[ "$(dpkg-query -W -f='${Version}' volleyball-studio)" == "$old_version" ]]
  dpkg -i "$deb"
  [[ "$(dpkg-query -W -f='${Version}' volleyball-studio)" == "${version#v}-2" ]]
  [[ "$(sha256sum "$source"|cut -d' ' -f1)" == "$hash" ]]
  url="$(as_user /usr/bin/volleyball-studio --no-browser)"
  base="${url%/studio}"
  http "$url" >/dev/null
  close_tab
  dpkg -r volleyball-studio
  [[ "$(sha256sum "$source"|cut -d' ' -f1)" == "$hash" ]]
  echo "PASS previous DEB $old_version upgraded to ${version#v}-2 with launch and user data retained"
fi
echo "PASS DEB install, launch, shutdown, uninstall retains user data"
