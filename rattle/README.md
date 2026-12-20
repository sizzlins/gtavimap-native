# Rattle experiment: `coords` on Open Rattle

A first experiment porting part of GTAVIMap's Rust to [Rattle](https://github.com/openrattleorg/rattle), the Open Rattle fork (formerly Open Rattles / `openrattles/rattle`) of Anthropic's Rust-like verified language.

## Scope

Only `src/coords.rs` is ported. It is the map's pure-computation core (game world <-> UV <-> Web Mercator tile math, camera transforms, hit testing, the player trail), has no Windows APIs, and carries the 17 original unit tests plus one for NaN recovery. The rest of `src/` is Win32/GDI/WinHTTP code and cannot run on Rattle's only target, x86-64 Linux.

The port lives at [`coords/`](coords):

| File | What it is |
|---|---|
| `coords/src/lib.rs` | Port of `src/coords.rs` in Rattle's Rust dialect (ordinary Rust `.rs` syntax) |
| `coords/src/tests.rs` | The 17 tests from `src/coords.rs`, adapted to slice parameters, plus one for `Camera::clamp` NaN recovery |
| `coords/src/main.rs` | Smoke binary that asserts key geometry results and prints `coords smoke: ok` |
| `coords/MODULE.bazel`, `coords/BUILD.bazel`, `coords/.bazelversion` | Rattle Bazel crate (`rattle_library`, `rattle_test`), pinned to Bazel 9.3.1 |

Differences from `src/coords.rs`:

- `nearest_point`, `aimed_point` and `hit_test` take `&[(usize, f64, f64)]` instead of a generic `IntoIterator`, to keep the first port inside straightforward slice/loop code Rattle's std clearly supports.
- `PlayerTrail` drops the `Debug` derive and gains `is_empty`.
- `tile_bounds` is public in all builds (it was `#[cfg(test)]` before).
- Hardening over `src/coords.rs`: `Camera::clamp` recovers NaN zoom/center fields to defaults and `Camera` derives `Debug, PartialEq`; `tile_bounds`/`local_to_tile` clamp zoom to `[BASE_ZOOM, MAX_TILE_ZOOM]` instead of shifting past `i32` at high zooms; `hit_test` rejects negative/NaN radius; `aimed_point` normalizes the forward vector, accepts a point on the player, and rejects zero/non-finite forward or negative limits; `format_distance` switches to km at 999.5 m; `route_distance_m` computes in UV space; `Option::is_none_or` replaces `map_or(true, ...)`.
- `src/coords.rs` itself still has the original behaviors above (untouched on this branch).

`src/` is untouched; the Cargo workspace does not include the Rattle crate.

## Status

- **Local Rust dialect check:** `rustc --edition 2024 -D warnings --test rattle/coords/src/lib.rs` passes all 18 tests; `rustc --edition 2024 rattle/coords/src/main.rs` runs the smoke checks.
- **Compiled and run by Rattle (unproved):** CI run `50529697020` (`Seed compiler + Open Rattle std (quick, unproved)`) put the bootstrapped upstream seed compiler at `rattle-open/rattle/build/rattle`, built Open Rattle's std interfaces at `3e1c7a69` (`bazel build --output_groups=code //library/{core,os,access,heap,global,alloc,std}`), then ran:
  `build/rattle build --unproved --crate-name coords_smoke ... coords_smoke=.../rattle/coords/src/main.rs,core,std`
  It printed `note: this build checks no proof, so no theorem covers it` and `coords smoke: ok`.
- **Rattle-built binary:** run `50572898514` (46 s) uploaded artifact `coords-smoke-rattle-linux-x64`; a copy is at `rattle/coords/build/coords-smoke` (270,464 bytes, ELF 64-bit LSB pie executable, x86-64, static-pie linked, SHA-256 `bd5f0c25c81f28334f3010913880ac8099108ddaf4ab65133fef8e2186844d1d`). Built with Rattle's CLI (unproved), not rustc. The workflow keeps the artifact for 14 days; download with `gh run download <run-id> -R sizzlins/gtavimap-native -n coords-smoke-rattle-linux-x64`.
- **Compiled and run by Open Rattle's own compiler (unproved):** CI run `50530549295` (40m59s on `ubuntu-24.04`) seeded and bootstrapped the compiler at `3e1c7a69` with the two repeated `#[inline]` attributes removed:
  - `bootstrap.sh` ran stages 0–5 and ended with `Stages 4 and 5 are equal. The compiler is build/rattle, and no theorem covers it.`
  - `bazel build --output_groups=code //library/{core,os,access,heap,global,alloc,std}` succeeded (30 actions, ~43 s).
  - The bootstrapped `build/rattle build --unproved ... coords_smoke=.../rattle/coords/src/main.rs,core,std` printed `note: this build checks no proof, so no theorem covers it` and `coords smoke: ok`.
