// Regenerates assets/icons.webp from LootGoblinTracker's dashboard/icons.js.
// Usage: node scripts/render-icons.mjs [path-to-icons.js]
// Without an argument the current upstream file is fetched from GitHub.

import { readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const { Resvg } = require("@resvg/resvg-js");
const sharp = require("sharp");

const ICONS_URL =
  "https://raw.githubusercontent.com/Matotoru/LootGoblinTracker/main/dashboard/icons.js";
const SIZES = [16, 20, 24];
const CELL = 24;

// Row order must match icon_row() in src/icons.rs.
const ROWS = [
  "landmark", "flamingo", "card", "scoop", "waink_landmark", "magazine", "meditation",
  "underwater", "kenton", "playlist", "hoops", "shooting", "stunt_jump", "race", "drone",
  "arcade", "gang_operation", "bank", "smash_grab", "robbery", "fence", "kitty_lab",
  "loot_box", "watch", "clothing_pickup", "easter_egg", "hidden_pkg", "meteorite", "bottle",
  "book_swap", "mural", "street_art", "standout_car", "under_bridge", "knife_flight",
  "base_jump", "fishing", "hunting", "random_event", "safe", "atm", "payday", "weapon_pickup",
  "safehouse", "business", "fast_food", "bus_stop", "police_station", "activity",
  "local_landmark", "unique_weapon", "side_mission", "portal", "wyman_car", "car_meet",
  "dealership", "armor", "clothes", "waink_landmark", "v_spawn", "gang_compound",
  "weapon_pickup",
];

async function loadIconsSource() {
  const localPath = process.argv[2];
  if (localPath) return readFileSync(localPath, "utf8");
  const res = await fetch(ICONS_URL);
  if (!res.ok) throw new Error(`icons.js fetch failed: HTTP ${res.status}`);
  return res.text();
}

// Upstream icons.js is JavaScript and is executed below. CI runs this script
// only in the credential-free build job, and only assets/icons.webp leaves it.
const src = await loadIconsSource();
const window = {};
new Function("window", src)(window);
const svgs = window.GTA6Icons?.ICON_SVGS;
if (!svgs) throw new Error("icons.js did not define GTA6Icons.ICON_SVGS");

const missing = [...new Set(ROWS.filter((key) => !svgs[key]))];
if (missing.length) throw new Error(`missing upstream icons: ${missing.join(", ")}`);

const width = CELL * SIZES.length;
const height = ROWS.length * CELL;
const atlas = Buffer.alloc(width * height * 4);

ROWS.forEach((key, row) => {
  SIZES.forEach((size, col) => {
    const img = new Resvg(svgs[key], {
      fitTo: { mode: "width", value: size },
      background: "rgba(0,0,0,0)",
    }).render();
    const px = img.pixels;
    for (let y = 0; y < size; y++) {
      for (let x = 0; x < size; x++) {
        const si = (y * img.width + x) * 4;
        const di = ((row * CELL + y) * width + col * CELL + x) * 4;
        atlas[di] = px[si];
        atlas[di + 1] = px[si + 1];
        atlas[di + 2] = px[si + 2];
        atlas[di + 3] = px[si + 3];
      }
    }
  });
});

const outPath = fileURLToPath(new URL("../assets/icons.webp", import.meta.url));
const webp = await sharp(atlas, { raw: { width, height, channels: 4 } })
  .webp({ lossless: true, effort: 6 })
  .toBuffer();
writeFileSync(outPath, webp);
console.log(`wrote assets/icons.webp (${ROWS.length} rows, ${webp.length} bytes)`);
