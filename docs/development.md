# Development

Building, testing, running headless verification and benchmarks, and producing local release
packages for dsemu.

## Prerequisites and checks

Install the Rust toolchain pinned by `rust-toolchain.toml` (MSRV 1.90, Rust 2024 edition), plus:

```sh
cargo install --locked cargo-deny
cargo install --locked --git https://github.com/emuforge/forge forge-docs
```

On Linux, the standalone app requires ALSA and udev development headers (`libasound2-dev` and
`libudev-dev` on Debian/Ubuntu) and a Vulkan 1.1+ driver at run time for `dsemu-vulkan`
(automatic software fallback works without a GPU). On macOS, Xcode Command Line Tools and
Homebrew `molten-vk` support native Apple silicon builds.

```sh
cargo build --release
cargo test --workspace
tools/check.sh          # full CI suite (run before every push)
tools/check.sh clippy   # single check: format, clippy, tests, bins, licenses, or markdown
```

## Workspace layout

- `crates/dsemu-core`: `#![forbid(unsafe_code)]` Nintendo DS (NTR) console core.
- `crates/dsemu-jit`: optional Cranelift ARM9/ARM7 block recompiler (`unsafe` isolated to
  `runtime.rs`).
- `crates/dsemu-vulkan`: optional Vulkan 3D renderer and layered 2D/3D compositor (`unsafe`
  isolated to `vulkan.rs` and `share.rs`).
- `crates/dsemu-gpu-packet`: `#![forbid(unsafe_code)]` `DS3D` GPU command-packet encoder feeding
  the WebAssembly WebGPU/WebGL2 renderer (`apps/dsemu-wasm/dsemu-gpu.mjs`).
- `apps/dsemu`, `apps/dsemu-libretro` (libretro + `forge-c` v0.7), `apps/dsemu-wasm`,
  `apps/dsemu-dev`, and `apps/dsemu-lab`.

## Running the standalone app, libretro, and WebAssembly

```sh
cargo build --release -p dsemu
target/release/dsemu path/to/game.nds        # or a .zip containing an .nds file
```

- **Libretro and `forge-c` library:**
  ```sh
  cargo build --release -p dsemu-libretro
  forge-libretro-check target/release/libdsemu_libretro.so path/to/game.nds
  ```
- **WebAssembly core:**
  ```sh
  rustup target add wasm32-unknown-unknown
  ../forge/release/build-wasm.sh .
  ```
- **Android APK:** requires Android SDK/NDK, `aarch64-linux-android`, and `cargo-ndk`:
  ```sh
  ../forge/tools/android-apk.sh dsemu org.emuforge.dsemu dsemu target/android/dsemu.apk
  ```

## Developer CLI (`dsemu-dev`)

`apps/dsemu-dev` runs headlessly for lockstep comparison, Vulkan/JIT parity checks, and
benchmarking (pass `-` as the ROM path to stream `.nds` bytes from stdin):

| Command | Usage and purpose |
|---|---|
| `run` | `dsemu-dev run <rom\|-> <frames> [dump_regs_frame] [ppm_prefix]`: prints per-frame ARM9/ARM7 PC, timestamps, Main RAM hash, top/bottom framebuffer hashes, audio sample count, and optional PPM dumps |
| `bench` | `dsemu-dev bench <rom\|-> <frames>`: benchmarks CPU software 3D + interpreter frame rate |
| `vk-bench` | `dsemu-dev vk-bench <rom\|-> <frames> [scale] [layout] [filter]`: benchmarks `dsemu-vulkan` rendering |
| `vk-compare` | `dsemu-dev vk-compare <rom\|-> <frames>`: compares Vulkan 1x output against `SoftRenderer3d` |
| `jit-compare` | `dsemu-dev jit-compare <rom\|-> <frames>`: verifies `dsemu-jit` parity against the exact interpreter |
| `jit-bench` | `dsemu-dev jit-bench <rom\|-> <frames>`: benchmarks `dsemu-jit` vs interpreter |
| `state-bench` | `dsemu-dev state-bench <rom\|-> <frames> <state_file> [vk\|soft] [jit\|interp] [hold-a\|none]`: benchmarks active gameplay starting from a `.state` file (supports `EMUFORG` app-wrapped or raw core states) |

## Compatibility lab (`dsemu-lab`)

`apps/dsemu-lab` runs unattended sweeps and determinism checks via `forge-sweep`. Titles in
`apps/dsemu-lab/games.tsv` are keyed by lowercase SHA-1 of the complete `.nds` file:

```sh
cargo build --release -p dsemu-lab
target/release/dsemu-lab identify path/to/game.zip
target/release/dsemu-lab steady path/to/game.zip
target/release/dsemu-lab sweep path/to/games/ --out /tmp/dsemu-sweep
```

## Documentation and local release builds

Documentation lives in `docs/` as plain Markdown (no HTML, no em dashes, relative links within
`docs/`). Validate with `forge-docs check .`. Build Rustdoc locally with
`cargo doc --workspace --no-deps`.

For container and native release builds matching CI (including MoltenVK on macOS and iOS), see
[Releasing](releasing.md#local-release-builds).
