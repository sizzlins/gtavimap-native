<p align="center"><a href="assets/app.svg"><img src="assets/app.svg" alt="GTAVIMap icon" width="128" height="128"></a></p>

<h1 align="center">GTAVIMap Native</h1>

<p align="center">Native Windows companion map for GTA VI on VODKA, VODKA Continued, LarpCity, Tequila, and Darner. One 2.3 MB Rust <code>.exe</code> rendered on the CPU: 0 MB GPU VRAM, about 17 to 30 MB RAM, and about 1% of one CPU core idle. Safe to <code>Alt+Tab</code> on 8 GB GPUs.</p>

<p align="center">
  <a href="https://github.com/sizzlins/gtavimap-native/releases/latest"><img src="https://img.shields.io/github/v/release/sizzlins/gtavimap-native?style=for-the-badge&logo=github&label=release&color=B7410E" alt="Latest release"></a>
  <a href="https://github.com/sizzlins/gtavimap-native/releases"><img src="https://img.shields.io/github/downloads/sizzlins/gtavimap-native/total?style=for-the-badge&label=downloads&color=0078D4" alt="Downloads"></a>
</p>
<p align="center">
  <img src="https://img.shields.io/badge/made%20with-Rust-B7410E?style=flat-square&logo=rust&logoColor=white" alt="Made with Rust">
  <a href="https://github.com/sizzlins/gtavimap-native/stargazers"><img src="https://img.shields.io/github/stars/sizzlins/gtavimap-native?style=flat-square&logo=github&color=E3B341" alt="Stars"></a>
</p>

<p align="center"><a href="https://github.com/sizzlins/gtavimap-native/releases/latest">Download the latest release</a> · <a href="https://fluxer.com/channels/1578808364215840768/1580864011774197761">Fluxer community</a></p>

## Footprint

Measured on v0.6.12 with a warm cache on an i7-13650HX (20 threads) and RTX 4060 Laptop.

| State | CPU, % of one core | GPU | RAM, private bytes | Working set |
| --- | ---: | ---: | ---: | ---: |
| Idle | about 1% | 0 MB, 0% | 17–22 MB | 2.4–18 MB |
| Continuous drag and zoom (20 s) | about 39% (43% max) | 0 MB, 0% | 24–27 MB | 19–24 MB |

On this 20-thread CPU, active drag and zoom used under 2% of total CPU. Idle working set drops after Windows trims unused pages; private memory stays allocated.

On disk, the exe is 2.3 MB. A fresh cache is 5.6 MB; a used cache measured 229 MB. Tiles and screenshots are optional and the cache is capped near 320 MB.

## Start in 20 seconds

1. Download and run `GTAVIMap.exe`.
2. Click `Yes, Install` on the bottom-left prompt to add `gtavimap_sync.luau` and `gtavimap_route.asi` to VODKA, VODKA Continued, LarpCity, Tequila (`mods\gtavimap_route.asi`), or Darner (`mods\gtavimap_route.asi`) automatically. Nothing to drag or drop. Click `No` if you only want offline save sync.
3. Launch GTA VI through VODKA, VODKA Continued, LarpCity, Tequila, or Darner. `GTAVIMap.exe` attaches on its own and starts following your character.

![GTAVIMap Native live tracking and fastest route preview](assets/preview.png?v=3)

![Waypoint pin and fastest route matching between GTAVIMap (left) and the in-game map (right)](assets/waypoint-sync.jpg?v=2)

![Night map with search results, hover screenshot card, and live fastest route](assets/search-night.jpg?v=2)

## Waypoints and Fastest GPS

1. Double-click anywhere on the map to drop a waypoint in both GTAVIMap and the live game.
2. Press `Delete` to clear it in both. Setting a destination inside the game updates the pin here too.
3. While you're in a vehicle, GTAVIMap draws a live route to your pin.
4. Click `Fastest GPS` to switch between `Fastest GPS` (default) and `Fastest off`. `Fastest GPS` plans by travel time (with shortest-distance fallback on short <1 km trips), allows one-way shortcuts, and probes perpendicular sides of your pin when that saves enough distance. RydeMe stays completely untouched on its own GPS slot either way; click `Fastest off` if you want vanilla legal routing for Auto Drive.
5. Using `x3GPS`? GTAVIMap detects it automatically, skips installing `gtavimap_route.asi`, and falls back to VISE waypoints so the two never conflict.

