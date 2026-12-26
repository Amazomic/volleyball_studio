#!/usr/bin/env bash
set -euo pipefail
tag="$1"
sha="$2"
previous="$3"
[[ "$tag" =~ ^v[0-9]+\.[0-9]{2}$ && "$previous" =~ ^v[0-9]+\.[0-9]{2}$ && "$sha" =~ ^[a-f0-9]{40}$ ]]
repo="$(cd "$(dirname "$0")/../.." && pwd -P)"
out=/out/publish
export VOLLEY_BUILD_GIT_SHA="$sha"
cp /out/runtime.lock.tsv "$repo/scripts/linux-installer/runtime.lock.tsv"
cd "$repo/rust"
rustup target add wasm32-unknown-unknown
cargo build --locked --release -p volley-web --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/volley_web.wasm volley-app/static/volley_web.wasm
cargo test --locked -p volley-app linux_picker_decodes_paths_without_wsl_translation
cargo test --locked -p volley-app legacy_ffmpeg_filter_graph_file_option_is_supported
cargo test --locked -p volley-app idle_or_busy_server_report_guards_graceful_shutdown
cargo test --locked -p volley-app browser_lifecycle
cargo build --locked --release -p volley-app
bash "$repo/scripts/linux-installer/build-packages.sh" "$repo" "$repo/rust/target/release/volley-app" /out/runtime.lock.tsv "$out" "$tag" "$sha"
deb="$out/volleyboll_studio_${tag}_online_installer.deb"
test "$(dpkg-deb -f "$deb" Version)" = "${tag#v}-2"
test "$(dpkg-deb -f "$deb" Architecture)" = amd64
mkdir /build/deb
dpkg-deb -x "$deb" /build/deb
pkg=/build/deb/usr/lib/volleyball-studio
cmp "$pkg/app/volley-app" "$repo/rust/target/release/volley-app"
test "$(cat "$pkg/source-sha.txt")" = "$sha"
test "$(jq -r .source_sha "$pkg/app/BUILD-INFO.json")" = "$sha"
test "$(jq -r .version "$pkg/app/BUILD-INFO.json")" = "$tag"
printf '%s\n' "$sha" >/out/linux-build.pass
export VOLLEY_TEST_GUI=1 VOLLEY_INSTALLER_PROBE=cpu
bash "$repo/scripts/ci/test_linux_installer.sh" "$out" /out/linux-cache "$tag" /out/previous.deb
printf '%s\n' "$sha" >/out/linux-install.pass
useradd -m -s /bin/bash volley-contract
for name in test_linux_start_progress.sh test_linux_uninstall.sh test_snap_refresh.sh test_snap_auto_close.sh;do
  runuser -u volley-contract -- bash "$repo/scripts/ci/$name" "$repo"
done
bash "$repo/snap/stage-gui-files.sh" /build/gui
bash "$repo/snap/prepare-payload.sh" "$repo" "$deb" "$(sha256sum "$deb"|cut -d' ' -f1)" /build/gui /build/snap "$sha" "${tag#v}"
bash "$repo/snap/test-package.sh" /build/snap "$sha" "${tag#v}"
mkdir /build/snap-output
snap pack /build/snap /build/snap-output
snapfile="/build/snap-output/volleyball-studio_${tag#v}_amd64.snap"
test "$(unsquashfs -cat "$snapfile" studio/source-sha.txt)" = "$sha"
for hook in install configure pre-refresh post-refresh;do
  unsquashfs -cat "$snapfile" "meta/hooks/$hook" >"/build/$hook"
  ! grep -q $'\r' "/build/$hook"
  bash -n "/build/$hook"
done
cp "$snapfile" "$out/"
printf '%s\n' "$sha" >/out/snap-package.pass
