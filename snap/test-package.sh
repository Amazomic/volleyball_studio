#!/usr/bin/env bash
set -euo pipefail
payload="$1"
expected="$2"
snap_version="${3:-1.01}"
stable_version="${snap_version%%-dev.*}"
[[ "$stable_version" =~ ^[0-9]+\.[0-9]{2}$ && ( "$snap_version" == "$stable_version" || "$snap_version" == "$stable_version-dev.${expected:0:12}" ) ]]
[[ "$expected" =~ ^[a-f0-9]{40}$ ]]
[[ "$(cat "$payload/studio/source-sha.txt")" == "$expected" ]]
[[ -x "$payload/studio/app/volley-app" && -x "$payload/bin/launch" ]]
[[ -x "$payload/bin/refresh-gate" ]]
for hook in install pre-refresh post-refresh configure;do
  [[ -x "$payload/meta/hooks/$hook" ]]
done
[[ -s "$payload/gui/share/zenity/zenity.ui" ]]
[[ -s "$payload/gui/share/mime/mime.cache" ]]
[[ -f "$payload/gui/share/icons/default/index.theme" && ! -L "$payload/gui/share/icons/default/index.theme" ]]
[[ ! -e "$payload/meta/gui/volleyball-studio-uninstall.desktop" ]]
python3 - "$payload" "$expected" "$snap_version" <<'PY'
import json,pathlib,sys,yaml
p=pathlib.Path(sys.argv[1])
build=json.loads((p/'studio/app/BUILD-INFO.json').read_text())
assert build['source_sha']==sys.argv[2] and build['platform']=='linux-x86_64'
assert build['version']=='v'+sys.argv[3].split('-dev.')[0]
spec=yaml.safe_load((p/'meta/snap.yaml').read_text())
assert spec['name']=='volleyball-studio' and spec['version']==sys.argv[3]
assert spec['confinement']=='strict' and spec['architectures']==['amd64']
assert spec['apps']['volleyball-studio']['command']=='bin/launch'
assert spec['apps']['volleyball-studio']['refresh-mode']=='ignore-running'
assert {'network','network-bind','opengl','home'} <= set(spec['apps']['volleyball-studio']['plugs'])
for f in p.rglob('*'):
    if f.is_symlink():
        assert not f.readlink().is_absolute() and f.resolve().is_relative_to(p.resolve()) and f.exists(), f
snapshot=yaml.safe_load((p/'meta/snapshots.yaml').read_text())
assert '$SNAP_USER_COMMON/cache' in snapshot['exclude']
assert '$SNAP_USER_COMMON/share/volleyball-studio/releases' in snapshot['exclude']
assert '$SNAP_USER_COMMON/share/volleyball-studio/dependencies' in snapshot['exclude']
PY
snap pack --check-skeleton "$payload"
echo "PASS fresh source SHA, strict Snap metadata, native application, GUI, safe symlinks and snapshot exclusions"
