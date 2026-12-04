#!/usr/bin/env bash
set -euo pipefail

src="$(cd "$(dirname "$0")" && pwd -P)"
version="$(<"$src/version.txt")"
build="$(<"$src/source-sha.txt")"
[[ "$version" =~ ^v[0-9]+\.[0-9]+$ && "$build" =~ ^[a-f0-9]{40}$ ]]
if [[ "$(uname -m)" != x86_64 ]];then echo "Volleyball Studio requires x86_64 Linux" >&2;exit 1;fi
if [[ "$(id -u)" == 0 ]];then echo "Run Volleyball Studio as a normal desktop user, not root." >&2;exit 1;fi
data_root="${XDG_DATA_HOME:-$HOME/.local/share}/volleyball-studio"
cache="${XDG_CACHE_HOME:-$HOME/.cache}/volleyball-studio/$version"
mkdir -p "$data_root/releases" "$cache" "$data_root/data"
release="$data_root/releases/$version-$build"
log="$data_root/launcher.log"
no_browser=false
if [[ "${1:-}" == --no-browser ]];then no_browser=true;shift;fi
[[ "$#" == 0 ]] || { echo "Unknown installer argument" >&2;exit 2; }
exec 9>"$data_root/launcher.lock"
flock -w 120 9 || { echo "Another Studio launch is in progress" >&2;exit 1; }
notify(){
  printf '%s\n' "$*" >&2
  printf '%s\n' "$*" >>"$log"
  if [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]];then
    if command -v zenity >/dev/null 2>&1;then zenity --warning --title="Volleyball Studio" --text="$*" 9>&- || true
    elif command -v kdialog >/dev/null 2>&1;then kdialog --sorry "$*" 9>&- || true
    elif [[ -x "$src/tools/bin/zenity" ]];then "$src/tools/bin/zenity" --warning --title="Volleyball Studio" --text="$*" 9>&- || true
    fi
  fi
}
trap 'notify "Installation or startup failed. See $log. Run the installer again to resume verified downloads."' ERR
if [[ ! -f "$release/.base-ready" ]];then
  temp="$(mktemp -d "$data_root/releases/.stage.XXXXXXXX")"
  cp -a "$src/." "$temp/"
  touch "$temp/.base-ready"
  if [[ -e "$release" ]];then echo "Incomplete release directory: $release" >&2;exit 1;fi
  mv "$temp" "$release"
fi
src="$release"
export PATH="$src/tools/bin:$PATH"
curl_cmd="$src/tools/bin/curl"
unzip_cmd="$src/tools/bin/unzip"
jq_cmd="$src/tools/bin/jq"
if [[ ! -x "$curl_cmd" ]];then curl_cmd="$(command -v curl)";fi
if [[ ! -x "$unzip_cmd" ]];then unzip_cmd="$(command -v unzip)";fi
if [[ ! -x "$jq_cmd" ]];then jq_cmd="$(command -v jq)";fi
if [[ -f "$src/tools/ca-certificates.crt" ]];then export CURL_CA_BUNDLE="$src/tools/ca-certificates.crt";fi
local_http(){ "$curl_cmd" --noproxy '*' -fsS --connect-timeout 1 --max-time 3 "$@"; }
open_browser(){ if ! $no_browser;then xdg-open "$1" </dev/null >/dev/null 2>&1 9>&- & fi; }
if [[ -f "$data_root/instance.json" ]];then
  pid="$("$jq_cmd" -er '.pid|numbers' "$data_root/instance.json" 2>/dev/null || true)"
  port="$("$jq_cmd" -er '.port|numbers' "$data_root/instance.json" 2>/dev/null || true)"
  owner="$("$jq_cmd" -er '.exe|strings' "$data_root/instance.json" 2>/dev/null || true)"
  if [[ "$pid" =~ ^[0-9]+$ && "$port" =~ ^[0-9]+$ && "$owner" == "$data_root/releases/"*/app/volley-app && "$(readlink "/proc/$pid/exe" 2>/dev/null || true)" == "$owner" ]];then
    status="$(local_http "http://127.0.0.1:$port/internal/rewrite-status" || true)"
    if [[ -n "$status" ]] && [[ "$("$jq_cmd" -r '.pid' <<<"$status")" == "$pid" ]];then
      open_browser "http://127.0.0.1:$port/studio"
      echo "http://127.0.0.1:$port/studio"
      exit 0
    fi
    notify "Studio is starting or shutting down. Start it again after it has closed."
    exit 1
  fi
