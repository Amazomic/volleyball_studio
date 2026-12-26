#!/usr/bin/env bash
set -euo pipefail

src="$(cd "$(dirname "$0")" && pwd -P)"
version="$(<"$src/version.txt")"
build="$(<"$src/source-sha.txt")"
[[ "$version" =~ ^v[0-9]+\.[0-9]+$ && "$build" =~ ^[a-f0-9]{40}$ ]]
if [[ "$(uname -m)" != x86_64 ]];then echo "Volleyball Studio requires x86_64 Linux" >&2;exit 1;fi
if [[ "$(id -u)" == 0 ]];then echo "Run Volleyball Studio as a normal desktop user, not root." >&2;exit 1;fi
data_root="${XDG_DATA_HOME:-$HOME/.local/share}/volleyball-studio"
cache_root="${XDG_CACHE_HOME:-$HOME/.cache}/volleyball-studio"
cache="$cache_root/$version"
mkdir -p "$data_root"
release="$data_root/releases/$version-$build"
log="$data_root/launcher.log"
no_browser=false
if [[ "${1:-}" == --no-browser ]];then no_browser=true;shift;fi
[[ "$#" == 0 ]] || { echo "Unknown installer argument" >&2;exit 2; }
zenity_cmd=/usr/bin/zenity
if [[ -n "${SNAP:-}" && "${VOLLEY_ZENITY:-}" == "$SNAP/studio/tools/bin/zenity" ]];then zenity_cmd="$VOLLEY_ZENITY";fi
progress_pid=''
progress_dir=''
progress(){
  local pct="$1";shift
  if [[ -n "$progress_pid" ]] && kill -0 "$progress_pid" 2>/dev/null;then
    printf '%s\n# %s\n' "$pct" "$*" >&8 || true
  fi
  printf '%s\n' "$*" >&2
}
finish_progress(){
  if [[ -n "$progress_pid" ]];then
    if [[ "$1" == success ]];then progress 100 "Volleyball Studio is ready.";fi
    exec 8>&-
    if [[ "$1" != success ]];then kill "$progress_pid" 2>/dev/null || true;fi
    for _ in {1..20};do
      kill -0 "$progress_pid" 2>/dev/null || break
      sleep .05
    done
    kill "$progress_pid" 2>/dev/null || true
    wait "$progress_pid" 2>/dev/null || true
    progress_pid=''
  fi
  if [[ -n "$progress_dir" ]];then
    rm -f -- "$progress_dir/progress"
    rmdir "$progress_dir" || true
    progress_dir=''
  fi
}
start_progress(){
  if ! $no_browser && [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]];then
    [[ -x "$zenity_cmd" ]] || { echo "Zenity is unavailable." >&2;exit 1; }
    progress_dir="$(mktemp -d "$data_root/.progress.XXXXXXXX")"
    mkfifo "$progress_dir/progress"
    exec 8<>"$progress_dir/progress"
    "$zenity_cmd" --progress --no-cancel --auto-close --percentage=0 --width=480 \
      --title="Volleyball Studio" --text="Preparing Volleyball Studio..." <"$progress_dir/progress" 7>&- 8>&- 9>&- >/dev/null 2>>"$log" &
    progress_pid=$!
  fi
  progress 0 "Preparing Volleyball Studio..."
}
trap 'finish_progress failure' EXIT
notify(){
  finish_progress failure
  printf '%s\n' "$*" >&2
  printf '%s\n' "$*" >>"$log"
  if ! $no_browser && [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]];then
    if [[ -x "$zenity_cmd" ]];then "$zenity_cmd" --warning --title="Volleyball Studio" --text="$*" 7>&- 9>&- || true
    elif command -v kdialog >/dev/null 2>&1;then kdialog --sorry "$*" 7>&- 9>&- || true
    elif [[ -x "$src/tools/bin/zenity" ]];then "$src/tools/bin/zenity" --warning --title="Volleyball Studio" --text="$*" 7>&- 9>&- || true
    fi
  fi
}
exec 9>>"$data_root/launcher.lock"
lock_rc=0
flock -n -E 75 9 || lock_rc=$?
if [[ "$lock_rc" == 75 ]];then
  if $no_browser;then
    printf '%s\n' "Volleyball Studio startup is already in progress." >&2
    exit 75
  fi
  exit 0
