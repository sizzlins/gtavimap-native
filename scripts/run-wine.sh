#!/usr/bin/env sh
# Launch GTAVIMap.exe under Wine in the same 64-bit WINEPREFIX as VODKA/LarpCity.
# Usage: WINEPREFIX=/path/to/prefix ./scripts/run-wine.sh [path/to/GTAVIMap.exe] [args...]
set -eu

exe=${1:-GTAVIMap.exe}
if [ "$#" -gt 0 ]; then shift; fi

wine=${WINE:-wine}
if ! command -v "$wine" >/dev/null 2>&1; then
  echo "Wine not found ('$wine'). Install a 64-bit Wine package (for example wine64) or set WINE=/path/to/wine." >&2
  exit 1
fi
if [ ! -f "$exe" ]; then
  echo "GTAVIMap.exe not found: $exe" >&2
  exit 1
fi

export WINEPREFIX=${WINEPREFIX:-"$HOME/.wine"}
# The in-app update swap calls powershell.exe, which stock Wine does not have.
export GTAVIMAP_NO_UPDATE=${GTAVIMAP_NO_UPDATE:-1}

exec "$wine" "$exe" "$@"
