#!/usr/bin/env bash
set -euo pipefail
repo="$1"
previous="$2"
expected="$3"
gui="$4"
out="$5"
[[ "$expected" =~ ^[a-f0-9]{64}$ ]]
[[ "$(sha256sum "$previous" | cut -d' ' -f1)" == "$expected" ]]
[[ "$(dpkg-deb -f "$previous" Package)" == volleyball-studio ]]
[[ "$(dpkg-deb -f "$previous" Architecture)" == amd64 ]]
[[ "$(dpkg-deb -f "$previous" Version)" == 1.01-2 ]]
[[ -x "$gui/bin/zenity" && -f "$gui/licenses/source-packages.tsv" ]]
[[ ! -e "$out" ]]
mkdir -p "$out/studio" "$out/gui" "$out/bin" "$out/meta/gui"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
dpkg-deb -x "$previous" "$work/deb"
cp -a "$work/deb/usr/lib/volleyball-studio/." "$out/studio/"
cp -a "$gui/." "$out/gui/"
install -m 755 "$repo/scripts/linux-installer/start-studio.sh" "$out/studio/start-studio"
install -m 755 "$repo/snap/launch.sh" "$out/bin/launch"
install -m 755 "$repo/snap/zenity.sh" "$out/studio/tools/bin/zenity"
install -m 644 "$repo/snap/gui/volleyball-studio.desktop" "$out/meta/gui/volleyball-studio.desktop"
install -m 644 "$repo/snap/gui/icon.png" "$out/meta/gui/icon.png"
install -m 644 "$repo/snap/snapshots.yaml" "$out/meta/snapshots.yaml"
python3 - "$repo/snap/snapcraft.yaml" "$out/meta/snap.yaml" <<'PY'
import sys,yaml
with open(sys.argv[1]) as f: spec=yaml.safe_load(f)
spec['links']={key:[spec.pop(key)] for key in ('website','source-code','issues','contact')}
for key in ('parts','platforms','icon'):
    spec.pop(key,None)
spec['architectures']=['amd64']
for app in spec['apps'].values():
    app.pop('desktop',None)
with open(sys.argv[2],'w') as f: yaml.safe_dump(spec,f,sort_keys=False,allow_unicode=True)
PY
chmod -R u+rwX,go+rX,go-w "$out"
snap pack --check-skeleton "$out"