fi
if [[ "$lock_rc" != 0 ]];then notify "Unable to acquire the Studio launcher lock. See $log.";exit "$lock_rc";fi
[[ "$data_root/launcher.lock" -ef /proc/$$/fd/9 ]] || exit 1
start_progress
if [[ "${VOLLEY_LINUX_DEB:-}" == 1 ]];then [[ -x /usr/bin/volleyball-studio && -x /usr/lib/volleyball-studio/start-studio ]] || exit 1;fi
mkdir -p "$data_root/releases" "$cache" "$data_root/data"
trap 'notify "Installation or startup failed. See $log. Run the installer again to resume verified downloads."' ERR
progress 0 "Preparing application files..."
if [[ ! -f "$release/.base-ready" ]];then
  temp="$(mktemp -d "$data_root/releases/.stage.XXXXXXXX")"
  cp -a "$src/." "$temp/"
  touch "$temp/.base-ready"
  if [[ -e "$release" ]];then echo "Incomplete release directory: $release" >&2;exit 1;fi
  mv "$temp" "$release"
fi
src="$release"
# Migrate the old bundled GTK wrapper to the distribution's native Zenity.
if [[ -n "${SNAP:-}" && "$zenity_cmd" == "$SNAP/studio/tools/bin/zenity" ]];then
  ln -sfn "$zenity_cmd" "$src/tools/bin/zenity"
elif [[ -x /usr/bin/zenity && -f "$src/tools/bin/zenity" && ! -L "$src/tools/bin/zenity" ]];then
  ln -sfn /usr/bin/zenity "$src/tools/bin/zenity"
