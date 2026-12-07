#!/usr/bin/env bash
set -euo pipefail
repo="$1"
work="$(mktemp -d)"
fixture_pid=''
trap 'if [[ -n "$fixture_pid" ]];then kill "$fixture_pid" 2>/dev/null || true;wait "$fixture_pid" 2>/dev/null || true;fi;rm -rf -- "$work"' EXIT
export HOME="$work/home" XDG_DATA_HOME="$work/data" XDG_CACHE_HOME="$work/cache"
export SNAP="$work/snap" VOLLEY_ZENITY="$work/snap/studio/tools/bin/zenity"
root="$XDG_DATA_HOME/volleyball-studio"
cache="$XDG_CACHE_HOME/volleyball-studio/v1.01"
pkg="$SNAP/studio"
mkdir -p "$HOME" "$pkg/app" "$pkg/tools/bin" "$cache"
cp "$repo/scripts/linux-installer/start-studio.sh" "$pkg/start-studio"
printf 'v1.01\n' >"$pkg/version.txt"
printf '#!/bin/bash\nexit 1\n' >"$pkg/app/volley-app"
chmod +x "$pkg/app/volley-app"
python3 - "$cache" <<'PY'
import pathlib, sys, zipfile
base=pathlib.Path(sys.argv[1])
for name, path in [('models.zip','models/rf-detr-medium.onnx'),('ort.zip','onnxruntime/capi/libonnxruntime.so.1.22.0'),('ov.zip','openvino/libs/libopenvino_c.so')]:
    with zipfile.ZipFile(base/name,'w') as z:
        z.writestr(path, name)
PY
for entry in 'models models.zip' 'ort ort.zip' 'openvino ov.zip';do
  read -r kind name <<<"$entry"
  printf '%s\t%s\t%s\t%s\t%s\n' "$kind" "$name" "$(stat -c %s "$cache/$name")" "$(sha256sum "$cache/$name" | cut -d' ' -f1)" "https://invalid.example/$name"
done >"$pkg/runtime.lock.tsv"
lock="$(sha256sum "$pkg/runtime.lock.tsv" | cut -d' ' -f1)"
a="$(printf '%040d' 1)"
b="$(printf '%040d' 2)"
old="$root/releases/v1.01-$a/app"
mkdir -p "$old/models" "$old/runtime/ort/onnxruntime/capi" "$old/runtime/openvino/openvino/libs" "$root/data"
printf 'project\n' >"$root/data/keep"
printf 'models.zip' >"$old/models/rf-detr-medium.onnx"
printf 'ort.zip' >"$old/runtime/ort/onnxruntime/capi/libonnxruntime.so.1.22.0"
printf 'ov.zip' >"$old/runtime/openvino/openvino/libs/libopenvino_c.so"
printf '%s\n' "$lock" >"$old/.runtime-ready"
printf '%s\n' "$b" >"$pkg/source-sha.txt"
mv "$cache" "$work/saved-cache"
mkdir -p "$cache"
printf '#!/bin/bash\nif [[ "$1" == --proto ]];then printf "unexpected curl\\n" >>"%s";fi\nexit 1\n' "$work/download" >"$pkg/tools/bin/curl"
chmod +x "$pkg/tools/bin/curl"
run_launcher(){
  local rc=0
  timeout 10 bash "$pkg/start-studio" --no-browser >"$work/output" 2>&1 || rc=$?
  [[ "$rc" == 1 ]]
}
run_launcher
shared="$root/dependencies/$lock"
new="$root/releases/v1.01-$b/app"
[[ -f "$shared/.runtime-ready" && -L "$new/models" && -L "$new/runtime" ]]
[[ "$new/models/rf-detr-medium.onnx" -ef "$old/models/rf-detr-medium.onnx" ]]
[[ "$new/runtime/ort/onnxruntime/capi/libonnxruntime.so.1.22.0" -ef "$old/runtime/ort/onnxruntime/capi/libonnxruntime.so.1.22.0" ]]
[[ ! -e "$work/download" ]]
c="$(printf '%040d' 3)"
printf '%s\n' "$c" >"$pkg/source-sha.txt"
run_launcher
[[ "$root/releases/v1.01-$c/app/models/rf-detr-medium.onnx" -ef "$new/models/rf-detr-medium.onnx" ]]
[[ ! -e "$work/download" && "$(cat "$root/data/keep")" == project ]]
echo 'PASS legacy migration, shared runtime reuse, no download, project preserved'

