#!/usr/bin/env bash
set -euo pipefail
repo="$1"
deb="$2"
version="$3"
[[ "$version" =~ ^v[0-9]+\.[0-9]+$ ]]
[[ -f "$deb/DEBIAN/control" && -d "$deb/usr/lib/volleyball-studio/app" ]]
src="$repo/scripts/linux-installer"
install -m 755 "$src/start-studio.sh" "$deb/usr/lib/volleyball-studio/start-studio"
install -m 755 "$src/uninstall-studio.sh" "$deb/usr/bin/volleyball-studio-uninstall"
install -m 644 "$src/volleyball-studio-uninstall.desktop" "$deb/usr/share/applications/volleyball-studio-uninstall.desktop"
tr -d '\r' <"$src/runtime.lock.tsv" >"$deb/usr/lib/volleyball-studio/runtime.lock.tsv"
sed -i "s/^Version:.*/Version: ${version#v}-2/" "$deb/DEBIAN/control"
if ! grep -Eq '^Depends:.*(^|, )pkexec(,|$)' "$deb/DEBIAN/control";then
  sed -i '/^Depends:/s/$/, pkexec/' "$deb/DEBIAN/control"
fi
