# How it was made

dsemu is a Rust port of melonDS (GPL-3.0-or-later) pairing a 100% safe-Rust Nintendo DS (NTR)
core with an optional Vulkan 3D renderer/compositor and Cranelift ARM9/ARM7 JIT. This page
separates owner decisions from agent work, records the build and verification order, and states
what current tests can and cannot prove.

## Owner decisions and agent work

| Area | Owner decided | Agents did |
|---|---|---|
| Base and license audit | Port from melonDS (`068ef39`, GPL-3.0-or-later) and BSD-2-Clause FreeBIOS under GPL-3.0-or-later; explicitly exclude DeSmuME GPL-2.0-only Flash code, non-commercial Qt artwork, non-hardware SPU filters, and dumped NAND tables | Audited source file headers across melonDS, documented every exclusion in [Attribution](../ATTRIBUTION.md), and kept `licenses/` intact |
| Safe core + isolated accelerators | Enforce `#![forbid(unsafe_code)]` across `dsemu-core`; allow strictly isolated `unsafe` only in `dsemu-vulkan` (`vulkan.rs`/`share.rs`) and `dsemu-jit` (`runtime.rs`) behind clean core traits | Built `dsemu-core` with zero `RefCell` or raw pointers, plus `CpuJitBackend` and `HwGraphicsBackend` traits for `dsemu-jit` and `dsemu-vulkan` |
| No proprietary BIOS or firmware | Ship zero Nintendo binaries; build FreeBIOS directly in Rust and generate SPI firmware cleanly | Wrote the pure-Rust ARM32 FreeBIOS generator (verified byte-identical to melonDS `FreeBIOS_Data.h` via SHA-256) and configurable `FirmwareProfile` generator |
| Hardware fidelity first | Match pinned headless melonDS frame-by-frame before optimizing or adding GPU/JIT acceleration | Built `dsemu-dev` lockstep hashing and verified every core optimization pass for bit-exact parity |
| Multi-platform delivery | Publish standalone desktop/mobile apps (with MoltenVK on macOS/iOS), dual libretro + `forge-c` v0.2 libraries, and zero-import Wasm via `emuforge/forge` | Wired `apps/dsemu`, `apps/dsemu-libretro`, `apps/dsemu-wasm`, `apps/dsemu-dev`, `apps/dsemu-lab`, controller SVG/layout assets, and CI workflows |

## Build order and verification

1. **License audit and reference build.** Verified melonDS `068ef39083b4983819ee4ee25c748ff4be59f049`
   headers and exclusions, and built a pinned headless melonDS reference binary (interpreter +
   single-threaded `SoftRenderer`, deterministic RTC `2000-01-01 00:00:00`).
2. **Dual-CPU safe core (`dsemu-core`).** Ported ARM946E-S (with CP15, ITCM/DTCM, PU), ARM7TDMI,
   33.51 MHz dual-CPU scheduler, memory/bus/DMA/timers/IPC/math, pure-Rust FreeBIOS generator,
   SPI firmware/PowerMan/TSC/RTC, Slot-1 cartridges and save chips, dual 2D engines and VRAM
   banks, 3D geometry engine and `SoftRenderer3d`, 16-channel SPU, and 15-section `forge-state`
   savestates. Verified cycle-exact CPU timestamps, 4 MiB Main RAM hashes, and top/bottom
   framebuffers against the pinned reference build.
3. **Core optimization pass.** Optimized CPU dispatch, 512-byte dirty-tracked VRAM flat mirrors,
   RGB18 palette and OAM sprite caches, 3D/2D inner loops, SPU, and DMA9 GXFIFO paths while
   preserving 100% bit-exact parity across 600-frame runs ([Performance](performance.md)).
4. **Vulkan 3D renderer and compositor (`dsemu-vulkan`).** Implemented the `ash` uber-shader
   renderer, layered 2D/3D compositor, hi-res `DISPCAPCNT` capture tracker, 1x..8x scaling,
   FXAA, bilinear/anisotropic filtering, Hybrid/rotated/swapped screen layouts, Unix zero-copy
   sharing, and MoltenVK loading on macOS and iOS. Checked 1x output against `SoftRenderer3d`
   via `dsemu-dev vk-compare`.
5. **Cranelift ARM9/ARM7 JIT (`dsemu-jit`).** Added `CpuJitBackend` and 1 KiB code-page dirty
   tracking to `dsemu-core`, then built the Cranelift block recompiler on `forge-jit-memory` with
   16 KiB FastMem LUTs, tail-call L1 chaining, and idle-loop skipping, checked against the
   interpreter via `dsemu-dev jit-compare`.
6. **Front ends, Wasm, and CI rollout.** Wired `apps/dsemu`, `apps/dsemu-libretro` (libretro +
   `forge-c` v0.2 with Nintendo DS controller assets), `apps/dsemu-wasm` (zero-import Wasm),
   `apps/dsemu-lab`, and CI release workflows across Linux (x86-64/arm64, glibc/musl), macOS
   arm64, iOS arm64, Windows x86-64, Android arm64, and WebAssembly.

## What this can and cannot show

- **Verified:** Unit tests (including FreeBIOS SHA-256 verification and `forge-state` round-trips),
  lockstep comparison against the pinned melonDS reference build, `dsemu-dev vk-compare` and
  `jit-compare`, `dsemu-lab steady`, and `forge-libretro-check`.
- **Not verified everywhere:** No real Nintendo DS hardware with a flashcart is available to the
  maintainers, and CI runs without commercial ROMs or Vulkan GPUs. Interactive Vulkan, MoltenVK,
  touchscreen, and gamepad testing happen on local developer machines, and live per-game outcomes
  belong in the [compatibility database](https://emuforge.org/emulators/dsemu/compatibility/).

See [Attribution](../ATTRIBUTION.md) for full credits and licenses, and emuforge's
[porting guide](https://github.com/emuforge/harness/blob/main/guides/porting.md) for the process
followed here.
