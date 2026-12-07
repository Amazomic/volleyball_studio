#!/usr/bin/env bash
set -euo pipefail
out="$(realpath -m "$1")"
[[ ! -e "$out" ]]
mkdir -p "$out"
docker run --rm --mount "type=bind,source=$out,target=/out" debian:12-slim bash -c '
set -euo pipefail
apt-get update -qq
DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends zenity adwaita-icon-theme libglib2.0-bin shared-mime-info >/tmp/apt.log 2>&1 || { tail -50 /tmp/apt.log; exit 1; }
mkdir -p /out/bin /out/lib /out/share /out/licenses
cp /usr/bin/zenity /out/bin/
ldd /usr/bin/zenity | awk "/=> \\//{print \$3}" | while read -r lib; do
  n="$(basename "$lib")"
  case "$n" in ld-linux*|libc.so.*|libm.so.*|libpthread.so.*|libdl.so.*|librt.so.*|libresolv.so.*|libutil.so.*|libnss_*) continue;; esac
  cp -L "$lib" "/out/lib/$n"
done
for dir in zenity glib-2.0 icons themes mime; do
  if test -d "/usr/share/$dir"; then cp -a "/usr/share/$dir" /out/share/; fi
done
mkdir -p /out/share/locale
for lang in ru en en_GB; do if test -d "/usr/share/locale/$lang"; then cp -a "/usr/share/locale/$lang" /out/share/locale/; fi; done
cp -a /usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0 /out/lib/
cp -a /usr/lib/x86_64-linux-gnu/gtk-3.0 /out/lib/
for p in $(dpkg-query -W -f="\${Package}\n"); do if test -f "/usr/share/doc/$p/copyright"; then cp -L "/usr/share/doc/$p/copyright" "/out/licenses/$p.txt"; fi; done
dpkg-query -W -f="\${binary:Package}\t\${source:Package}\t\${source:Version}\n" >/out/licenses/source-packages.tsv
test -s /out/share/zenity/zenity.ui
! LD_LIBRARY_PATH=/out/lib ldd /out/bin/zenity | grep -q "not found"
chown -R $(stat -c %u /out):$(stat -c %g /out) /out
'
