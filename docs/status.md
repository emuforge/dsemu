# Status

What is implemented today and what is not. [Roadmap](../ROADMAP.md) describes upcoming work. What
individual games do belongs in the
[compatibility database](https://emuforge.org/emulators/dsemu/compatibility/), never here.

## The console

| Subsystem | Crate / Module | State |
|---|---|---|
| CPUs (ARM946E-S + ARM7TDMI) | `crates/dsemu-core/src/arm/`, `crates/dsemu-jit` | Implemented: cycle-timed safe-Rust interpreters (`ARMv5TE` + CP15 + 32 KiB ITCM / 16 KiB DTCM + PU on ARM9; `ARMv4T` on ARM7) plus optional Cranelift block recompiler (`dsemu-jit`) with 16 KiB FastMem LUTs, tail-call L1 chaining, and idle-loop skipping |
| Memory, Bus, Scheduler, Timers, DMA, IPC, Math | `crates/dsemu-core/src/bus.rs`, `scheduler.rs`, `timers.rs`, `dma.rs`, `ipc.rs`, `math.rs` | Implemented: 4 MiB Main RAM, 32 KiB Shared WRAM, 64 KiB ARM7 WRAM, 12-slot 33.51 MHz dual-CPU scheduler, waitstate tables, Main RAM DMA burst timings, 8 DMA channels, 8 timers, IPCSYNC/IPCFIFO, hardware divider & sqrt |
| Built-in FreeBIOS & SPI Firmware | `crates/dsemu-core/src/bios.rs`, `spi.rs`, `rtc.rs` | Implemented: pure-Rust ARM32 assembler emitting BSD-2-Clause FreeBIOS (4 KiB ARM9, 16 KiB ARM7, byte-identical to melonDS), generated 128 KiB SPI firmware with configurable language and favorite color, PowerMan, TSC touchscreen/Blow Mic, S-35180A RTC |
| Slot-1 Cartridges & Saves | `crates/dsemu-core/src/cart/` | Implemented: dual-CPU Slot-1 bus, KEY1/KEY2 encryption, direct boot secure-area decryption, ROM save-type table, EEPROM (512 B / 8 / 64 / 128 KiB), Flash (256 / 512 KiB / 1 MiB), FRAM, IR passthrough; NAND saves not implemented |
| 2D Graphics & VRAM | `crates/dsemu-core/src/gpu/gpu2d.rs`, `vram.rs` | Implemented: Engines A & B (modes 0..7), VRAM banks A..I with 512-byte dirty-tracked flat mirrors, extended palettes, sprites, windows, blending, mosaic, `DISPCAPCNT` display capture, `DISP_MMEM_FIFO` |
| 3D Graphics (Geometry, Software, Vulkan, WebGPU/WebGL2) | `crates/dsemu-core/src/gpu/gpu3d*.rs`, `crates/dsemu-vulkan`, `crates/dsemu-gpu-packet`, `apps/dsemu-wasm/dsemu-gpu.mjs` | Implemented: GXFIFO, matrix stacks, lighting, clipping, `SoftRenderer3d` (CPU exact reference), `dsemu-vulkan` uber-shader Vulkan 3D renderer & layered 2D/3D compositor (1x..8x, FXAA, nearest/bilinear/anisotropic 4x/16x, hi-res `DISPCAPCNT`, 3-slot async Linux DMA-BUF export, zero-copy/staged pictures on Android and macOS, MoltenVK on macOS/iOS, automatic CPU fallback), and `DS3D` GPU command-packet WebGPU/WebGL2 browser renderer |
| Audio (16-channel SPU) | `crates/dsemu-core/src/spu.rs` | Implemented: 16 channels (PCM8, PCM16, IMA-ADPCM, PSG ch 8..13, LFSR noise ch 14..15), 2 sound capture units, hardware mixer, deterministic 48 kHz stereo resampler |
| Savestates | `crates/dsemu-core/src/state.rs` | Implemented: 15 versioned `forge-state` sections (`ARM9`..`GX3D`) with pipeline materialization and post-load cache reconstruction |

## The apps

| App | Crate | State |
|---|---|---|
| Standalone app | `apps/dsemu` | Implemented on `forge-app`: Linux (x86-64/arm64, glibc/musl), macOS (arm64 with bundled MoltenVK), iOS (arm64 with bundled MoltenVK), Windows (x86-64), Android (arm64, with ADPF performance hints); shared 16-language mini-frontend pause menu, GPU-first Vulkan + JIT with automatic fallbacks, 6 layouts, per-game rotation & swap, 10 savestate slots, rewind/fast-forward, host RTC seeding |
| Libretro and `forge-c` core | `apps/dsemu-libretro` | Implemented on `forge-libretro` and `forge-c` v0.7: exports both `retro_*` and `emuforge_*` with Nintendo DS controller SVG/layout assets and ROM header identification, consumed by the emuforge frontend and emuserver |
| WebAssembly core | `apps/dsemu-wasm` | Implemented on `forge-wasm` and `dsemu-gpu-packet`: zero-import `wasm32-unknown-unknown` core with `DS3D` WebGPU/WebGL2 hardware rendering (`dsemu-gpu.mjs`), CPU software fallback, and `emuforge-worker.mjs` runtime published to `wasmemu` |
| Developer CLI | `apps/dsemu-dev` | Implemented: `run`, `bench`, `vk-bench`, `vk-compare`, `jit-compare`, `jit-bench`, and `state-bench` |
| Compatibility lab | `apps/dsemu-lab` | Implemented on `forge-sweep`: `identify`, `steady`, and `sweep` using lowercase SHA-1 of complete `.nds` files |

## Commandments not kept yet

Against [emuforge's ten commandments](https://github.com/emuforge/harness/blob/main/guides/commandments.md):

| | Missing |
|---|---|
| 1. The interface | `dsemu-core` exposes its own Rust API; `apps/dsemu` and `apps/dsemu-libretro` bridge it to `forge-app`, `forge-libretro`, and `forge-c` |
| 2. One binary | Standalone binaries and `apps/dsemu-libretro` dynamic libraries are packaged separately |
| 3. Steps aside | Standalone app and separate libretro/`forge-c` libraries exist while unified single-binary mode switching is in forge's roadmap |
| 5. The base and settings | Settings are declared in `apps/dsemu/src/lib.rs` rather than queried directly from `dsemu-core` |
| 8. A standard build and speed | No automated speed benchmark gate in CI yet |
| 9. Tested in every mode | CI has no commercial ROMs or Vulkan GPUs, so Vulkan rendering, JIT parity, and full library sweeps run locally |

## Known gaps and guesses

- **Hardware verification:** No real Nintendo DS hardware with a flashcart or debug interface is
  available to the maintainers; verification rests on lockstep comparison against the pinned
  melonDS build (`068ef39`), unit tests, and GBATEK documentation.
- **Intel macOS:** macOS releases target Apple silicon (`arm64`) only; `x86_64` macOS is not
  built.
- **Microphone:** Supports a bindable Blow Mic deterministic white-noise button (`TSC` channel
  `0x60`); live host microphone audio capture is not implemented yet.
- **Wireless / Wi-Fi:** `0x0480_0000..0x0481_0000` implements non-network register/power-state
  and 8 us timer behavior for boot parity; local multiplayer Wi-Fi and WFC networking are not
  implemented.
- **Unimplemented hardware:** Nintendo DSi (TWL) extensions, Slot-2 GBA cartridge bay (GBA ROM,
  Rumble Pak, Memory Expansion Pak), Slot-1 NAND-save cartridges, gamepad-driven virtual stylus,
  and dual OS windows.
- **Savestate rollback on partial load error:** `Nds::load_state` validates framing via
  `forge_state::check` before loading, though a mid-stream field error leaves `self` partially
  mutated unless wrapped by the caller.
