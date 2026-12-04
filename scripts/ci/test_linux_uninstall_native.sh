#!/usr/bin/env bash
set -euo pipefail
repo="$1"
deb="$2"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
dpkg-deb -x "$deb" "$work/package"
base="$work/package/usr/lib/volleyball-studio"
export HOME="$work/home" XDG_DATA_HOME="$work/data" XDG_CACHE_HOME="$work/cache"
mkdir -p "$HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME"
source "$work/package/usr/bin/volleyball-studio-uninstall"
initialize_paths
curl_cmd="$base/tools/bin/curl"
jq_cmd="$base/tools/bin/jq"
release="$data_root/releases/v1.01-f03642c08ece971f9de0106c101c60573b0eb549"
mkdir -p "$release/app" "$data_root/data" "$cache_root"
cp "$base/app/volley-app" "$base/app/BUILD-INFO.json" "$release/app/"
test -x "$work/package/usr/bin/volleyball-studio-uninstall"
desktop-file-validate "$work/package/usr/share/applications/volleyball-studio-uninstall.desktop"
cmp "$repo/scripts/linux-installer/uninstall-studio.sh" "$work/package/usr/bin/volleyball-studio-uninstall"
port=''
for p in {8875..8895};do
  if ! (echo >/dev/tcp/127.0.0.1/"$p") 2>/dev/null;then port="$p";break;fi
done
[[ -n "$port" ]]
(
 cd "$release/app"
 export VOLLEY_REPOSITORY_ROOT="$release/app" VOLLEY_RUST_DATA_ROOT="$data_root/data" VOLLEY_RUST_BIND="127.0.0.1:$port"
 unset VOLLEY_DEV_UI_ROOT VOLLEY_SHUTDOWN_TOKEN
 exec "$release/app/volley-app"
) >"$work/server.log" 2>&1 &
pid=$!
for _ in {1..100};do
  status="$("$curl_cmd" --noproxy '*' -fsS --max-time 1 "http://127.0.0.1:$port/internal/rewrite-status" 2>/dev/null || true)"
  if [[ -n "$status" ]] && "$jq_cmd" -e --argjson pid "$pid" '.pid==$pid and .shutdown_safe' <<<"$status" >/dev/null;then break;fi
  sleep .1
done
"$jq_cmd" -e --argjson pid "$pid" '.pid==$pid and .shutdown_safe' <<<"$status" >/dev/null || { cat "$work/server.log";exit 1; }
"$jq_cmd" -n --argjson pid "$pid" --argjson port "$port" --arg exe "$release/app/volley-app" '{pid:$pid,port:$port,exe:$exe}' >"$data_root/instance.json"
acquire_lock
[[ "$(installed_processes)" == "$pid" ]]
mv "$data_root/instance.json" "$work/instance.json"
if stop_studio;then echo "Unverified process was allowed";exit 1;fi
kill -0 "$pid"
mv "$work/instance.json" "$data_root/instance.json"
real_curl="$curl_cmd"
cat >"$work/busy-curl" <<EOF
#!/bin/sh
echo '{"pid":$pid,"shutdown_safe":false,"active_jobs":["studio_analysis"]}'
EOF
chmod +x "$work/busy-curl"
curl_cmd="$work/busy-curl"
purge_package(){ echo "Busy check incorrectly allowed purge";return 90; }
if remove_installation all;then echo "Busy process was allowed";exit 1;else [[ "$?" == 20 ]];fi
kill -0 "$pid"
[[ -d "$cache_root" && -d "$data_root" ]]
echo "PASS running unverified or busy Studio is not stopped or removed"
curl_cmd="$real_curl"
stop_studio
wait "$pid"
echo "PASS actual native Rust server graceful SIGTERM from packaged uninstaller"
echo project >"$data_root/data/fixture.txt"
echo cache >"$cache_root/download.partial"
purge_package(){ return 0; }
remove_installation all
[[ ! -e "$data_root" && ! -e "$cache_root" ]]
echo "PASS packaged uninstaller removes isolated application, projects and cache"