- **Upstream fix merged:** compiler `3e1c7a69` could not self-build as checked out: `fb69a1bd` rejects a repeated `#[inline]`, but `compiler/types/src/well_formed/view.rt` and `compiler/backend/codegen/quick/src/sweep/sets.rt` each still had one pair. [openrattleorg/rattle#220](https://github.com/openrattleorg/rattle/pull/220) deleted one attribute of each pair and was merged by `noler-projects` on 2026-12-19 21:57Z as commit `9d66dd1`. The org/repo moved from `openrattles/rattle` to `openrattleorg/rattle`; the workflow pins `9d66dd184e27e05bb5ef50cebca9bb1f134197a1` with no source patch, and the quick path passed in run `50572898514` (46 s, `coords smoke: ok`).
- **No proofs:** the crate builds with `proved = False` / `rattle build --unproved`. This is an experiment, not a verified build; Rattle makes no guarantees for unproved builds. The port currently has no Rattle contracts.

## Limits

- Only x86-64 Linux is a Rattle target today. The Windows shell of GTAVIMap (Win32/GDI, WinHTTP, process-memory tracking, embedded VISE mods) cannot be built or run with Rattle; only pure modules such as `coords.rs` can cross over.
- Both paths are **unproved** builds; the compiler prints `note: this build checks no proof, so no theorem covers it`. The 18 `#[test]` functions are run by `rustc`, not yet by Rattle's test harness; Rattle runs the `main.rs` smoke binary.
- The full self-host bootstrap was verified once at `3e1c7a69` with the two repeated `#[inline]` lines removed (the fix is now merged upstream in `#220`, commit `9d66dd1`). The workflow pins `9d66dd1` and runs only the quick path; the 41-minute bootstrap is deliberately not in CI because it checks Open Rattle itself, not the coords port. A redundant re-run at `9d66dd1` was cancelled.

## Running

Fast check (any OS with rustc, edition 2024):

```sh
rustc --edition 2024 -D warnings --test rattle/coords/src/lib.rs -o /tmp/coords-tests && /tmp/coords-tests
rustc --edition 2024 rattle/coords/src/main.rs -o /tmp/coords-smoke && /tmp/coords-smoke
```

The Rattle check (x86-64 Linux), from the map repo root. The fast way is to borrow the upstream bootstrapped compiler as the seed (Open Rattle's own compiler takes ~40 minutes to bootstrap):

```sh
map=$PWD
git clone https://github.com/openrattleorg/rattle rattle-open
cd rattle-open/rattle
gh release download toolchain --repo sujayakar/rattle --pattern rattle --dir build --clobber
chmod +x build/rattle
bazel build --output_groups=code //library/core //library/os //library/access //library/heap //library/global //library/alloc //library/std
libs=()
for c in core os access heap global alloc std; do libs+=("$c=bazel-bin/library/$c/$c.rti"); done
build/rattle build --unproved --crate-name coords_smoke --output /tmp/coords-smoke \
  --library-crates core,os,access,heap,global,alloc,std "${libs[@]}" \
  "coords_smoke=$map/rattle/coords/src/main.rs,core,std"
/tmp/coords-smoke
```

For an Open Rattle-built compiler, run `./bootstrap.sh` in `rattle-open/rattle` instead of downloading the seed (current main includes the `#220` `#[inline]` fix), then the same `bazel build` and `build/rattle build` commands. A seeded bootstrap took 40m59s once on the 4-core CI runner (stages 0–5); from AnTT source it is expected to take hours. It checks the fork's self-build and is not part of the coords iteration loop.

In CI, pushing to `experiment/rattle-coords` runs `rustc` tests (6 s). Dispatching **Rattle coords** runs only the seed-compiler path above against pinned `9d66dd184e27e05bb5ef50cebca9bb1f134197a1` (the `#220` merge commit) in about 50 s (run `50571831911`). The 41-minute full-bootstrap job was removed as redundant for the port.

## Fork notes (surveyed before choosing Open Rattle)

| Fork | What it has |
|---|---|
| `openrattleorg/rattle` (was `openrattles/rattle`) | Active community fork (renamed 2026-12-20; ~314 commits ahead when surveyed): `stack/` crates (`ui`, `ui-state`, `http`, `json`, `server`), Windows-host AnTT work, UI/wasm roadmap. No release binaries. Chosen base. Self-build bug fixed in [PR #220](https://github.com/openrattleorg/rattle/pull/220), merged as `9d66dd1`. |
| `sujayakar/rattle` | Upstream + 4 commits; publishes a bootstrapped x86-64 Linux compiler (`toolchain` release, revision `4130089`). Used only as the optional bootstrap seed. |
| `New1Direction/rattle` | Self-contained Linux tarball with compiler and std `.rti` files, but a heavily rebranded/expanded fork; not used. |
| `xymoxy/rattle`, `bruce3401/rattle-arm64` | macOS arm64 / ARM64 ports; no use on Windows or x86 Linux. |
| `SmitVadodariya/rattle` | Windows filename fixes and research branches; not used. |

## Next steps

1. Run the full seeded bootstrap once by hand only if changing the compiler pin or touching compiler sources; it is not needed for coords changes.
2. Run the 18 `#[test]` functions through Rattle's test harness (`rattle_test`) instead of only the smoke binary, or turn the core geometry into a plain-Rattle crate with contracts (`requires`/`ensures` and proofs), renamed to `.rt` as the dialect docs describe.
3. Once Open Rattle has Windows output (its roadmap issue #16), reconsider the Win32 shell; today only pure modules like this one can cross over.
