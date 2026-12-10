# GTAVIMap Native

Ultra-lightweight (~504 KB) native Windows Rust collectible tracker using pure Win32 + GDI CPU rendering (**0 MB Dedicated GPU VRAM**, ~26–40 MB RAM) so you can `Alt+Tab` to it alongside LarpCity without triggering 8 GB VRAM spillover.

## Features
- Pure CPU/GDI rendering (no Chromium, WebView2, OpenGL, DX12, or Vulkan)
- Fetches high-zoom Day/Night map tiles and the community-verified [Open GTA 6 Map](https://github.com/fbritoferreira/gta6) dataset (`categories.json` + `locations.json`, cached locally in `cache/`)
- Shows full wrapped descriptions, cash/drug `$` pin indicators, and Chapter/tool lock warnings
- **Live LarpCity tracking (zero edits to `larp.exe`):** read-only `ReadProcessMemory` player position + directional arrow (verified live on build `1.0.2.1`), `Follow (G)` camera lock, distance to hovered pins, and live unencrypted `ASAV` save-header mission display
- Click markers to track collected items (persisted atomically to `progress.json` next to `GTAVIMap.exe`)
- Search categories, areas, cash/money, or individual items (`F`), solo categories (right-click), hide found (`H`), toggle Day/Night (`D`), follow player (`G`), collapse sidebar (`Tab`)

## Build
```powershell
cargo build --release
```
Output: `target/release/GTAVIMap.exe`.

## Credits
- Marker & location data: **Open GTA 6 Map** (https://github.com/fbritoferreira/gta6), licensed under **CC BY 4.0**.
- Map tiles: fetched at runtime from `map-tiles.b-cdn.net` (Day/Night zoom 8–17). Map imagery belongs to Rockstar Games.
- This repository contains original Rust client code only.
