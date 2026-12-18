<p align="center"><a href="assets/app.png"><img src="assets/app.png" alt="GTAVIMap icon" width="128" height="128"></a></p>

<h1 align="center">GTAVIMap Native</h1>

<p align="center">A small native Windows companion map (a single under-2 MB <code>.exe</code>, written in Rust with Win32/GDI) for tracking GTA VI collectibles alongside LarpCity and VODKA. It renders on the CPU (0 MB dedicated GPU VRAM, usually 20 to 45 MB of RAM; a maximized 4K view holds more tile cache), so you can <code>Alt+Tab</code> to it on 8 GB GPUs without triggering VRAM spillover.</p>

<p align="center">
  <a href="https://github.com/sizzlins/gtavimap-native/releases/latest"><img src="https://img.shields.io/github/v/release/sizzlins/gtavimap-native?style=for-the-badge&logo=github&label=release&color=B7410E" alt="Latest release"></a>
  <a href="https://github.com/sizzlins/gtavimap-native/releases"><img src="https://img.shields.io/github/downloads/sizzlins/gtavimap-native/total?style=for-the-badge&label=downloads&color=0078D4" alt="Downloads"></a>
</p>
<p align="center">
  <img src="https://img.shields.io/badge/made%20with-Rust-B7410E?style=flat-square&logo=rust&logoColor=white" alt="Made with Rust">
  <a href="https://github.com/sizzlins/gtavimap-native/stargazers"><img src="https://img.shields.io/github/stars/sizzlins/gtavimap-native?style=flat-square&logo=github&color=E3B341" alt="Stars"></a>
</p>

<p align="center">Download the <a href="https://github.com/sizzlins/gtavimap-native/releases/latest">latest release</a> and run <code>GTAVIMap.exe</code>. Community: <a href="https://fluxer.com/channels/1578808364215840768/1580864011774197761">Fluxer</a>.</p>

## Start in 30 seconds

1. Copy `mod\gtavimap_sync.luau` and `mod\gtavimap_waypoint.luau` into your runner's `scripts\` folder (VODKA: `vodka\scripts\`, LarpCity: `bin\scripts\`). Skip this step if you only want offline save sync.
2. Launch the game through LarpCity or VODKA.
3. Launch `GTAVIMap.exe`. It attaches on its own. `Alt+Tab` between game and map while you play.

![GTAVIMap Native live tracking preview](assets/preview.png?v=2)

![Waypoint pin matching between GTAVIMap (left) and the in-game map (right)](assets/waypoint-sync.jpg?v=1)

![Night map with search results, selected pin highlight, and category presets](assets/search-night.jpg?v=1)

## What it does

### Tracking

- Click a pin to mark it found. Saves to `progress.json` next to the exe.
- Permanent places (safehouses, shops, ATMs, hospitals, ...) stay visible with Hide Found on.
- Syncs your latest `ASAV` save offline: collectibles, hideout luxury watches, completion %, discovered locations, cleared gang operations, and discovered vehicles.
- With the VISE sync mod, robberies, stunts, gang operations, and owned unique weapons update live from game stats instead of at the next save.
- Live player position, heading, and the rendered camera orientation come from read-only game memory. While Following, frames are presented on the display's refresh clock with interpolation between game-frame updates, so Follow and Compass move smoothly; camera yaw falls back to the VISE sync mod when the camera matrix is unavailable. `Follow (G)` turns on by itself once per session.

### Map

