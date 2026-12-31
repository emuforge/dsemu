# Architecture

How dsemu is structured across its safe core, optional Vulkan and JIT accelerators, and front
ends, how the dual ARM CPUs share time and memory, and how subsystems interact during a frame.

## Crates and layers

Dependencies flow strictly downward from apps to accelerators to `dsemu-core`. `dsemu-core` has
no dependency on Vulkan, Cranelift, or any front end, so it compiles unchanged to native targets
and `wasm32-unknown-unknown`.

| Layer | Crate | Safety | Role |
|---|---|---|---|
| Core | `crates/dsemu-core` | `#![forbid(unsafe_code)]` | Complete Nintendo DS (NTR) console (`Nds` = `Arm9` + `Arm7` + `Bus`): interpreters, CP15/TCM, scheduler, DMA, timers, IPC, math, FreeBIOS, SPI/firmware/TSC, RTC, Slot-1 cart/saves, dual 2D engines, VRAM, 3D geometry + `SoftRenderer3d`, 16-ch SPU, `forge-state` savestates |
| Native accelerators | `crates/dsemu-jit` | `#![deny(unsafe_code)]` (`runtime.rs` only) | Optional Cranelift ARM9/ARM7 block recompiler (`CpuJitBackend`), `forge-jit-memory` W^X heap, 16 KiB FastMem LUTs with SMC protection, tail-call L1 chaining, idle-loop skipping |
| Native accelerators | `crates/dsemu-vulkan` | `#![deny(unsafe_code)]` (`vulkan.rs`, `share.rs` only) | Optional `ash` Vulkan 3D uber-shader rasterizer and layered 2D/3D compositor (`HwGraphicsBackend`), 1x..8x scaling, FXAA, texture filtering, hi-res `DISPCAPCNT`, Unix zero-copy FD sharing, 3-slot async Linux DMA-BUF export, pictures that Android and macOS show from where they are (`forge-gpu-picture`), MoltenVK on macOS/iOS |
| Browser GPU backend | `crates/dsemu-gpu-packet` | `#![forbid(unsafe_code)]` | Compact `DS3D` GPU command-packet encoder (`HwGraphicsBackend`) consumed by `apps/dsemu-wasm/dsemu-gpu.mjs` on WebGPU and WebGL2 |
| Standalone app | `apps/dsemu` | `#![deny(unsafe_code)]` | `forge-app` front end with shared 16-language mini-frontend pause menu, GPU-first Vulkan + automatic JIT selection, Android ADPF performance hints, 6 layouts, per-game rotation/swap, touchscreen mapping, Blow Mic, host RTC seeding, 10 savestate slots, rewind/fast-forward |
| Native core library | `apps/dsemu-libretro` | `#![forbid(unsafe_code)]` | `cdylib` exporting both libretro (`retro_*`) and `forge-c` v0.7 (`emuforge_*`) APIs with Nintendo DS controller SVG/layout assets and ROM header identification |
| WebAssembly core | `apps/dsemu-wasm` | `#![forbid(unsafe_code)]` | Zero-import `wasm32-unknown-unknown` core (`forge-wasm`) running interpreter + `DS3D` WebGPU/WebGL2 packet renderer (`dsemu-gpu.mjs`) with CPU software fallback |
| Developer & lab tools | `apps/dsemu-dev`, `apps/dsemu-lab` | `#![forbid(unsafe_code)]` | Lockstep/Vulkan/JIT verification & benchmark CLI and `forge-sweep` compatibility lab |

## Core ownership and trait boundaries

`Nds` owns three sibling structs with zero `RefCell` interior mutability and zero raw pointers:

- **`Arm9`:** ARM946E-S CPU state, CP15, 32 KiB ITCM, 16 KiB DTCM, and a unified 4 MiB per-4 KiB
  page table (`mem_timings`) packing waitstates and active-mode Protection Unit permissions.
- **`Arm7`:** ARM7TDMI CPU state and cached code waitstate row.
- **`Bus`:** 4 MiB Main RAM, 32 KiB Shared WRAM, 64 KiB ARM7 WRAM, generated ARM9/ARM7 FreeBIOS,
  waitstate tables, `Scheduler`, `Gpu`, `Spu`, `SpiHost`, `Rtc`, `NdsCartSlot`, `Timers`,
  `DmaChannel[8]`, `Ipc`, `MathUnit`, `WifiStub`, and 1 KiB code-page dirty tracking for JIT SMC.

Clean internal traits decouple accelerators from the safe core:

- **`ArmBus`, `CpuBackend`, `CpuJitBackend` (`arm`):** decouple CPU execution from bus ownership
  and allow `dsemu-jit` to run compiled blocks through `Nds::run_frame_with_backends`.
- **`Gpu3dRenderer` (`gpu::gpu3d_soft`) & `HwGraphicsBackend` (`gpu::hw`):** decouple `Gpu3d` and
  `Gpu2d` from both `SoftRenderer3d` and `dsemu-vulkan`.
- **`SpuBus` (`spu`):** decouples SPU DMA reads and sound capture writes from `Bus`.

## Clocks and timing

Every hardware event runs on the **33,513,982 Hz** ARM7 system clock (`scheduler.rs`):

