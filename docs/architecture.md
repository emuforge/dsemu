# Architecture

`dsemu` separates the Nintendo DS hardware core from frontends and tooling, with explicit internal trait boundaries so ground-up performance optimizations, JIT backends, and hardware 3D renderers can be added without breaking lockstep accuracy.

## Workspace Layout

- `crates/dsemu-core`: Safe Rust (`#![forbid(unsafe_code)]`) Nintendo DS (NTR) emulator core.
- `apps/dsemu`: Standalone desktop application built on `forge-app` (dual-screen layouts, touchscreen pointer mapping, gamepad/keyboard input, savestates).
- `apps/dsemu-libretro`: Libretro core built on `forge-libretro`.
- `apps/dsemu-dev`: Developer CLI for lockstep comparison against melonDS, execution traces, frame dumps, and profiling.
- `apps/dsemu-lab`: Automated ROM sweep and compatibility runner built on `forge-sweep`.

## Core Ownership Model

`Nds` owns three sibling structs with no interior mutability (`RefCell`) and no raw pointers:

- `Arm9`: ARM946E-S CPU state, CP15, Protection Unit page maps, 32 KB ITCM, 16 KB DTCM, and cached per-4 KB page timing table.
- `Arm7`: ARM7TDMI CPU state.
- `Bus`: All shared and private RAMs (4 MB Main RAM, 32 KB Shared WRAM, 64 KB ARM7 WRAM), built-in ARM9/ARM7 FreeBIOS, waitstate tables, `Scheduler`, `Gpu`, `Spu`, `SpiHost`, `Rtc`, `NdsCartSlot`, `Timers`, `DmaChannel[8]`, `Ipc`, `MathUnit`, and `WifiStub`.

## Extension Boundaries

- **`ArmBus` and `CpuBackend` (`arm`):** Decouples CPU execution from bus and memory details so a future JIT backend can sit alongside the cycle-exact interpreter.
- **`Gpu3dRenderer` (`gpu::gpu3d_soft`):** Decouples the 3D Geometry Engine (`Gpu3d`) from rasterization so a future Vulkan 3D renderer can plug in cleanly.
- **`SpuBus` (`spu`):** Decouples SPU DMA reads and sound capture writes from concrete bus ownership.

## Dual-CPU Frame Loop

`Nds::run_frame` advances the system in slices of up to 64 master cycles (33.513982 MHz), tightened whenever a scheduled hardware event approaches within 8 cycles:

1. Step ARM9 (at 2x master clock, 67.027964 MHz), or ARM9 DMA / GXFIFO stall.
2. Sync ARM9 timers and run the 3D Geometry Engine up to ARM9's timestamp.
3. Catch ARM7 (and ARM7 DMA / timers) up to ARM9's timestamp.
4. Dispatch due scheduled events (`Lcd`, `Spu`, `Rtc`, `DisplayFifo`, Slot-1 ROM/SPI transfers, ARM7 SPI transfers, `Div`, `Sqrt`).
5. Repeat until `LCD_FINISH_FRAME` swaps the front and back framebuffers after scanline 262.
