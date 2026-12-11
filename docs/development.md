# Development

You need the Rust toolchain that `rust-toolchain.toml` names.

```sh
cargo build --release
cargo test --workspace
tools/check.sh          # everything CI runs; before every push
tools/check.sh clippy   # only one of its parts: format, clippy, tests, licenses or markdown
```

`tools/check.sh` also needs two tools:

```sh
cargo install --locked cargo-deny
cargo install --locked --git https://github.com/emuforge/forge forge-docs
```

## Playing (`dsemu`)

```sh
cargo build --release -p dsemu
target/release/dsemu path/to/game.nds        # or a .zip containing an .nds file
```

- **Default keys:** arrows or W/A/S/D (D-pad), X (A), Z (B), S/E (X), A/Q (Y), 1 (L), 2 (R),
  Enter (Start), Backspace (Select).
- **Touchscreen:** click and drag on the bottom screen with the mouse.
- **Menu (`F1` / `Escape`):** offers **Screen layout** (`Vertical`, `Horizontal`, `Hybrid Top`,
  `Hybrid Bottom`, `Top only`, `Bottom only`), **Screen gap** (`None`, `Small (8 px)`,
  `Medium (24 px)`, `Large (48 px)`), **Render scale** (`1x` to `8x`), **Anti-aliasing** (`Off`,
  `FXAA`), **Texture filtering** (`Nearest`, `Bilinear`, `Anisotropic 4x`, `Anisotropic 16x`),
  **GPU** (`Automatic`, `Software`, or a detected Vulkan device), and **CPU** (`Automatic`,
  `JIT (Fast)`, `Interpreter (Exact)`), plus controls, 10 savestate slots, and reset.
- **Libretro core:** `cargo build --release -p dsemu-libretro` builds
  `target/release/libdsemu_libretro.so`, verifiable with `forge-libretro-check`.

## Without a window (`dsemu-dev`)

`apps/dsemu-dev` provides fast headless runs for lockstep verification and benchmarking:

```sh
cargo build --release -p dsemu-dev

# Run 300 frames, print per-frame CPU/RAM/framebuffer hashes, and dump final PPMs:
target/release/dsemu-dev run path/to/game.nds 300 -1 /tmp/shot

# Or stream an .nds image from stdin (e.g. directly from a .zip without extracting to disk):
unzip -p path/to/game.zip | target/release/dsemu-dev run - 300

# Benchmark 600 frames (software 3D + interpreter):
unzip -p path/to/game.zip | target/release/dsemu-dev bench - 600

# Compare Vulkan 1x output against software 3D or JIT output against interpreter:
unzip -p path/to/game.zip | target/release/dsemu-dev vk-compare - 300
unzip -p path/to/game.zip | target/release/dsemu-dev jit-compare - 300

# Benchmark active gameplay from a savestate (vk|soft, jit|interp, hold-a|none):
unzip -p path/to/game.zip | target/release/dsemu-dev state-bench - 2400 path/to/slot0.state vk jit hold-a
```

## The lab (`dsemu-lab`)

`apps/dsemu-lab` runs unattended compatibility and determinism checks via `forge-sweep`.
Titles in `apps/dsemu-lab/games.tsv` are identified by the lowercase SHA-1 of their complete
`.nds` ROM file:

```sh
cargo build --release -p dsemu-lab
target/release/dsemu-lab identify path/to/game.zip
target/release/dsemu-lab steady path/to/game.zip
target/release/dsemu-lab sweep path/to/games/ --out /tmp/dsemu-sweep
```

## This documentation

It is the Markdown in `docs/`, and emuforge.org makes the pages. The harness says
[how it is written](https://github.com/emuforge/harness/blob/main/guides/documentation.md), and
`forge-docs check .` (part of `tools/check.sh`) validates every page and link.
