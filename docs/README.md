# dsemu

dsemu is a Nintendo DS (NTR) emulator core written in Rust, part of
[emuforge](https://emuforge.org). It is a port of melonDS (GPL-3.0-or-later) with a 100% safe-Rust
core (`dsemu-core`), built-in BSD-2-Clause FreeBIOS and generated SPI firmware (no Nintendo BIOS
or firmware files needed), a GPU-first Vulkan 3D renderer and layered 2D/3D compositor
(`dsemu-vulkan`), a `DS3D` GPU command-packet backend with WebGPU/WebGL2 browser rendering
(`dsemu-gpu-packet` and `dsemu-wasm`), and an optional Cranelift ARM9/ARM7 block recompiler
(`dsemu-jit`).

Play dsemu as a standalone app (with `forge-app`'s 16-language mini-frontend pause menu), inside
the multi-system [emuforge frontend](https://emuforge.org/frontend/) (which fetches
SHA-256-verified `forge-c` cores on demand and shares saves and savestates with standalone
builds), through [emuserver](https://emuforge.org/server/) (self-hosted library with browser play,
Linux DMA-BUF zero-copy server streaming, cross-device save/savestate sync, and app pairing), or
in a browser with [wasmemu](https://emuforge.org/web/) (`<emuforge-player>` and `wasmemu-pack`
serving `stable` and `nightly` cores at `wasmemu.emuforge.org` with WebGPU/WebGL2 `DS3D`
rendering and the `wasmemu-ui.wasm` overlay).

These pages are built from the `docs/` folder of [the repository](https://github.com/emuforge/dsemu)
at `main`. Per-game test results live in the
[compatibility database](https://emuforge.org/emulators/dsemu/compatibility/), never in these pages.

## Using and building

- **[Using dsemu](using.md)**: running games, controls, touchscreen, screen layouts/rotation, settings, savestates, and libretro / `forge-c` / Wasm usage.
- **[Status](status.md)**: implemented console subsystems, apps, commandments remaining, and known gaps.
- **[Features](features.md)**: emuforge base features, Nintendo DS hardware coverage, and planned extensions.
- **[Development](development.md)**: building, `tools/check.sh`, `dsemu-dev`, `dsemu-lab`, libretro, WebAssembly, and local release builds.
- **[Releasing](releasing.md)**: CI workflows, published platform artifacts (including MoltenVK on macOS/iOS), and provenance attestation.
- **[Releases](releases.md)**: versioned release notes and alpha baseline highlights.

## Design

- **[Architecture](architecture.md)**: crates, ownership model, clocks, dual-CPU slice scheduling, internal boundaries, and Vulkan/JIT integration.
- **[Performance](performance.md)**: core optimizations, `dsemu-vulkan`, `dsemu-jit`, and measured benchmarks.
- **[Savestates](savestates.md)**: all 15 versioned `forge-state` sections, pipeline materialization, and post-load cache reconstruction.
- **[How it was made](how-it-was-made.md)**: owner decisions, agent work, build order, license exclusions, and verification caveats.

## Hardware and formats

- **[The hardware](hw/README.md)**: system map linking ARM946E-S/ARM7TDMI & CP15, dual-CPU timing/DMA/IPC,
  2D engines & VRAM banking, 3D geometry/software/Vulkan rendering, 16-channel SPU, FreeBIOS/SPI
  firmware/RTC, and Slot-1 cartridges/saves.

dsemu is derived from melonDS and is licensed under the GNU General Public License, version 3 or
later. Full credits and exclusions are in [Attribution](../ATTRIBUTION.md). No game, Nintendo
BIOS, or Nintendo firmware data is included.