## Randy's Wish List live radar

1. On first launch, GTAVIMap asks if you want the live Wish List radar on. You can toggle `Wish List: On/Off` in the sidebar header anytime, and it stays quiet until you unlock Randy's Wish List and turns itself off once you finish it.
2. When an undelivered Wish List car spawns within 180 m, `gtavimap_sync.luau` adds a gold highlight to the car in game and drops a gold pin on the companion map with a short name tag.
3. Hover the gold pin for the full car name and distance, or double-click it to set a route straight there. A small nearby card sits next to GTAVIMap (never over the game) when a wanted car is in range.
4. Once you WAiNK-scan, interact with, or get into the car, its gold highlight turns off on its own. Already delivered cars sync from your save so they stop lighting up.

![Live Randy's Wish List gold pin and compact Growler tag on the companion map](assets/wishlist-map.jpg)

![Gold highlight on an undelivered Pfister Growler in game before WAiNK scanning](assets/wishlist-glow.jpg)

## Tracking and Map

- Click a pin to mark it found. Progress saves to `progress.json` next to `GTAVIMap.exe`. Permanent places (safehouses, shops, ATMs, hospitals) stay visible with Hide Found on.
- Offline `ASAV` save sync plus live read-only RAM tracking cover collectibles, watches, completion %, discovered locations, gang operations, and vehicles. With `gtavimap_sync.luau`, robberies, stunts, gang ops, and owned unique weapons update live.
- Forked launcher? Add `"watch_exe": "yourgame.exe"` to `progress.json` next to `GTAVIMap.exe` so live tracking watches your runner's process name instead of only `vodka.exe` / `vodka-continued.exe` / `larp.exe` / `tequila.exe` / `darner.exe`. Using several? List them with commas, preferred first: `"watch_exe": "vodka.exe, yourgame.exe"`.
- Runner installed anywhere? The map finds it from the running game, from VODKA's or Tequila's `launcher-config.json`, from ViceLauncher's `%LOCALAPPDATA%\ViceLauncher\settings.json`, from Darner's `DARNER_DATA_DIR` / `DARNER_HOME` / `%LOCALAPPDATA%\darner`, and from Desktop, Start Menu, taskbar and Recent shortcuts (whatever the folder or shortcut is called). The folder is remembered as `"runner_dir"` in `progress.json` so offline save sync, scripts and mod prompts work there next time; you can also set `"runner_dir"` or `LARP_DIR` by hand. Without any of those, startup checks `C:\Games\Vodka`, `D:\Games\Vodka`, `C:\Games\Tequila`, `D:\Games\Tequila`, `C:\Games\Larp`, `D:\Games\Larp`, `C:\Games\Darner`, `D:\Games\Darner`, `%LOCALAPPDATA%\vodka`, `%LOCALAPPDATA%\tequila`, `%LOCALAPPDATA%\larp`, and `%LOCALAPPDATA%\darner`.
- Live `Follow (G)` and `Compass (C)` follow direct camera memory (falling back to the sync mod yaw), capped at 60 Hz focused / 30 Hz unfocused and paused while covered by the game so they don't compete with GTA VI on high-refresh monitors. `A` auto-opens the marker ahead of where you aim.
- Day and Night tiles render on the CPU up to zoom 20 (upscaling zoom-17 tiles smoothly past 17). Hover any pin for its description, screenshot, cash (`$`), solo/duo/character (`S`/`J`/`L`/`D`), or lock (`!`) note — or search `solo`, `duo`, `jason`, or `lucia` in the sidebar.
- Sidebar text slider scales the UI from 75% to 250% for TV distance.

## Hotkeys

| Key | Action |
| --- | --- |
| Double-click map | Set live waypoint |
| `Delete` | Clear waypoint |
| `F` / `Up`/`Down` / `Enter` / `Esc` | Search / pick result / jump / clear |
| Right-click category / stacked pins | Solo category / pick from stack |
| `H` / `D` | Hide found / Day-Night map |
| `G` / `C` / `A` | Follow / Compass / Auto-open |
| `T` / `Shift+T` | Trail on-off / clear trail |
| `N` / `R` / `Tab` | Nearest uncollected / reset view / collapse sidebar |
| `Shift` + right-click / `X` | Drop custom pin / clear custom pins |

## How the companion mods work

- `gtavimap_route.asi` is downloaded on demand from GitHub Releases (SHA-256 verified) and runs inside GTA VI build `1.0.2.1` (VODKA / VODKA Continued `plugins\`, LarpCity `bin\plugins\`, Tequila / Darner `mods\`, or renamed to `.dll` in `%LOCALAPPDATA%\larp\mods\`). It places and clears waypoints directly, exports the live fastest road path to GTAVIMap, and switches in-game slot 0 when `Fastest GPS` is on.
- `gtavimap_sync.luau` runs in VISE `scripts\` to report live robbery/stunt/gang stats, owned unique weapons, fallback camera yaw, in-game waypoint position, and nearby Randy's Wish List cars (with in-game gold highlights) to `scripts\.data\gtavimap_sync.json`.
- Older drag-and-drop installs of `gtavimap_waypoint.luau` stay idle once `gtavimap_route.asi` is present, so nothing double-fires. Outdated `gtavimap_sync.luau` / `gtavimap_route.asi` update in place, keeping a `.bak` copy of the previous sync script.

## Offline mode

GTAVIMap can run with zero outbound network connections once its cache is populated (live tracking, save sync, Fastest GPS, and waypoints are all local):

1. While online, right-click `Refresh` and choose **Download Day/Night map for offline (z8-14, ~45 MB)** to pre-cache the entire map at street level into `cache\tiles\` (zooming past 14 upscales the cached `z=14` tiles automatically).
2. Enable **Offline mode** from the `Refresh` right-click menu (persisted as `"offline_mode": true` in `progress.json`), or force it per session with `GTAVIMAP_OFFLINE=1` or `--offline`.
3. In offline mode, GTAVIMap never opens a WinHTTP session, skips update checks and 24 h refreshes, and skips startup cache pruning so your `cache\tiles\` and `cache\screenshots\` folders stay intact.

## Updates

1. On launch, GTAVIMap checks GitHub for a newer release in the background.
2. Any update downloads and checks size plus SHA-256, then shows an **Install / Skip** card.
3. Click **Install** to swap in the new exe when you exit. Click **Skip** to ignore that release until a newer one appears. Unanswered updates are discarded. Set `GTAVIMAP_NO_UPDATE=1` to opt out.

## Linux (Wine)

Start `GTAVIMap.exe` in the **same 64-bit `WINEPREFIX`** as VODKA, VODKA Continued, LarpCity, Tequila, or Darner. Live tracking reads the runner's process memory, save sync reads its `data` folder, and the mod installer writes to its `scripts`, `plugins`, or `mods` folders. A different prefix can't see the game.

Setup takes about 2 minutes once Wine is installed.

1. Install 64-bit Wine (package name varies by distro; Debian/Ubuntu: `sudo apt install wine64`) and check it:
   ```sh
   wine --version
   ```
2. Start GTAVIMap with your runner's prefix:
   ```sh
   WINEPREFIX="$HOME/.wine" ./scripts/run-wine.sh /path/to/GTAVIMap.exe
   ```
   Replace `$HOME/.wine` with the prefix containing VODKA, VODKA Continued, LarpCity, Tequila, or Darner.
   - **Steam Proton:** run it inside the game's Proton prefix, for example `protontricks-launch --appid <game-app-id> /path/to/GTAVIMap.exe`.
   - **Lutris:** use the runner's Wine prefix.
3. For a runner in another folder, set `LARP_DIR` to its Windows path inside the prefix:
   ```sh
   LARP_DIR='Z:\home\me\Games\Larp' WINEPREFIX="$HOME/.wine" ./scripts/run-wine.sh /path/to/GTAVIMap.exe
   ```
   Wine's `C:` and `D:` map to the prefix's drives, and `Z:` maps to `/`. GTAVIMap checks `C:\Games\Vodka`, `D:\Games\Vodka`, `C:\Games\Tequila`, `D:\Games\Tequila`, `C:\Games\Larp`, `D:\Games\Larp`, `C:\Games\Darner`, `D:\Games\Darner`, `%LOCALAPPDATA%\vodka`, `%LOCALAPPDATA%\tequila`, `%LOCALAPPDATA%\larp`, and `%LOCALAPPDATA%\darner`. If the runner is already running, GTAVIMap also finds it from the live process.
4. Update GTAVIMap by replacing `GTAVIMap.exe` with the new release. `scripts/run-wine.sh` sets `GTAVIMAP_NO_UPDATE=1` because the in-app update needs `powershell.exe`, which stock Wine doesn't have. If your prefix provides PowerShell, set `GTAVIMAP_NO_UPDATE=0`.

The in-game `gtavimap_route.asi` and `gtavimap_sync.luau` need the game to load VISE/ASI mods under Wine or Proton. The map's one-click installer writes them to the same runner folders it detects on Windows.

## What it tracks

Pin counts below come from the 2026-12-15 Open GTA 6 Map snapshot: 64 categories and 9,299 pins. Cached datasets older than a day refresh on the next launch, and `Refresh` forces every dataset to update right away. Collectible pins snap 1-to-1 to native RPF coordinates where available.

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
| Moses' Requests | 7 | Vehicles wanted by Moses. Locked luxury cars may need the Slim Jim or Key Cloner |
| Randy's Wish List | 19 | Vehicles wanted by Randy. Locked luxury cars may need the Slim Jim or Key Cloner |
| SCOOP containers | 385 | $ Cash, drugs, weapons and loot. Locked in chapter 1, needs the Cut-Off Tool in chapter 3 |
| Standout vehicles | 811 | Unique and standout vehicles. Locked luxury cars may need the Slim Jim or Key Cloner |
| Treasures | 60 | $ Sell relics to Capt. Kenton. Needs scuba or a metal detector |
| Underwater discoveries | 33 | $ Sell relics to Capt. Kenton. Needs scuba or a metal detector |
| Unique playlists | 7 | Unlocks music playlists |
| Unique weapons | 119 | Unique weapons, often looted from gang operations |
| Vehicle spawns | 10 | Parked vehicle spawns, including aircraft. Locked luxury cars may need the Slim Jim or Key Cloner |
| WAiNK scans | 127 | WAiNK phone scan progress and outfit unlocks |
| Wyman's Requests | 2 | Vehicles wanted by Wyman. Locked luxury cars may need the Slim Jim or Key Cloner |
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

Discovered locations, cleared gang operations, and discovered vehicle models appear as counts in the sidebar progress header.

## If Windows Defender flags the exe

1. Open Protection history and copy the exact detection name.
2. Post that name in issue #14, or build from source below.

Release binaries are unsigned and read game memory, which can trigger ML heuristics on some machines. Both `GTAVIMap.exe` and `gtavimap_route.asi` scan clean locally with `MpCmdRun`.

## Build from source

1. Install Rust with rustup and put MSVC `rc.exe`, `windres`, or `llvm-rc` on `PATH` (or set `RC`).
2. Build the companion map: `cargo build --release -p gtavimap --locked`
3. Optionally build the route plugin: `cargo build --release -p gtavimap_route --locked`
4. Output: `target\release\GTAVIMap.exe` and `target\release\gtavimap_route.dll` (rename to `.asi` for manual install).

To regenerate marker icons from LootGoblinTracker by hand, run `npm ci --prefix scripts` and `node scripts/render-icons.mjs`.

## License

MIT. See [LICENSE](LICENSE) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

## Credits

- Marker data, descriptions, and screenshots: [Open GTA 6 Map](https://github.com/fbritoferreira/gta6), [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).
- `ASAV` save decryption and LZ4 decoding adapted from [Noamb15/gta6-save-to-anything](https://github.com/Noamb15/gta6-save-to-anything) (MIT). Crypto parameters are fetched at runtime from [alfizari/GTA-6-Save-decrypt](https://github.com/alfizari/GTA-6-Save-decrypt) and SHA-256 verified.
- Save keys and stat ids: [NotHGM/gta6-hash-database](https://github.com/NotHGM/gta6-hash-database) (MIT).
- Build `1.0.2.1` native RVA reference: [letilav0/VISE](https://github.com/letilav0/VISE) (MIT).
- Fastest road routing RVAs, request flags, and better-side search in `route-mod/` adapted from [Alexr03/x3GPS](https://github.com/Alexr03/x3GPS) (MIT).
- Card positions, unique weapons, collection/standout details, and marker icons (`assets/icons.webp`): [Matotoru/LootGoblinTracker](https://github.com/Matotoru/LootGoblinTracker).
- Native collectible coordinates, save-bridge keys, and stunt positions: [GTAVIMap](https://jeanropke.github.io/GTAVIMap/) native data.
- Map tiles: `map-tiles.b-cdn.net`. Map imagery belongs to Rockstar Games.

## PortWatch

PortWatch ownership check: `portwatch-verify-fusht6q1slt9`
