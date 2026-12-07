#!/usr/bin/env bash
set -euo pipefail
repo="$1"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
export HOME="$work/home" XDG_DATA_HOME="$work/data" XDG_CACHE_HOME="$work/cache"
mkdir -p "$HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME"
source "$repo/scripts/linux-installer/uninstall-studio.sh"
make_fixture(){
  mkdir -p "$data_root/data/uploads" "$data_root/releases/v1.01-test/app" "$cache_root/v1.01" "$cache_root/runtime/cuda" "$XDG_DATA_HOME/applications"
  echo original >"$work/external.mp4"
  ln -sf "$work/external.mp4" "$data_root/data/uploads/linked.mp4"
  echo project >"$data_root/data/project.json"
  echo runtime >"$data_root/releases/v1.01-test/app/model"
  echo download >"$cache_root/v1.01/model.partial"
  echo shader >"$cache_root/runtime/cuda/kernel"
  echo log >"$data_root/launcher.log"
  printf '[Desktop Entry]\nName=Volleyball Studio\nExec="%s/releases/v1.01-test/start-studio"\n' "$data_root" >"$XDG_DATA_HOME/applications/volleyball-studio.desktop"
}
initialize_paths
make_fixture
mkdir -p "$work/protected"
echo untouched >"$work/protected/file"
ln -s "$work/protected" "$cache_root/outside"
acquire_lock
purge_package(){ return 1; }
if remove_installation all;then echo "Failed package purge was accepted";exit 1;fi
[[ -f "$data_root/data/project.json" && -f "$cache_root/v1.01/model.partial" ]]
purge_package(){ return 0; }
remove_installation keep
[[ -f "$data_root/data/project.json" && -L "$data_root/data/uploads/linked.mp4" ]]
[[ ! -e "$cache_root" && ! -e "$data_root/releases" && ! -e "$data_root/launcher.log" ]]
[[ ! -e "$XDG_DATA_HOME/applications/volleyball-studio.desktop" ]]
[[ "$(cat "$work/protected/file")" == untouched ]]
exec 9>&-
make_fixture
acquire_lock
remove_installation all
[[ ! -e "$data_root" && ! -e "$cache_root" ]]
[[ "$(cat "$work/external.mp4")" == original ]]
exec 9>&-
echo "PASS preserve/full cleanup, rejected package purge, external symlinks untouched"
make_fixture
(
  exec 9>"$data_root/launcher.lock"
  flock -n 9
  if (acquire_lock);then echo "Concurrent launch not blocked";exit 1;fi
)
echo "PASS launch lock blocks removal"
