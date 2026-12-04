#!/bin/bash
set -euo pipefail
repo="$1"
s="$repo/scripts/linux-installer/start-studio.sh"
grep -q '/usr/bin/zenity' "$s"
grep -q 'start_progress' "$s"
grep -q 'download_progress' "$s"
grep -q 'Checking NVIDIA CUDA' "$s"
grep -q 'zenity' "$repo/scripts/linux-installer/build-packages.sh"
! grep -q 'APPIMAGE_EXTRACT_AND_RUN' "$repo/scripts/linux-installer/build-packages.sh"
echo "PASS native progress and mount-free packaging contract"
