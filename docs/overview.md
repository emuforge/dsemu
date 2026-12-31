# Nintendo DS games, straight from the ROM

dsemu plays Nintendo DS (NTR) games and homebrew from `.nds` files (including inside `.zip`
archives). **No Nintendo BIOS or firmware dumps are needed:** dsemu generates Gilead Kutnick's
BSD-2-Clause FreeBIOS (ARM9 and ARM7) directly in Rust and synthesizes a complete SPI firmware
image with configurable language and profile settings, booting titles straight from the ROM.

Builds are published for Linux (x86-64 and arm64, glibc and musl), macOS (Apple silicon, via
MoltenVK), iOS (arm64, via MoltenVK), Windows (x86-64), Android (arm64), and WebAssembly, as
standalone apps, dual libretro / `forge-c` cores (used by the
[emuforge frontend](https://emuforge.org/frontend/) and [emuserver](https://emuforge.org/server/)),
and a zero-import Wasm core with WebGPU/WebGL2 `DS3D` hardware rendering (served by
[wasmemu](https://emuforge.org/web/)).
[Using dsemu](using.md) covers controls, layouts, and settings, [Status](status.md) says what is
implemented today, and [Performance](performance.md) covers core, Vulkan, and JIT speedups.

## Where it comes from

dsemu is a Rust port of [melonDS](https://github.com/melonDS-emu/melonDS) (GPL-3.0-or-later,
commit `068ef39083b4983819ee4ee25c748ff4be59f049`, Copyright 2016-2026 melonDS team) using
FreeBIOS (BSD-2-Clause, Copyright 2013 Gilead Kutnick). [Attribution](../ATTRIBUTION.md) records
the full lineage, licenses, and explicit exclusions.

## What we added

- **100% safe-Rust core (`dsemu-core`).** The dual-CPU NTR hardware core (ARM946E-S + CP15 +
  TCM, ARM7TDMI, dual-CPU scheduler, dual 2D engines, 3D geometry engine and software rasterizer,
  16-channel SPU, Slot-1 cartridges/saves, SPI/touchscreen/RTC) enforces `#![forbid(unsafe_code)]`
  and runs identically across native and WebAssembly targets.
- **GPU-first Vulkan 3D renderer and compositor (`dsemu-vulkan`) and WebAssembly `DS3D` renderer (`dsemu-gpu-packet`, `dsemu-wasm`).**
  An `ash`-based uber-shader Vulkan 3D rasterizer and layered 2D/3D compositor offering 1x to 8x
  internal resolution, FXAA, nearest/bilinear/anisotropic (4x/16x) texture filtering, hi-res
  `DISPCAPCNT` dual-screen 3D, Hybrid screen layouts, per-game rotation (`0`/`90`/`180`/`270`
  degrees), quick screen swap, zero-copy Unix Vulkan-to-OpenGL sharing, 3-slot async Linux
  DMA-BUF export for `emuserver` streaming, zero-copy/staged pictures on Android and macOS,
  bundled MoltenVK on macOS/iOS, and automatic fallback to the CPU software renderer when no
  Vulkan GPU is available ([3D & Vulkan](hw/gpu3d.md)). On WebAssembly, `dsemu-gpu-packet` emits
  compact `DS3D` command packets rendered by `dsemu-gpu.mjs` on WebGPU or WebGL2 with automatic
  CPU software fallback.
- **Optional Cranelift ARM9/ARM7 JIT (`dsemu-jit`).** Native block recompiler on `forge-jit-memory`
  with 16 KiB FastMem read/write lookup tables, tail-call L1 block chaining, and idle-loop
  skipping, falling back automatically to the exact interpreter on unsupported hosts such as
  WebAssembly ([Performance](performance.md)).
- **Pure-Rust FreeBIOS generator and generated SPI firmware.** No ARM cross-compiler or
  proprietary firmware blobs needed; configurable language and favorite color plus host local-time
  RTC seeding in standalone mode ([FreeBIOS, SPI Firmware, and RTC](hw/bios.md)).
- **Shared emuforge app, ecosystem integration, and lab.** Standalone `forge-app` front end with
  the shared 16-language mini-frontend pause menu, ten versioned `forge-state` savestate slots
  with thumbnails, rewind and fast forward, touchscreen pointer mapping across layouts and
  rotations, bindable Blow Mic noise, dual libretro + `forge-c` v0.7 libraries for the
  [emuforge frontend](https://emuforge.org/frontend/) and [emuserver](https://emuforge.org/server/),
  zero-import Wasm for [wasmemu](https://emuforge.org/web/), and headless `dsemu-lab`
  verification; live per-game outcomes belong in the
  [compatibility database](https://emuforge.org/emulators/dsemu/compatibility/).
