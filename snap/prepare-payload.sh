#!/usr/bin/env bash
set -euo pipefail
repo="$1"
previous="$2"
expected="$3"
gui="$4"
out="$5"
source_sha="$6"
snap_version="${7:-1.01}"
stable_version="${snap_version%%-dev.*}"
[[ "$stable_version" =~ ^[0-9]+\.[0-9]{2}$ && ( "$snap_version" == "$stable_version" || "$snap_version" == "$stable_version-dev.${source_sha:0:12}" ) ]]
[[ "$source_sha" =~ ^[a-f0-9]{40}$ ]]
[[ "$expected" =~ ^[a-f0-9]{64}$ ]]
[[ "$(sha256sum "$previous" | cut -d' ' -f1)" == "$expected" ]]
[[ "$(dpkg-deb -f "$previous" Package)" == volleyball-studio ]]
[[ "$(dpkg-deb -f "$previous" Architecture)" == amd64 ]]
[[ "$(dpkg-deb -f "$previous" Version)" == "$stable_version-2" ]]
[[ -x "$gui/bin/zenity" && -f "$gui/licenses/source-packages.tsv" ]]
[[ ! -e "$out" ]]
mkdir -p "$out/studio" "$out/gui" "$out/bin" "$out/meta/gui"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
dpkg-deb -x "$previous" "$work/deb"
cp -a "$work/deb/usr/lib/volleyball-studio/." "$out/studio/"
[[ "$(cat "$out/studio/source-sha.txt")" == "$source_sha" ]]
python3 - "$out/studio/app/BUILD-INFO.json" "$source_sha" "$stable_version" <<'PYBUILD'
import json,sys
with open(sys.argv[1]) as f: build=json.load(f)
assert build['source_sha']==sys.argv[2] and build['version']=='v'+sys.argv[3] and build['platform']=='linux-x86_64'
PYBUILD
cp -a "$gui/." "$out/gui/"
install -m 755 "$repo/scripts/linux-installer/start-studio.sh" "$out/studio/start-studio"
install -m 755 "$repo/snap/launch.sh" "$out/bin/launch"
install -m 755 "$repo/snap/refresh-gate.sh" "$out/bin/refresh-gate"
mkdir -p "$out/meta/hooks"
for hook in install pre-refresh post-refresh configure;do
  install -m 755 "$repo/snap/hooks/$hook" "$out/meta/hooks/$hook"
done
install -m 755 "$repo/snap/zenity.sh" "$out/studio/tools/bin/zenity"
install -m 644 "$repo/snap/gui/volleyball-studio.desktop" "$out/meta/gui/volleyball-studio.desktop"
install -m 644 "$repo/snap/gui/icon.png" "$out/meta/gui/icon.png"
install -m 644 "$repo/snap/snapshots.yaml" "$out/meta/snapshots.yaml"
python3 - "$repo/snap/snapcraft.yaml" "$out/meta/snap.yaml" "$snap_version" <<'PY'
import sys,yaml
with open(sys.argv[1]) as f: spec=yaml.safe_load(f)
spec['version']=sys.argv[3]
spec['links']={key:[spec.pop(key)] for key in ('website','source-code','issues','contact')}
for key in ('parts','platforms','icon'):
    spec.pop(key,None)
spec['architectures']=['amd64']
for app in spec['apps'].values():
    app.pop('desktop',None)
with open(sys.argv[2],'w') as f: yaml.safe_dump(spec,f,sort_keys=False,allow_unicode=True)
PY
cursor="$out/gui/share/icons/default/index.theme"
if [[ -L "$cursor" && "$(readlink "$cursor")" == /etc/alternatives/x-cursor-theme ]];then
  rm -- "$cursor"
  printf '[Icon Theme]\nInherits=Adwaita\n' >"$cursor"
fi
python3 - "$out" <<'PYLINKS'
import pathlib, sys
root = pathlib.Path(sys.argv[1]).resolve()
for p in root.rglob("*"):
    if p.is_symlink():
        target = pathlib.Path(p.readlink())
        if target.is_absolute() or not p.resolve().is_relative_to(root) or not p.exists():
            raise SystemExit(f"Invalid packaged symlink: {p.relative_to(root)} -> {target}")
PYLINKS
chmod -R u+rwX,go+rX,go-w "$out"
snap pack --check-skeleton "$out"
