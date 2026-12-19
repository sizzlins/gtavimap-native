# Rattle experiment: `coords` on Open Rattles

A first experiment porting part of GTAVIMap's Rust to [Rattle](https://github.com/openrattles/rattle), the Open Rattles fork of Anthropic's Rust-like verified language.

## Scope

Only `src/coords.rs` is ported. It is the map's pure-computation core (game world <-> UV <-> Web Mercator tile math, camera transforms, hit testing, the player trail), has no Windows APIs, and carries the existing 17 unit tests. The rest of `src/` is Win32/GDI/WinHTTP code and cannot run on Rattle's only target, x86-64 Linux.

The port lives at [`coords/`](coords):

| File | What it is |
|---|---|
| `coords/src/lib.rs` | Port of `src/coords.rs` in Rattle's Rust dialect (ordinary Rust `.rs` syntax) |
| `coords/src/tests.rs` | The 17 tests from `src/coords.rs`, adapted to slice parameters |
| `coords/src/main.rs` | Smoke binary that asserts key geometry results and prints `coords smoke: ok` |
| `coords/MODULE.bazel`, `coords/BUILD.bazel`, `coords/.bazelversion` | Rattle Bazel crate (`rattle_library`, `rattle_test`), pinned to Bazel 9.3.1 |

Differences from `src/coords.rs`:

- `nearest_point`, `aimed_point` and `hit_test` take `&[(usize, f64, f64)]` instead of a generic `IntoIterator`, to keep the first port inside straightforward slice/loop code Rattle's std clearly supports.
- `PlayerTrail` drops the unused `Debug` derive and gains `is_empty`.
- `tile_bounds` is public in all builds (it was `#[cfg(test)]` before).

`src/` is untouched; the Cargo workspace does not include the Rattle crate.

## Status

- **Local Rust dialect check:** `rustc --edition 2024 -D warnings --test rattle/coords/src/lib.rs` passes all 17 tests; `rustc --edition 2024 rattle/coords/src/main.rs` runs the smoke checks.
- **Open Rattles Rattle compiler:** not yet run. Open Rattles publishes no compiler binary, so it has to be bootstrapped on Linux (see below); `.github/workflows/rattle-coords.yml` does that on a GitHub runner.
- **No proofs:** the crate builds with `proved = False` / `rattle build --unproved`. This is an experiment, not a verified build; Rattle makes no guarantees for unproved builds. The port currently has no Rattle contracts.

## Running

Fast check (any OS with rustc, edition 2024):

```sh
rustc --edition 2024 -D warnings --test rattle/coords/src/lib.rs -o /tmp/coords-tests && /tmp/coords-tests
rustc --edition 2024 rattle/coords/src/main.rs -o /tmp/coords-smoke && /tmp/coords-smoke
```

The Rattle check (x86-64 Linux), from the map repo root:

```sh
map=$PWD
git clone https://github.com/openrattles/rattle rattle-open
# Build the compiler in rattle-open/rattle first (./bootstrap.sh, or seeded with an existing compiler)
cd rattle-open/rattle
bazel build --output_groups=code //library/core //library/os //library/access //library/heap //library/global //library/alloc //library/std
libs=()
for c in core os access heap global alloc std; do libs+=("$c=bazel-bin/library/$c/$c.rti"); done
build/rattle build --unproved --crate-name coords_smoke --output /tmp/coords-smoke \
  --library-crates core,os,access,heap,global,alloc,std "${libs[@]}" \
  "coords_smoke=$map/rattle/coords/src/main.rs,core,std"
/tmp/coords-smoke
```

In CI, pushing to `experiment/rattle-coords` runs the `rustc` tests. Dispatching **Rattle coords** manually runs the heavy job: it checks out `openrattles/rattle` at `3e1c7a69ba6d62d4a3b418a08a15170da7b2c3d0`, bootstraps the compiler (`seed` uses sujayakar's bootstrapped upstream compiler as the seed, about 40 minutes; `source` bootstraps from AnTT, about 4 hours), builds the std interfaces unproved, and compiles/runs the smoke binary.

## Fork notes (surveyed before choosing Open Rattles)

| Fork | What it has |
|---|---|
| `openrattles/rattle` | Active community fork (~314 commits ahead): `stack/` crates (`ui`, `ui-state`, `http`, `json`, `server`), Windows-host AnTT work, UI/wasm roadmap. No release binaries. Chosen base. |
| `sujayakar/rattle` | Upstream + 4 commits; publishes a bootstrapped x86-64 Linux compiler (`toolchain` release, revision `4130089`). Used only as the optional bootstrap seed. |
| `New1Direction/rattle` | Self-contained Linux tarball with compiler and std `.rti` files, but a heavily rebranded/expanded fork; not used. |
| `xymoxy/rattle`, `bruce3401/rattle-arm64` | macOS arm64 / ARM64 ports; no use on Windows or x86 Linux. |
| `SmitVadodariya/rattle` | Windows filename fixes and research branches; not used. |

## Next steps

1. Run the CI job and confirm the Open Rattles compiler accepts the `.rs` dialect crate.
2. Turn the crate into a `#[test]`-harness run under Rattle (`rattle_test`), or a plain-Rattle crate with contracts on the core geometry (`requires`/`ensures` and proofs), renamed to `.rt` as the dialect docs describe.
3. Once Open Rattles has Windows output (its roadmap issue #16), reconsider the Win32 shell; today only pure modules like this one can cross over.