| Domain | Rate / Period | Relation to 33.51 MHz system clock |
|---|---|---|
| ARM7TDMI & System Bus | `33,513,982 Hz` (`1x`) | `1` system tick (`sys_timestamp`) |
| ARM946E-S CPU | `67,027,964 Hz` (`2x`) | `2` ARM9 ticks per system tick (`target << 1`) |
| Scanline (HDraw + HBlank) | `2,130` system ticks (`~15,734 Hz`) | `1,584` ticks HDraw (`48 + 256 * 6`) + `546` ticks HBlank |
| Full frame (263 scanlines) | `560,190` system ticks (`~59.8261 Hz`) | `192` active lines (`0..191`) + `71` VBlank lines (`192..262`) |
| SPU sample clock | `32,728.5 Hz` | Every `1,024` system ticks (`EventId::Spu`, resampled to `48,000 Hz` stereo) |
| RTC crystal | `32,768 Hz` | Periodic `EventId::Rtc` ticks |
| Hardware timers (4 ARM9 + 4 ARM7) | `1`, `64`, `256`, `1,024` ticks | Prescaled from 33.51 MHz system clock (or cascade from timer `n - 1`) |
| ARM9 Math Unit | `18`/`34` ticks (Div), `13` ticks (Sqrt) | Scheduled via `EventId::Div` and `EventId::Sqrt` |

## Order of execution in a frame

`Nds::run_frame` advances in dual-CPU synchronization slices of at most `MAX_ITERATION_CYCLES = 64`
system ticks, stretching by up to `ITERATION_CYCLE_MARGIN = 8` ticks to land directly on an
upcoming event:

1. `Scheduler::next_target` computes the slice end timestamp on the 33.51 MHz clock.
2. **ARM9 step:** ARM9 executes up to `target << 1` (67 MHz ticks) via the interpreter or
   `dsemu-jit`, unless stalled on a full GXFIFO or an active ARM9 DMA channel.
3. **ARM9 timers and 3D Geometry Engine:** ARM9 timers and `Gpu3d` catch up to ARM9's actual
   timestamp (draining GXFIFO commands and raising `IRQ_GXFIFO` / GXFIFO DMA requests).
4. **ARM7 step:** ARM7 executes up to `arm9_timestamp >> 1` (33 MHz ticks), servicing active ARM7
   DMA channels and ARM7 timers.
5. **Scheduled event dispatch:** Fires every due event in `Scheduler` (`Lcd`, `Spu`, `Wifi`,
   `Rtc`, `DisplayFifo`, `CartRomTransfer9/7`, `CartSpiTransfer9/7`, `SpiTransfer`, `Div`,
   `Sqrt`).
6. **Frame boundary:** At `VCOUNT = 192`, VBlank IRQs/DMAs fire, 3D vertex/polygon RAM swaps,
   display capture finishes, and hardware backends composite the frame; after `VCOUNT = 262`,
   `LCD_FINISH_FRAME` swaps front/back buffers and returns from `run_frame`.

## Subsystem interactions

| Pair | Where they meet | Who holds up whom / visibility |
|---|---|---|
| ARM9 and ARM7 | Main RAM, Shared WRAM (`WRAMCNT`), `IPCSYNC` / `IPCFIFO`, `EXMEMCNT` | `WRAMCNT` switches 32 KiB Shared WRAM ownership; `EXMEMCNT` arbitrates Slot-1 cartridge and Main RAM priority; `IPCSYNC`/`IPCFIFO` trigger remote IRQs |
| ARM9 and 3D Geometry (`Gpu3d`) | `0x0400_0400` GXFIFO + DMA9 mode `0x07` | Full GXFIFO stalls ARM9 execution until commands drain; `SwapBuffers` holds `Gpu3d` until VBlank line 192 swaps double-buffered Vertex/Polygon RAM |
| ARM9/ARM7 and VRAM / 2D Engines | `VRAMCNT_A..I` + `gpu::vram::Vram` | CPU/capture writes mark 512-byte dirty bits; `Vram` syncs dirty blocks into flat mirrors (`flat_abg`, `flat_texture`, etc.) before 2D scanlines or 3D frames read them |
| ARM9/ARM7 and Slot-1 Cartridge | `NdsCartSlot` (`EXMEMCNT` bit 11) | Only the CPU selected by `EXMEMCNT` bit 11 drives Slot-1 ROM/SPI transfers; ROM data readiness asserts level-sensitive DRQ for Slot-1 DMA and `IRQ_CART_XFER` |
| ARM7 and SPI / RTC / SPU | `SpiHost`, `Rtc`, `Spu` | Exclusively ARM7-accessible; ARM7 relays touchscreen, Blow Mic, firmware profile, RTC, and audio commands to ARM9 over IPC |
| Core and Vulkan / JIT | `HwGraphicsBackend`, `CpuJitBackend`, 1 KiB dirty pages | Core tracks 1 KiB code-page writes for JIT SMC invalidation and 512-byte VRAM dirty blocks for incremental Vulkan uploads; neither accelerator alters core state |

## What runs lazily and why nothing can observe it

- **Instruction prefetch pipelines:** Both CPUs avoid redundant pipeline fetches on taken branches
  and materialize `next_instr[0..2]` via `fill_pipeline` only when capturing a savestate.
- **VRAM flat mirrors:** Only 512-byte blocks written since the last sync are copied into the
  linear 2D/3D mirrors before rendering reads them.
- **3D software re-rasterization:** `SoftRenderer3d` skips re-rasterizing when neither geometry,
  render registers, nor texture VRAM changed since the previous frame.
- **JIT idle-loop skipping:** `dsemu-jit` detects side-effect-free halt/poll loops and fast-
  forwards cycles up to the current slice target without changing any register or memory write.

## Savestates

`crates/dsemu-core/src/state.rs` serializes 15 ordered versioned `forge-state` sections
(`ARM9`, `ARM7`, `BUS\0`, `SCHD`, `TIMR`, `IPC\0`, `MATH`, `WIFI`, `RTC\0`, `SPI\0`, `CART`,
`SPU\0`, `VRAM`, `GPU2`, `GX3D`), materializes CPU pipelines before saving, and rebuilds VRAM
mirrors, palette/OAM caches, DTCM/ITCM/PU tables, and JIT/Vulkan caches on load. See
[Savestates](savestates.md).
