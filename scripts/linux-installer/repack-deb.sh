#!/usr/bin/env bash
set -euo pipefail
repo="$1"
previous="$2"
expected="$3"
out="$4"
version="$5"
[[ "$expected" =~ ^[a-f0-9]{64}$ && "$version" =~ ^v[0-9]+\.[0-9]+$ ]]
[[ "$(sha256sum "$previous" | cut -d' ' -f1)" == "$expected" ]]
[[ "$(dpkg-deb -f "$previous" Package)" == volleyball-studio ]]
[[ "$(dpkg-deb -f "$previous" Architecture)" == amd64 ]]
[[ "$(dpkg-deb -f "$previous" Version)" == "${version#v}-1" ]]
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
dpkg-deb -R "$previous" "$work/deb"
[[ ! -e "$work/deb/DEBIAN/preinst" && ! -e "$work/deb/DEBIAN/postinst" && ! -e "$work/deb/DEBIAN/prerm" && ! -e "$work/deb/DEBIAN/postrm" ]]
bash "$repo/scripts/linux-installer/configure-deb.sh" "$repo" "$work/deb" "$version"
mkdir -p "$out"
dpkg-deb --root-owner-group -Zxz -z6 --build "$work/deb" "$out/volleyboll_studio_${version}_online_installer.deb"