fi
valid_file(){
  [[ -f "$1" && "$(stat -c %s "$1")" == "$2" ]] && [[ "$(sha256sum "$1" | cut -d' ' -f1)" == "$3" ]]
}
fetch(){
  local filename="$1" bytes="$2" sha="$3" url="$4" file="$cache/$1" part="$cache/$1.partial"
  [[ "$filename" =~ ^[A-Za-z0-9._-]+$ && "$bytes" =~ ^[0-9]+$ && "$sha" =~ ^[a-f0-9]{64}$ && "$url" == https://* ]]
  if valid_file "$file" "$bytes" "$sha";then return;fi
  if [[ -f "$file" ]];then rm -f -- "$file";fi
  if [[ -f "$part" ]] && (( $(stat -c %s "$part") >= bytes ));then
    if valid_file "$part" "$bytes" "$sha";then mv "$part" "$file";return;fi
    rm -f -- "$part"
  fi
  printf 'Downloading %s (%s bytes)\n' "$filename" "$bytes" >&2
  for attempt in 1 2 3 4 5;do
    if "$curl_cmd" --proto '=https' --proto-redir '=https' --fail --location --silent --show-error --connect-timeout 20 --max-time 1800 --retry 2 --retry-delay 2 --continue-at - --output "$part" "$url";then
      if valid_file "$part" "$bytes" "$sha";then mv "$part" "$file";return;fi
      rm -f -- "$part"
    else
      rc=$?
      if [[ "$rc" == 33 ]];then rm -f -- "$part";fi
    fi
    sleep "$attempt"
  done
  echo "Download failed: $filename" >&2
  return 1
}
install_runtime(){
  local lockhash file bytes sha url kind temp
  lockhash="$(sha256sum "$src/runtime.lock.tsv" | cut -d' ' -f1)"
  if [[ -f "$src/app/.runtime-ready" && "$(<"$src/app/.runtime-ready")" == "$lockhash" ]] &&
     [[ -s "$src/app/models/rf-detr-medium.onnx" ]] &&
     [[ -s "$src/app/runtime/ort/onnxruntime/capi/libonnxruntime.so.1.22.0" ]];then return;fi
  temp="$(mktemp -d "$src/.runtime-stage.XXXXXXXX")" || return 1
  mkdir -p "$temp/runtime" || return 1
  while IFS=$'\t' read -r kind file bytes sha url;do
    [[ -n "$kind" ]] || continue
    fetch "$file" "$bytes" "$sha" "$url" || { rm -rf -- "$temp";return 1; }
    case "$kind" in
      models) "$unzip_cmd" -q "$cache/$file" 'models/*' -d "$temp" || return 1;;
      ort) "$unzip_cmd" -q "$cache/$file" -d "$temp/runtime/ort" || return 1;;
      cuda-*) "$unzip_cmd" -q "$cache/$file" -d "$temp/runtime/$kind" || return 1;;
      openvino) "$unzip_cmd" -q "$cache/$file" -d "$temp/runtime/openvino" || return 1;;
      *) echo "Invalid runtime lock entry" >&2;return 1;;
    esac
  done <"$src/runtime.lock.tsv"
  [[ -s "$temp/models/rf-detr-medium.onnx" && -s "$temp/runtime/ort/onnxruntime/capi/libonnxruntime.so.1.22.0" ]] || return 1
  if [[ -e "$src/app/runtime" ]];then rm -rf -- "$src/app/runtime";fi
  if [[ -e "$src/app/models" ]];then rm -rf -- "$src/app/models";fi
  mv "$temp/runtime" "$src/app/runtime" || return 1
  mv "$temp/models" "$src/app/models" || return 1
  printf '%s\n' "$lockhash" >"$src/app/.runtime-ready.tmp"
  mv "$src/app/.runtime-ready.tmp" "$src/app/.runtime-ready"
  rmdir "$temp"
}
progress_pid=''
if [[ ! -f "$src/app/.runtime-ready" && -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]] && command -v zenity >/dev/null 2>&1;then
  (while :;do printf '# Downloading and verifying models and NVIDIA libraries. Progress is saved if the connection is interrupted.\n';sleep 2;done) 9>&- | zenity --progress --pulsate --no-cancel --title="Volleyball Studio — Online installation" --auto-close 9>&- &
  progress_pid=$!
