# GTAVIMap Native

Ultra-lightweight (~811 KB) native Windows Rust collectible tracker using pure Win32 + GDI CPU rendering (**0 MB Dedicated GPU VRAM**, ~26–40 MB RAM) so you can `Alt+Tab` to it alongside LarpCity without triggering 8 GB VRAM spillover.

![GTAVIMap Native live tracking preview](assets/preview.png)

## Features
- Pure CPU/GDI rendering (no Chromium, WebView2, OpenGL, DX12, or Vulkan)
- Fetches high-zoom Day/Night map tiles and the community-verified [Open GTA 6 Map](https://github.com/fbritoferreira/gta6) dataset (`categories.json` + `locations.json`, cached locally in `cache/`)
- Shows full wrapped descriptions, pure-CPU `.webp` hover screenshot previews (16-image LRU RAM cap + local disk cache), cash/drug `$` pin indicators, RNG container warnings, and Chapter/tool lock warnings
- **Live LarpCity tracking & auto-sync (zero edits to `larp.exe`):** read-only `ReadProcessMemory` player position + directional arrow (verified live on build `1.0.2.1`), auto-`Follow (G)` camera lock, distance to hovered pins, **live RAM collectible auto-sync** (`CCollectableManager` polled every 1.5 s — auto-marks magazines, cards, doubloons, flamingos, luxury watches, book swaps, WAiNK/street art, etc. within ~1.5 s of pickup), plus read-only `ASAV` autosave fallback when the game is closed
- Click markers to track collected items (persisted atomically to `progress.json` next to `GTAVIMap.exe`)
- Search categories, areas, cash/money, or individual items (`F`), solo categories (right-click), hide found (`H`), toggle Day/Night (`D`), follow player (`G`), collapse sidebar (`Tab`)

## Build
```powershell
cargo build --release
```
Output: `target/release/GTAVIMap.exe`.

## Credits
- Marker & location data: **Open GTA 6 Map** (https://github.com/fbritoferreira/gta6), licensed under **CC BY 4.0**.
- `ASAV` save decryption & LZ4 block decoding adapted from [Noamb15/gta6-ps5-to-victory](https://github.com/Noamb15/gta6-ps5-to-victory) (MIT License); crypto parameters are fetched at runtime and SHA-256 verified rather than stored in this repo.
- Build `1.0.2.1` `COLLECTABLE` native RVA reference via [letilav0/VISE](https://github.com/letilav0/VISE) (`profiles/natives.1.0.2.1.json`).
- Map tiles: fetched at runtime from `map-tiles.b-cdn.net` (Day/Night zoom 8–17). Map imagery belongs to Rockstar Games.
- This repository contains original Rust client code only.
