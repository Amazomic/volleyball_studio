FROM rust:1-bookworm@sha256:49b7b30d7c9511319995d1d5f6ad7a1859588064d6d8cb67dac487c548d71d86
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends ffmpeg curl unzip jq zenity xdg-utils ca-certificates desktop-file-utils squashfs-tools libgomp1 && rm -rf /var/lib/apt/lists/*
