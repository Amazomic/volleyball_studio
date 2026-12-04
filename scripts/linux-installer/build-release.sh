#!/usr/bin/env bash
set -euo pipefail
repo="$1"
out="$2"
version="$3"
sha="$4"
mkdir -p "$out/tools" "$out/publish"
toolbase=https://github.com/AppImage/appimagetool/releases/download/continuous
runtimebase=https://github.com/AppImage/type2-runtime/releases/download/continuous
curl -fsSL --retry 4 -o "$out/tools/appimagetool-x86_64.AppImage" "$toolbase/appimagetool-x86_64.AppImage"
curl -fsSL --retry 4 -o "$out/tools/runtime-x86_64" "$runtimebase/runtime-x86_64"
(cd "$out/tools";sha256sum -c "$repo/scripts/linux-installer/appimage-tools.sha256")
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
mkdir -p "$work/rust"
tar -C "$repo/rust" --exclude=target -cf - . | tar -C "$work/rust" -xf -
cd "$work/rust"
rustup target add wasm32-unknown-unknown
cargo build --locked --release -p volley-web --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/volley_web.wasm volley-app/static/volley_web.wasm
cargo test --locked -p volley-app linux_picker_decodes_paths_without_wsl_translation
cargo test --locked -p volley-app legacy_ffmpeg_filter_graph_file_option_is_supported
cargo build --locked --release -p volley-app
bash "$repo/scripts/linux-installer/build-packages.sh" "$repo" "$work/rust/target/release/volley-app" "$repo/scripts/linux-installer/runtime.lock.tsv" "$out/publish" "$out/tools/appimagetool-x86_64.AppImage" "$version" "$sha"
(cd "$out/publish";sha256sum *.AppImage *.deb >SHA256SUMS-linux.txt)