fi
install_runtime >>"$log" 2>&1 || { [[ -z "$progress_pid" ]] || kill "$progress_pid" 2>/dev/null || true;notify "Download or installation failed. Retry to resume. See $log.";exit 1; }
[[ -z "$progress_pid" ]] || kill "$progress_pid" 2>/dev/null || true
if [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" && "${VOLLEY_LINUX_DEB:-}" != 1 ]] && ! $no_browser;then
  apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
  icons="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/256x256/apps"
  mkdir -p "$apps" "$icons"
  cp "$src/volleyball-studio.png" "$icons/volleyball-studio.png"
  escaped="$(printf '%s' "$src/start-studio" | sed 's/[\\\x22\x60$]/\\&/g')"
  printf '[Desktop Entry]\nType=Application\nName=Volleyball Studio\nExec="%s"\nIcon=volleyball-studio\nTerminal=false\nCategories=AudioVideo;Video;\n' "$escaped" >"$apps/volleyball-studio.desktop"
fi
app="$src/app"
ort="$app/runtime/ort/onnxruntime/capi/libonnxruntime.so.1.22.0"
ov="$(find "$app/runtime/openvino/openvino/libs" -maxdepth 1 -name 'libopenvino_c.so*' -type f | sort | head -1)"
[[ -f "$ort" && -f "$ov" ]]
libpaths="$(find "$app/runtime" -type f -name '*.so*' -printf '%h\n' | sort -u | paste -sd: -)"
port=''
for candidate in $(seq 8875 8895);do
  if ! (echo >/dev/tcp/127.0.0.1/"$candidate") 2>/dev/null;then port="$candidate";break;fi
done
[[ -n "$port" ]] || { notify "No free local port in 8875–8895";exit 1; }
(
  cd "$app"
  export VOLLEY_REPOSITORY_ROOT="$app" VOLLEY_RUST_DATA_ROOT="$data_root/data" VOLLEY_RUST_BIND="127.0.0.1:$port"
  unset VOLLEY_DEV_UI_ROOT VOLLEY_SHUTDOWN_TOKEN
  export ORT_DYLIB_PATH="$ort" VOLLEY_OPENVINO_C_LIB="$ov"
  export LD_LIBRARY_PATH="$libpaths${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
  exec nohup "$app/volley-app" </dev/null >>"$data_root/studio.log" 2>&1
) 9>&- &
pid=$!
url="http://127.0.0.1:$port"
ready=false
for _ in $(seq 1 100);do
  kill -0 "$pid" 2>/dev/null || break
  status="$(local_http "$url/internal/rewrite-status" || true)"
  if [[ -n "$status" && "$("$jq_cmd" -r '.pid' <<<"$status")" == "$pid" ]];then ready=true;break;fi
  sleep .2
done
$ready || { notify "Studio did not start. See $data_root/studio.log";exit 1; }
"$jq_cmd" -n --argjson pid "$pid" --argjson port "$port" --arg exe "$app/volley-app" '{pid:$pid,port:$port,exe:$exe}' >"$data_root/instance.json.tmp"
mv "$data_root/instance.json.tmp" "$data_root/instance.json"
if [[ ! -f "$src/app/.cuda-verified" ]];then
  preflight="$("$curl_cmd" --noproxy '*' -fsS --max-time 180 -H 'Content-Type: application/json' -d '{"probe_runtime":true,"device":"cuda"}' "$url/api/inference/native/preflight" || true)"
  printf '%s\n' "$preflight" >>"$log"
  if "$jq_cmd" -e '.model_checks_passed and (.runtime_sessions|length>=2) and all(.runtime_sessions[];.session_opened==true)' <<<"$preflight" >/dev/null 2>&1;then
    touch "$src/app/.cuda-verified"
  else
    notify "CUDA verification failed. Check your NVIDIA driver. Details: $log"
    if $no_browser;then exit 1;fi
  fi
fi
open_browser "$url/studio"
echo "$url/studio"