fi
export PATH="$src/tools/bin:$PATH"
curl_cmd="$src/tools/bin/curl"
unzip_cmd="$src/tools/bin/unzip"
jq_cmd="$src/tools/bin/jq"
if [[ ! -x "$curl_cmd" ]];then curl_cmd="$(command -v curl)";fi
if [[ ! -x "$unzip_cmd" ]];then unzip_cmd="$(command -v unzip)";fi
if [[ ! -x "$jq_cmd" ]];then jq_cmd="$(command -v jq)";fi
if [[ -f "$src/tools/ca-certificates.crt" ]];then export CURL_CA_BUNDLE="$src/tools/ca-certificates.crt";fi
local_http(){ "$curl_cmd" --noproxy '*' -fsS --connect-timeout 1 --max-time 3 "$@"; }
open_browser(){ if ! $no_browser;then xdg-open "$1" </dev/null >/dev/null 2>&1 7>&- 8>&- 9>&- & fi; }
if [[ -f "$data_root/instance.json" ]];then
  pid="$("$jq_cmd" -er '.pid|numbers' "$data_root/instance.json" 2>/dev/null || true)"
  port="$("$jq_cmd" -er '.port|numbers' "$data_root/instance.json" 2>/dev/null || true)"
  owner="$("$jq_cmd" -er '.exe|strings' "$data_root/instance.json" 2>/dev/null || true)"
  if [[ "$pid" =~ ^[0-9]+$ && "$port" =~ ^[0-9]+$ && "$owner" == "$data_root/releases/"*/app/volley-app && "$(readlink "/proc/$pid/exe" 2>/dev/null || true)" == "$owner" ]];then
    status="$(local_http "http://127.0.0.1:$port/internal/rewrite-status" || true)"
    if [[ -n "$status" ]] && [[ "$("$jq_cmd" -r '.pid' <<<"$status")" == "$pid" ]];then
      if [[ -n "${SNAP:-}" && "$owner" != "$release/app/volley-app" ]];then
        notify "A previous Studio version is still running. Finish active tasks and close its browser tabs before opening the updated version."
        exit 1
      fi
      finish_progress success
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
total_bytes=0
done_bytes=0
download_progress(){
  local filename="$1" bytes="$2" partial="$3" phase="$4" current=0
  if [[ -f "$partial" ]];then current="$(stat -c %s "$partial" 2>/dev/null || echo 0)";fi
  (( current <= bytes )) || current="$bytes"
  local downloaded=$((done_bytes+current))
  local pct=$((downloaded*100/total_bytes))
  progress "$((pct*94/100))" "$phase: $filename - $((downloaded/1048576)) / $((total_bytes/1048576)) MiB ($pct% of required files)"
}
archive_path(){
  if [[ -n "${SNAP:-}" ]];then
    printf '%s\n' "$cache_root/downloads/$2/$1"
  else
    printf '%s\n' "$cache/$1"
  fi
}
fetch(){
  local filename="$1" bytes="$2" sha="$3" url="$4" file part legacy
  [[ "$filename" =~ ^[A-Za-z0-9._-]+$ && "$bytes" =~ ^[0-9]+$ && "$sha" =~ ^[a-f0-9]{64}$ && "$url" == https://* && "$filename" != . && "$filename" != .. ]] || return 1
  file="$(archive_path "$filename" "$sha")"
  part="$file.partial"
  mkdir -p "$(dirname "$file")" || return 1
  if [[ -n "${SNAP:-}" && ! -e "$file" ]];then
    for legacy in "$cache_root"/v[0-9]*;do
      if valid_file "$legacy/$filename" "$bytes" "$sha";then
        ln "$legacy/$filename" "$file" || return 1
        break
      fi
    done
    if [[ ! -e "$file" && ! -e "$part" && -f "$cache/$filename.partial" ]];then
      cp --reflink=auto "$cache/$filename.partial" "$part" || return 1
    fi
  fi
  download_progress "$filename" "$bytes" "$file" "Checking cached file"
  if valid_file "$file" "$bytes" "$sha";then return;fi
  if [[ -f "$file" ]];then rm -f -- "$file";fi
  if [[ -f "$part" ]] && (( $(stat -c %s "$part") >= bytes ));then
    if valid_file "$part" "$bytes" "$sha";then mv "$part" "$file";return;fi
    rm -f -- "$part"
  fi
  printf 'Downloading %s (%s bytes)\n' "$filename" "$bytes" >&2
  for attempt in 1 2 3 4 5;do
    "$curl_cmd" --proto '=https' --proto-redir '=https' --fail --location --silent --show-error --connect-timeout 20 --max-time 1800 --retry 2 --retry-delay 2 --continue-at - --output "$part" "$url" 8>&- &
    local transfer=$!
    while kill -0 "$transfer" 2>/dev/null;do
      download_progress "$filename" "$bytes" "$part" "Downloading"
      sleep 1
    done
    if wait "$transfer";then
      download_progress "$filename" "$bytes" "$part" "Verifying SHA-256"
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
runtime_ready(){
  local target="$1" lockhash="$2"
  [[ -f "$target/.runtime-ready" && "$(<"$target/.runtime-ready")" == "$lockhash" ]] &&
    [[ -s "$target/models/rf-detr-medium.onnx" ]] &&
    [[ -s "$target/runtime/ort/onnxruntime/capi/libonnxruntime.so.1.22.0" ]] &&
    [[ -n "$(find "$target/runtime/openvino/openvino/libs" -maxdepth 1 -name 'libopenvino_c.so*' -type f -print -quit 2>/dev/null)" ]]
}
publish_runtime(){
  local stage="$1" target="$2" broken
  if [[ -e "$target" || -L "$target" ]];then
    broken="$(mktemp -d "$data_root/dependencies/.invalid.XXXXXXXX")" || return 1
    mv -T "$target" "$broken/runtime" || return 1
  fi
  mv -T "$stage" "$target"
}
link_runtime(){
  local target="$1" lockhash="$2" name path
  if [[ ! -L "$src/app/models" && ! -L "$src/app/runtime" ]] && runtime_ready "$src/app" "$lockhash";then
    return 0
  fi
  for name in models runtime;do
    path="$src/app/$name"
    if [[ -L "$path" && "$(readlink "$path")" == "$target/$name" ]];then continue;fi
    if [[ -d "$path" && ! -L "$path" ]];then
      mv "$path" "$(mktemp -d "$src/.legacy-$name.XXXXXXXX")/$name" || return 1
    elif [[ -e "$path" || -L "$path" ]];then
      [[ -L "$path" ]] || return 1
      unlink "$path" || return 1
    fi
    ln -s "$target/$name" "$path" || return 1
  done
  printf '%s\n' "$lockhash" >"$src/app/.runtime-ready.tmp" || return 1
  mv "$src/app/.runtime-ready.tmp" "$src/app/.runtime-ready"
}
install_runtime(){
  local lockhash file bytes sha url kind temp target legacy archive
  lockhash="$(sha256sum "$src/runtime.lock.tsv" | cut -d' ' -f1)"
  target="$src/app"
  if [[ -n "${SNAP:-}" ]];then
    target="$data_root/dependencies/$lockhash"
    mkdir -p "$data_root/dependencies" || return 1
    if ! runtime_ready "$target" "$lockhash";then
      for legacy in "$data_root/releases/"*/app;do
        [[ -d "$legacy/models" && ! -L "$legacy/models" && -d "$legacy/runtime" && ! -L "$legacy/runtime" ]] || continue
        runtime_ready "$legacy" "$lockhash" || continue
        temp="$(mktemp -d "$data_root/dependencies/.stage.XXXXXXXX")" || return 1
        cp -al "$legacy/models" "$legacy/runtime" "$temp/" || { rm -rf -- "$temp";return 1; }
        printf '%s\n' "$lockhash" >"$temp/.runtime-ready" || return 1
        publish_runtime "$temp" "$target" || return 1
        break
      done
    fi
  fi
  if runtime_ready "$target" "$lockhash";then
    if [[ -n "${SNAP:-}" ]];then link_runtime "$target" "$lockhash" || return 1;fi
    return 0
  fi
  total_bytes=0
  done_bytes=0
  while IFS=$'\t' read -r kind file bytes sha url;do
    [[ -n "$kind" ]] || continue
    [[ "$bytes" =~ ^[0-9]+$ ]] || return 1
    total_bytes=$((total_bytes+bytes))
  done <"$src/runtime.lock.tsv"
  (( total_bytes > 0 )) || return 1
  if [[ -n "${SNAP:-}" ]];then
    temp="$(mktemp -d "$data_root/dependencies/.stage.XXXXXXXX")" || return 1
  else
    temp="$(mktemp -d "$src/.runtime-stage.XXXXXXXX")" || return 1
  fi
  mkdir -p "$temp/runtime" || return 1
  while IFS=$'\t' read -r kind file bytes sha url;do
    [[ -n "$kind" ]] || continue
    fetch "$file" "$bytes" "$sha" "$url" || { rm -rf -- "$temp";return 1; }
    archive="$(archive_path "$file" "$sha")"
    download_progress "$file" "$bytes" "$archive" "Extracting verified files"
    case "$kind" in
      models) "$unzip_cmd" -q "$archive" 'models/*' -d "$temp" || return 1;;
      ort) "$unzip_cmd" -q "$archive" -d "$temp/runtime/ort" || return 1;;
      cuda-*) "$unzip_cmd" -q "$archive" -d "$temp/runtime/$kind" || return 1;;
      openvino) "$unzip_cmd" -q "$archive" -d "$temp/runtime/openvino" || return 1;;
      *) echo "Invalid runtime lock entry" >&2;return 1;;
    esac
    done_bytes=$((done_bytes+bytes))
  done <"$src/runtime.lock.tsv"
  [[ -s "$temp/models/rf-detr-medium.onnx" && -s "$temp/runtime/ort/onnxruntime/capi/libonnxruntime.so.1.22.0" ]] || return 1
  if [[ -n "${SNAP:-}" ]];then
    printf '%s\n' "$lockhash" >"$temp/.runtime-ready" || return 1
    runtime_ready "$temp" "$lockhash" || return 1
    publish_runtime "$temp" "$target" || return 1
    link_runtime "$target" "$lockhash" || return 1
  else
    if [[ -e "$src/app/runtime" ]];then rm -rf -- "$src/app/runtime";fi
    if [[ -e "$src/app/models" ]];then rm -rf -- "$src/app/models";fi
    mv "$temp/runtime" "$src/app/runtime" || return 1
    mv "$temp/models" "$src/app/models" || return 1
    printf '%s\n' "$lockhash" >"$src/app/.runtime-ready.tmp"
    mv "$src/app/.runtime-ready.tmp" "$src/app/.runtime-ready"
    rmdir "$temp"
  fi
}
progress 0 "Checking models and runtime libraries..."
install_runtime >>"$log" 2>&1 || { notify "Download or installation failed. Retry to resume. See $log.";exit 1; }
progress 95 "Starting local Studio server..."
# Migrate only the menu entry previously generated by Studio's AppImage.
old_entry="${XDG_DATA_HOME:-$HOME/.local/share}/applications/volleyball-studio.desktop"
if [[ -f "$old_entry" ]] && grep -Fxq 'Name=Volleyball Studio' "$old_entry" &&
   grep -Fq "Exec=\"$data_root/releases/" "$old_entry" &&
   grep -Fq '/start-studio"' "$old_entry";then
  rm -f -- "$old_entry"
