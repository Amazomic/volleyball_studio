#!/usr/bin/env bash
set -euo pipefail
repo="$1"
binary="$2"
lock="$3"
out="$4"
tool="$5"
version="$6"
sha="$7"
[[ "$version" =~ ^v[0-9]+\.[0-9]+$ && "$sha" =~ ^[a-f0-9]{40}$ ]]
[[ "$(uname -m)" == x86_64 ]]
[[ -x "$binary" && -f "$lock" && -f "$tool" ]]
mkdir -p "$out"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
base="$work/VolleyballStudio.AppDir"
mkdir -p "$base/app" "$base/tools/bin" "$base/tools/lib" "$base/licenses/debian"
cp "$binary" "$base/app/volley-app"
chmod 755 "$base/app/volley-app"
printf '%s\n' "$version" >"$base/version.txt"
printf '%s\n' "$sha" >"$base/source-sha.txt"
printf '{"version":"%s","source_sha":"%s","platform":"linux-x86_64"}\n' "$version" "$sha" >"$base/app/BUILD-INFO.json"
cp "$lock" "$base/runtime.lock.tsv"
install -m 755 "$repo/scripts/linux-installer/start-studio.sh" "$base/start-studio"
install -m 755 "$repo/scripts/linux-installer/AppRun" "$base/AppRun"
cp "$repo/scripts/linux-installer/volleyball-studio.desktop" "$base/"
cp "$repo/rust/volley-app/static/volleyball-photo.png" "$base/volleyball-studio.png"
cp "$repo/LICENSE" "$base/licenses/Volleyball-Studio.txt"
mkdir -p "$base/tools/real"
for name in ffmpeg ffprobe curl unzip jq zenity;do
  executable="$(command -v "$name")"
  cp -L "$executable" "$base/tools/real/$name"
  while read -r lib;do
    soname="$(basename "$lib")"
    case "$soname" in
      ld-linux*|libc.so.*|libm.so.*|libpthread.so.*|libdl.so.*|librt.so.*|libresolv.so.*|libutil.so.*|libnss_*) continue;;
    esac
    cp -L "$lib" "$base/tools/lib/$soname"
    package="$(dpkg-query -S "$lib" 2>/dev/null | head -1 | cut -d: -f1 || true)"
    if [[ -n "$package" && -f "/usr/share/doc/$package/copyright" ]];then cp -L "/usr/share/doc/$package/copyright" "$base/licenses/debian/$package.txt";fi
  done < <(ldd "$executable" | awk '/=> \//{print $3} /^\s*\//{print $1}')
  package="$(dpkg-query -S "$executable" | head -1 | cut -d: -f1)"
  if [[ -f "/usr/share/doc/$package/copyright" ]];then cp -L "/usr/share/doc/$package/copyright" "$base/licenses/debian/$package.txt";fi
  cat >"$base/tools/bin/$name" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd -P)"
name="$(basename "$0")"
export LD_LIBRARY_PATH="$root/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$root/real/$name" "$@"
EOF
  chmod 755 "$base/tools/bin/$name"
done
cp -a /etc/ssl/certs/ca-certificates.crt "$base/tools/"
cp -a /usr/share/zenity "$base/tools/" 2>/dev/null || true
dpkg-query -W -f='${Package}\t${Version}\n' >"$base/licenses/debian/build-packages.tsv"
dpkg-query -W -f='${binary:Package}\t${source:Package}\t${source:Version}\n' >"$base/licenses/debian/source-packages.tsv"
printf 'Corresponding Debian source versions are listed in source-packages.tsv. Source packages are available from https://snapshot.debian.org/ and https://sources.debian.org/ (search the exact source package and version). Upstream runtime packages and licenses are downloaded directly from the pinned PyPI URLs in runtime.lock.tsv.\n' >"$base/licenses/SOURCES.txt"
for name in ffmpeg ffprobe curl unzip jq;do "$base/tools/bin/$name" --version >/dev/null 2>&1 || [[ "$name" == ffmpeg || "$name" == ffprobe || "$name" == unzip ]];done
"$base/tools/bin/ffmpeg" -version >/dev/null
"$base/tools/bin/ffprobe" -version >/dev/null
chmod +x "$tool"
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$tool" --no-appstream --runtime-file "$(dirname "$tool")/runtime-x86_64" "$base" "$out/Volleyball-Studio-Setup-$version-Online-x86_64.AppImage"
deb="$work/deb"
mkdir -p "$deb/DEBIAN" "$deb/usr/lib/volleyball-studio" "$deb/usr/bin" "$deb/usr/share/applications" "$deb/usr/share/icons/hicolor/256x256/apps"
cp -a "$base/." "$deb/usr/lib/volleyball-studio/"
ln -s ../lib/volleyball-studio/start-studio "$deb/usr/bin/volleyball-studio"
cat >"$deb/usr/bin/volleyball-studio.tmp" <<'EOF'
#!/bin/bash
export VOLLEY_LINUX_DEB=1
exec /usr/lib/volleyball-studio/start-studio "$@"
EOF
rm "$deb/usr/bin/volleyball-studio"
mv "$deb/usr/bin/volleyball-studio.tmp" "$deb/usr/bin/volleyball-studio"
chmod 755 "$deb/usr/bin/volleyball-studio"
cp "$base/volleyball-studio.desktop" "$deb/usr/share/applications/"
cp "$base/volleyball-studio.png" "$deb/usr/share/icons/hicolor/256x256/apps/"
cat >"$deb/DEBIAN/control" <<EOF
Package: volleyball-studio
Version: ${version#v}
Architecture: amd64
Maintainer: Volleyball Studio <https://github.com/Amazomic/volleyball_studio>
Depends: libc6 (>= 2.36), bash, coreutils, util-linux, ca-certificates, xdg-utils
Section: video
Priority: optional
Description: Volleyball Studio online installer
 Native volleyball video analysis and montage; downloads verified AI models and runtimes on first launch.
EOF
dpkg-deb --root-owner-group -Zxz -z6 --build "$deb" "$out/volleyball-studio_${version#v}_amd64.deb"
