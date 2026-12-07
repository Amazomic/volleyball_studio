#!/usr/bin/env bash
set -euo pipefail
root="$SNAP/gui"
export LD_LIBRARY_PATH="$root/lib"
export XDG_DATA_DIRS="$root/share:/usr/share"
export GSETTINGS_SCHEMA_DIR="$root/share/glib-2.0/schemas"
export GTK_PATH="$root/lib/gtk-3.0"
export GDK_PIXBUF_MODULEDIR="$root/lib/gdk-pixbuf-2.0/2.10.0/loaders"
cache="$SNAP_USER_DATA/.cache/volley-gtk"
mkdir -p "$cache"
export GDK_PIXBUF_MODULE_FILE="$cache/loaders.cache"
tmp="$(mktemp "$cache/loaders.XXXXXX")"
sed "s|/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0|$root/lib/gdk-pixbuf-2.0|g" "$root/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache" >"$tmp"
mv -f "$tmp" "$GDK_PIXBUF_MODULE_FILE"
export GSETTINGS_BACKEND=memory
export GTK_IM_MODULE=xim
unset GTK_MODULES
exec "$root/bin/zenity" "$@"
