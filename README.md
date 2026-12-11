# GTAVIMap Native

Small native Windows companion map (~850 KB single `.exe`, written in Rust with Win32/GDI) for tracking GTA VI collectibles alongside LarpCity. It renders on the CPU (0 MB dedicated GPU VRAM, around 26 to 40 MB of RAM) so you can `Alt+Tab` to it on 8 GB GPUs without triggering VRAM spillover.

![GTAVIMap Native live tracking preview](assets/preview.png)

## Features

- Pure CPU Win32/GDI rendering (no Chromium, WebView2, OpenGL, DX12, or Vulkan).
- Fetches high-zoom Day and Night map tiles and the [Open GTA 6 Map](https://github.com/fbritoferreira/gta6) dataset (`categories.json` + `locations.json`, cached locally in `cache/`), snaps collectible pins 1-to-1 to exact RPF native coordinates where available, moves RNG yellow-box card pins into Yellow loot boxes, and merges duplicate same-card pins within 30 m.
- Shows wrapped descriptions, CPU-decoded `.webp` hover screenshots (4 parallel workers, 360 px downscale, cursor-proximity prefetch, 32-image LRU RAM cap + local disk cache), `$` cash/drug markers, RNG container warnings, and chapter/tool lock notes.
- Attaches read-only to `larp.exe` (`ReadProcessMemory`, leaving `larp.exe` and your shader cache untouched) for live player position and heading (verified on build `1.0.2.1`), auto-enables `Follow (G)` once per session, shows distance to hovered pins, and polls `CCollectableManager` every 1.5 s to auto-mark collected items live. Falls back to reading your latest `ASAV` save when the game is closed.
- Click markers to toggle found state (saved atomically to `progress.json` next to `GTAVIMap.exe`).
- Hotkeys: search (`F`), solo category (right-click), hide found (`H`), toggle Day/Night (`D`), follow player (`G`), collapse sidebar (`Tab`).

## Build

```powershell
cargo build --release
```

Output: `target/release/GTAVIMap.exe`.

## Credits

- Marker and location data: [Open GTA 6 Map](https://github.com/fbritoferreira/gta6) (CC BY 4.0).
- `ASAV` save decryption and LZ4 block decoding adapted from [Noamb15/gta6-ps5-to-victory](https://github.com/Noamb15/gta6-ps5-to-victory) (MIT License); crypto parameters are fetched at runtime and verified by SHA-256, and none are stored in this repo.
- Build `1.0.2.1` `COLLECTABLE` native RVA reference via [letilav0/VISE](https://github.com/letilav0/VISE) (`profiles/natives.1.0.2.1.json`).
- Map tiles: fetched at runtime from `map-tiles.b-cdn.net` (Day/Night zoom 8 to 17). Map imagery belongs to Rockstar Games.
- This repository contains original Rust client code only.