fi
app="$src/app"
ort="$app/runtime/ort/onnxruntime/capi/libonnxruntime.so.1.22.0"
ov="$(find "$app/runtime/openvino/openvino/libs" -maxdepth 1 -name 'libopenvino_c.so*' -type f | sort | head -1)"
[[ -f "$ort" && -f "$ov" ]]
libpaths="$(find -H "$app/runtime" -type f -name '*.so*' -printf '%h\n' | sort -u | paste -sd: -)"
port=''
for candidate in $(seq 8875 8895);do
  if ! (echo >/dev/tcp/127.0.0.1/"$candidate") 2>/dev/null;then port="$candidate";break;fi
done
[[ -n "$port" ]] || { notify "No free local port in 8875-8895";exit 1; }
(
  cd "$app"
  export VOLLEY_REPOSITORY_ROOT="$app" VOLLEY_RUST_DATA_ROOT="$data_root/data" VOLLEY_RUST_BIND="127.0.0.1:$port"
  unset VOLLEY_DEV_UI_ROOT VOLLEY_SHUTDOWN_TOKEN
  export ORT_DYLIB_PATH="$ort" VOLLEY_OPENVINO_C_LIB="$ov"
  export XDG_CACHE_HOME="$cache_root/runtime" CUDA_CACHE_PATH="$cache_root/runtime/cuda"
  mkdir -p "$CUDA_CACHE_PATH"
  export LD_LIBRARY_PATH="$libpaths${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
  exec nohup "$app/volley-app" </dev/null >>"$data_root/studio.log" 2>&1
) 8>&- 9>&- &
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
device="${VOLLEY_INSTALLER_PROBE:-cuda}"
[[ "$device" == cuda || "$device" == cpu ]] || exit 2
if [[ ! -f "$src/app/.$device-verified" ]];then
  if [[ "$device" == cpu ]];then
    progress 97 "Checking CPU and opening model sessions..."
  else
    progress 97 "Checking NVIDIA CUDA and opening model sessions..."
  fi
  preflight="$("$curl_cmd" --noproxy '*' -fsS --max-time 180 -H 'Content-Type: application/json' -d "{\"probe_runtime\":true,\"device\":\"$device\"}" "$url/api/inference/native/preflight" || true)"
  printf '%s\n' "$preflight" >>"$log"
  if "$jq_cmd" -e --arg device "$device" '.device==$device and .model_checks_passed and (.runtime_sessions|length>=2) and all(.runtime_sessions[];.session_opened==true)' <<<"$preflight" >/dev/null 2>&1;then
    touch "$src/app/.$device-verified"
  else
    notify "$device verification failed. Check the runtime and drivers. Details: $log"
    if $no_browser;then exit 1;fi
  fi
fi
finish_progress success
open_browser "$url/studio"
echo "$url/studio"
