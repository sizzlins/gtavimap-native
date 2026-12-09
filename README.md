# GTAVIMap Native

Ultra-lightweight (~494 KB) native Windows Rust collectible tracker for GTA VI using pure Win32 + GDI CPU rendering (**0 MB Dedicated GPU VRAM**, ~26–40 MB RAM) so you can `Alt+Tab` to it while playing without triggering GPU VRAM spillover.

## Features
- Pure CPU/GDI rendering (no Chromium, WebView2, OpenGL, DX12, or Vulkan)
- Fetches map tiles (Day/Night) and all collectible datasets from [JeanRopke GTAVIMap](https://jeanropke.github.io/GTAVIMap/) and caches them locally in `cache/`
- Click markers to track collected items (persisted atomically to `progress.json` next to `GTAVIMap.exe`)
- Search categories or individual collectibles (`F`), solo categories (right-click), hide found (`H`), toggle Day/Night (`D`), collapse sidebar (`Tab`)

## Build
```powershell
cargo build --release
```
Output: `target/release/GTAVIMap.exe`.

## Credits
Map data & tiles are fetched at runtime from [JeanRopke/GTAVIMap](https://jeanropke.github.io/GTAVIMap/). Map imagery belongs to Rockstar Games. This repository contains original Rust client code only.
