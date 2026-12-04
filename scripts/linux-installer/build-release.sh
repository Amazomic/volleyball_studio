#!/usr/bin/env bash
set -euo pipefail
repo="$1"
out="$2"
version="$3"
sha="$4"
[[ "$sha" =~ ^[a-f0-9]{40}$ ]]
git_source(){ GIT_OPTIONAL_LOCKS=0 git -c safe.directory="$repo" -C "$repo" "$@"; }
[[ "$(git_source rev-parse HEAD)" == "$sha" ]]
git_source diff --quiet HEAD --
export VOLLEY_BUILD_GIT_SHA="$sha"
mkdir -p "$out/publish"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
git_source archive "$sha" rust | tar -C "$work" -xf -
cd "$work/rust"
rustup target add wasm32-unknown-unknown
cargo build --locked --release -p volley-web --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/volley_web.wasm volley-app/static/volley_web.wasm
cargo test --locked -p volley-app linux_picker_decodes_paths_without_wsl_translation
cargo test --locked -p volley-app legacy_ffmpeg_filter_graph_file_option_is_supported
cargo test --locked -p volley-app idle_or_busy_server_report_guards_graceful_shutdown
cargo test --locked -p volley-app browser_lifecycle
cargo build --locked --release -p volley-app
bash "$repo/scripts/linux-installer/build-packages.sh" "$repo" "$work/rust/target/release/volley-app" "$repo/scripts/linux-installer/runtime.lock.tsv" "$out/publish" "$version" "$sha"
(cd "$out/publish";sha256sum *.deb >SHA256SUMS-linux.txt)
