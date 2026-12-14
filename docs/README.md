# dsemu

dsemu is a Nintendo DS (NTR) emulator core written in Rust, part of
[emuforge](https://emuforge.org). It is a port of melonDS (GPL-3.0-or-later) with a 100% safe-Rust
core (`dsemu-core`), built-in BSD-2-Clause FreeBIOS and generated SPI firmware (no Nintendo BIOS
or firmware files needed), a GPU-first Vulkan 3D renderer and layered 2D/3D compositor
(`dsemu-vulkan`), and an optional Cranelift ARM9/ARM7 block recompiler (`dsemu-jit`).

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