- Day and Night tiles from the [Open GTA 6 Map](https://github.com/fbritoferreira/gta6) dataset (`categories.json` + `locations.json`, cached in `cache/`), rendered on the CPU. Tiles go up to zoom 17; the camera zooms to 20 and smoothly upscales the zoom-17 tiles above 17.
- Collectible pins snap 1-to-1 to exact RPF native coordinates where available. Duplicate same-card pins within 30 m merge, and RNG yellow-box card pins move into Yellow loot boxes.
- Hover a pin for its wrapped description, screenshot (`.webp` or `.jpg`, decoded on the CPU), and distance. `$` marks cash/drug pins, and `!` marks chapter/tool locks.
- `T` toggles a 250-point breadcrumb trail (`Shift+T` clears it), `N` jumps to the nearest uncollected pin, and `Shift` + right-click drops a custom pin with a route-distance line (`X` clears custom pins).
- While Following, `A` (auto-open) shows the nearest marker near where you aim in a bottom-right card and rings it on the map. The `Camera ▾` menu chooses whether auto-open and Compass use the camera (game memory first, VISE mod fallback) or your character, and also holds the Compass toggle.
- `Compass (C)` rotates the map so your look direction points up while following. Toggle it from the `Camera ▾` menu or with `C`; it is off (north-up) by default, freezes when you stop following or drag the map, and turns back to north-up when toggled off. Compass rotation follows the rendered camera matrix directly from game memory every display refresh; if only the mod's 10 Hz yaw is available it eases toward each new heading at constant speed (0.14 s tween) instead of snapping.

### Waypoint

1. Double-click the map.
2. The game gets a waypoint at that spot. This needs `gtavimap_waypoint.luau` in the runner's `scripts\` folder, from step 1 above.
3. `Delete` clears it in both. Setting a destination in game moves the pin here too.

### Text size

- Sidebar slider, 75% to 250%, saved in `progress.json`. Scales all interface text, list rows, and the status bar. Handy at TV distance where Windows display scaling renders inconsistently between apps.

### Mods, in short

- `gtavimap_sync.luau` reads game stats, inventory, the camera angle, and the active waypoint. It writes done ids, camera yaw (fallback when direct memory is unavailable), and waypoint state to `scripts\.data\gtavimap_sync.json`.
- `gtavimap_waypoint.luau` is the one write exception: double-clicking rewrites it with the clicked coordinates, VISE hot-reloads it, and it places the in-game waypoint.
- Unique weapon ids and pins come from [LootGoblinTracker](https://github.com/Matotoru/LootGoblinTracker) `unique_weapons.json`, fetched at runtime.
- Weapon, vehicle, gang, and `Other` pins split by subtype. Category toggles from older versions carry over.

## Hotkeys

| Key | Action |
| --- | --- |
| `F` | Search |
| `Enter` | Jump to first search result |
| Right-click sidebar category | Solo that category |
| Right-click stacked map pins | Pick a pin from the stack |
| `H` | Hide/show found |
| `D` | Day/Night |
| `G` | Follow player |
| `T` | Trail on/off |
| `Shift+T` | Clear trail |
| `N` | Nearest uncollected |
| `A` | Auto-open |
| `C` | Compass rotation on/off |
| `Delete` | Clear waypoint |
| `Shift` + right-click | Drop custom pin |
| `X` | Clear custom pins |
| `R` | Reset camera |
| `Tab` | Collapse sidebar |

## Updates

1. On startup GTAVIMap checks GitHub for a newer release in the background.
2. A newer exe downloads and verifies (size and SHA-256) in the background.
3. It swaps in on your next exit. No restart while you play.

Opt out: set `GTAVIMAP_NO_UPDATE=1`.

## What it tracks

Pin counts below come from the 2026-12-15 Open GTA 6 Map snapshot as the app builds it: 64 categories and 9,299 pins. Cached datasets older than a day re-fetch on the next launch, and the Refresh button forces every dataset (Open GTA 6 Map, native coordinates, card and weapon data, hash database) to update right away, so counts can change after a refresh; the status bar shows the loaded totals and native-snap counts. In the sidebar, `found/total` next to a category is your own progress. A green `$` means the category pays cash, and `!` means a chapter or tool lock applies.

Cards, cocaine flamingos, doubloons, book swaps, Ahol Street Art, WAiNK scans, underwater discoveries, 1010 murals, magazines/books/comics, luxury watches, meteorites, Kenton treasures, Wyman cars and discovered standout vehicles auto-sync from your ASAV save and live game RAM. Gang operations, robberies, stunt jumps, knife flights and under-the-bridge flights sync from save stats (and live with the optional VISE mod, which also tracks owned unique weapons). Categories without per-pin save hash tables (basketball hoops, SCOOP containers, hidden packages, messages in a bottle, unique playlists, most clothing pickups, repeatable yellow loot boxes, vehicle requests/spawns) use live RAM proximity while playing where supported, or manual clicking to mark found. Found state saves to `progress.json`.

<details>
<summary>Collectibles (4,480 pins)</summary>

| Category | Pins | Notes |
| --- | ---: | --- |
| 1010 murals | 5 | Photo and street art progress and unlocks |
| Ahol Street Art | 112 | Photo and street art progress and unlocks |
| Book swaps | 8 | Exploration and 100% progress |
| Clothing pickups | 87 | Wearable gear and clothing pickups |
| Cocaine flamingos | 125 | $ Destroy a white-beaked flamingo for sellable cocaine. 50 found unlocks a cheat |
| Collectible cards | 551 | $ Sell cards and sets for milestone rewards and a trophy |
| Doubloons | 80 | $ Sell relics to Capt. Kenton. Needs scuba or a metal detector after the Key Lento mission |
| Hidden packages | 344 | $ Cash, weed, coke and cash stashes |
| Luxury watches | 43 | Wearable watch styles, plus time cheats at 10 and 20 found. Some sit in safes or hideouts |
| Magazines, books and comics | 189 | Readable or WAiNK scans. Unlocks styles and tattoos |
| Messages in a bottle | 6 | Exploration and 100% progress |
| Meteorites | 327 | $ Sell fragments to Kenton, pawn shops or Lifeinvader |
| SCOOP containers | 385 | $ Cash, drugs, weapons and loot. Locked in chapter 1, needs the Cut-Off Tool in chapter 3 |
| Standout vehicles | 811 | Unique and standout vehicles. Locked luxury cars may need the Slim Jim or Key Cloner |
| Treasures | 60 | $ Sell relics to Capt. Kenton. Needs scuba or a metal detector |
| Underwater discoveries | 33 | $ Sell relics to Capt. Kenton. Needs scuba or a metal detector |
| Unique playlists | 7 | Unlocks music playlists |
| Unique weapons | 119 | Unique weapons, often looted from gang operations |
| Vehicle requests | 28 | Vehicles wanted by Moses, Randy and Wyman. Locked luxury cars may need the Slim Jim or Key Cloner |
| Vehicle spawns | 10 | Parked vehicle spawns, including aircraft. Locked luxury cars may need the Slim Jim or Key Cloner |
| WAiNK scans | 127 | WAiNK phone scan progress and outfit unlocks |
| Yellow loot boxes | 1,023 | $ Cards and random loot from yellow boxes and kickable mailboxes |

</details>

<details>
<summary>Crime (946 pins)</summary>

| Category | Pins | Notes |
| --- | ---: | --- |
| Banks and vaults | 22 | $ Robbery payout |
| Fences and Pay n Spray | 33 | $ Sell hot goods and respray vehicles |
| Gang compounds | 3 | $ Gang operation payout |
| Gang operations | 41 | $ Illegal operations. Cleared operations sync from your save |
| Kitty Litter labs | 20 | $ About $2,000 to $2,500 per lab destroyed. Unlocks in chapter 3 |
| Payday loans | 7 | $ Robbery payout |
| Safes | 334 | $ Safe payouts. Codes are in each pin description |
| Smash 'n' Grabs | 35 | $ Robbery payout |
| Stores to stick up | 87 | $ Robbery payout |
| Towable ATMs | 121 | $ Robbery payout |
| Weapon pickups | 243 | Free weapon pickups |

</details>

<details>
<summary>Activities (1,865 pins)</summary>

| Category | Pins | Notes |
| --- | ---: | --- |
| BASE jumps and parachuting | 64 | Activity and 100% progress |
| Basketball hoops | 100 | Activity and 100% progress |
| Drone time trials | 42 | Activity and 100% progress |
| Fishing spots | 39 | Activity and 100% progress |
| Hunting | 87 | Activity and 100% progress |
| Knife flights | 40 | Activity and 100% progress. Syncs from save stats |
| Meditation spots | 11 | Focus spots and 100% progress. Some unlock by chapter |
| Races | 56 | Activity and 100% progress |
| Random events | 1,028 | Random events around the map |
| Shooting ranges | 15 | Activity and 100% progress |
| Stunts and stunt jumps | 130 | Activity and 100% progress. Syncs from save stats |
| Under the bridge | 202 | Fly under bridges. Syncs from save stats |
| Video games, pool and mini golf | 51 | Activity and 100% progress |

</details>

<details>
<summary>Places (1,665 pins)</summary>

These pins stay visible with Hide Found on.

| Category | Pins | Notes |
| --- | ---: | --- |
| Buildings and landmarks | 81 | Landmarks and named places |
| Food, bars and clubs | 464 | Restaurants, bars, cafes and clubs |
| Leisure and sport | 17 | Cinemas, golf and gyms |
| Police, hospitals and government | 51 | Police stations, hospitals, fire stations and government buildings |
| Safehouses | 27 | Safehouses and garages |
| Shops and services | 559 | Ammu-Nation, ATMs, gas stations, mod shops, clothes, EV chargers, car washes and more |
| Transport | 466 | Airports, bus stops, ferries, helipads, marinas, parking garages and stations |

</details>

<details>
<summary>Other (343 pins)</summary>

| Category | Pins | Notes |
| --- | ---: | --- |
| Armor Spawn | 2 | Body armor spawns |
| Car Dealership | 7 | Vehicle dealerships |
| Car Meet | 7 | Car meet spots |
| Clothing Souvenir | 2 | Souvenir clothing shops |
| Clothing Sportswear | 1 | Sportswear shop |
| Secrets and easter eggs | 278 | Easter eggs and secrets |
| Shipwreck | 7 | Shipwrecks, mostly around the Keys |
| Side Mission | 6 | Side missions and flyer leads |
| Vice City Portal | 14 | Portal and substation locations |
| Waink Noflusher | 4 | No Flusher tag locations |
| Wyman Car | 15 | Wyman's project car parts |

</details>

Discovered locations, cleared gang operations and discovered vehicle models have no pins of their own, so the sidebar progress header shows them as counts next to your save completion percentage.

## If Windows Defender flags the exe

1. Open Protection history and note the exact detection name.
2. Share that name in issue #14.

v0.4.7 was reported as `Trojan:Win32/Bearfoos.B!ml` on one machine. It scans clean locally and Microsoft reports Undetected on VirusTotal. The remaining flags are ML heuristics on an unsigned binary, and a false positive submission is pending. You can also build the same exe from source below.

## Build

1. Install Rust with rustup. Put MSVC `rc.exe`, `windres`, or `llvm-rc` on PATH (or set `RC` to one).
2. Run `cargo build --release`.
3. Output: `target/release/GTAVIMap.exe`. The build embeds the icon, application manifest, and version info from `app.rc` and `app.manifest`. Check in Explorer Properties > Details that the FileVersion matches `Cargo.toml`, since a wrong resource compiler can produce a malformed version block.

Marker icons come from LootGoblinTracker. A scheduled workflow regenerates `assets/icons.webp` when its `dashboard/icons.js` changes and opens a pull request. To refresh it by hand, run `npm ci --prefix scripts` and `node scripts/render-icons.mjs`.

## License

MIT. See [LICENSE](LICENSE) for the full text and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for third-party notices.

## Credits

- Marker and location data, descriptions and hover screenshots: [Open GTA 6 Map](https://github.com/fbritoferreira/gta6), adapted and snapped to native coordinates, [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
- `ASAV` save decryption and LZ4 block decoding adapted from [Noamb15/gta6-save-to-anything](https://github.com/Noamb15/gta6-save-to-anything) (MIT, formerly `gta6-ps5-to-victory`). Crypto parameters are fetched at runtime from [alfizari/GTA-6-Save-decrypt](https://github.com/alfizari/GTA-6-Save-decrypt) and verified by SHA-256; none are stored in this repo.
- Save keys and stat ids named by [NotHGM/gta6-hash-database](https://github.com/NotHGM/gta6-hash-database) (MIT); `robbery_locations.tsv` and `gang_operations.tsv` are fetched at runtime.
- Build `1.0.2.1` `COLLECTABLE` native RVA reference via [letilav0/VISE](https://github.com/letilav0/VISE) (MIT) (`profiles/natives.1.0.2.1.json`).
- Card positions (`card_map.json`), unique weapons (`unique_weapons.json`) and collection/standout details (`collection_details.json`, `standout_details.json`, `standout_keys.json`) from [Matotoru/LootGoblinTracker](https://github.com/Matotoru/LootGoblinTracker), fetched at runtime.
- Native collectible coordinates, save-bridge keys and stunt positions by stat id: [GTAVIMap](https://jeanropke.github.io/GTAVIMap/) native data, fetched at runtime.
- Marker icons (`assets/icons.webp`): rasterized from the SVG icons in [Matotoru/LootGoblinTracker](https://github.com/Matotoru/LootGoblinTracker) (`dashboard/icons.js`).
- Map tiles: fetched at runtime from `map-tiles.b-cdn.net` (Day/Night zoom 8 to 17). Map imagery belongs to Rockstar Games.
- MIT license notices for the adapted code and referenced data are in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). The Rust client code here is original except where noted above.

## PortWatch

PortWatch ownership check: `portwatch-verify-fusht6q1slt9`