printf '%s\n' "$a" >"$pkg/source-sha.txt"
touch "$root/releases/v1.01-$a/.base-ready"
cp "$pkg/runtime.lock.tsv" "$root/releases/v1.01-$a/runtime.lock.tsv"
cp -a "$pkg/tools" "$root/releases/v1.01-$a/"
cp "$pkg/app/volley-app" "$old/volley-app"
run_launcher
[[ -d "$old/models" && ! -L "$old/models" && ! -L "$old/runtime" ]]
echo 'PASS rollback preserves original physical runtime directories'
cp "$work/saved-cache/"*.zip "$cache/"
printf '%040d\n' 4 >"$pkg/source-sha.txt"
python3 - "$cache/models.zip" <<'PYMODEL'
import sys, zipfile
with zipfile.ZipFile(sys.argv[1],'w') as z:
    z.writestr('models/rf-detr-medium.onnx','updated model')
PYMODEL
new_size="$(stat -c %s "$cache/models.zip")"
new_sha="$(sha256sum "$cache/models.zip" | cut -d' ' -f1)"
sed -i "1c models\tmodels.zip\t$new_size\t$new_sha\thttps://invalid.example/models.zip" "$pkg/runtime.lock.tsv"
next="$(sha256sum "$pkg/runtime.lock.tsv" | cut -d' ' -f1)"
run_launcher
[[ "$next" != "$lock" && -f "$root/dependencies/$next/.runtime-ready" ]]
[[ -f "$shared/.runtime-ready" && -d "$shared/models" ]]
[[ "$(cat "$shared/models/rf-detr-medium.onnx")" == models.zip && "$(cat "$root/dependencies/$next/models/rf-detr-medium.onnx")" == "updated model" ]]
[[ -f "$root/dependencies/$next/runtime/openvino/openvino/libs/libopenvino_c.so" ]]
[[ "$(find "$XDG_CACHE_HOME/volleyball-studio/downloads" -type f | wc -l)" == 3 ]]
[[ ! -e "$work/download" && "$(cat "$root/data/keep")" == project ]]
echo 'PASS changed dependency lock uses verified archive cache; old dependency set retained'

printf '#include <unistd.h>\nint main(void){sleep(60);return 0;}\n' | cc -x c - -o "$old/volley-app"
"$old/volley-app" &
fixture_pid=$!
for _ in {1..20};do
  [[ "$(readlink "/proc/$fixture_pid/exe" 2>/dev/null || true)" == "$old/volley-app" ]] && break
  sleep .05
done
[[ "$(readlink "/proc/$fixture_pid/exe")" == "$old/volley-app" ]]
jq -n --argjson pid "$fixture_pid" --arg exe "$old/volley-app" '{pid:$pid,port:8875,exe:$exe}' >"$root/instance.json"
printf '#!/bin/bash\nprintf "%%s\\n" %q\n' "$(jq -nc --argjson pid "$fixture_pid" '{pid:$pid,shutdown_safe:false,active_jobs:["fixture"]}')" >"$pkg/tools/bin/curl"
printf '%040d\n' 5 >"$pkg/source-sha.txt"
run_launcher
grep -q 'previous Studio version is still running' "$work/output"
kill -0 "$fixture_pid"
[[ "$(cat "$root/data/keep")" == project ]]
echo 'PASS new build refuses to replace a running old instance; no task interrupted'
