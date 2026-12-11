# Architecture

`dsemu` separates the Nintendo DS hardware core from frontends and tooling behind clean internal trait boundaries.

## Workspace Layout

- `crates/dsemu-core`: Safe Rust (`#![forbid(unsafe_code)]`) Nintendo DS (NTR) emulator core.
- `crates/dsemu-jit`: Optional Cranelift ARM9/ARM7 block recompiler (`forge-jit-memory` W^X heap, 16 KB FastMem read/write LUTs with zero-cost SMC page protection, `CallConv::Tail` L1 block chaining, idle-loop skipping, and per-frame compile budgeting).
- `crates/dsemu-vulkan`: Lean uber-shader Vulkan 3D rasterizer, layered 2D/3D screen compositor, hi-res `DISPCAPCNT` capture tracker, layout/FXAA presenter, and Unix zero-copy `Screen::share` buffer ring (`ash`).
- `apps/dsemu`: Standalone desktop application built on `forge-app` (GPU-first Vulkan with CPU fallback, Automatic JIT/Interpreter CPU selection, Vertical/Horizontal/Hybrid/single layouts, touchscreen pointer mapping, gamepad/keyboard input, savestates).
- `apps/dsemu-libretro`: Libretro core built on `forge-libretro`.
- `apps/dsemu-dev`: Developer CLI for lockstep verification, frame dumps, and benchmarking.
- `apps/dsemu-lab`: Automated ROM sweep and determinism runner built on `forge-sweep`.

## Core Ownership Model

`Nds` owns three sibling structs with no interior mutability (`RefCell`) and no raw pointers:

- `Arm9`: ARM946E-S CPU state, CP15, 32 KB ITCM, 16 KB DTCM, and a unified 4 MB per-4 KB page timing and active-mode Protection Unit permission table.
- `Arm7`: ARM7TDMI CPU state and cached code waitstate row.
- `Bus`: All shared and private RAMs (4 MB Main RAM, 32 KB Shared WRAM, 64 KB ARM7 WRAM), built-in ARM9/ARM7 FreeBIOS, waitstate tables, `Scheduler`, `Gpu`, `Spu`, `SpiHost`, `Rtc`, `NdsCartSlot`, `Timers`, `DmaChannel[8]`, `Ipc`, `MathUnit`, and `WifiStub`.

## Internal Boundaries

- **`ArmBus`, `CpuBackend`, and `CpuJitBackend` (`arm`):** Decouples CPU execution from bus and memory details and allows optional native JIT backends (`dsemu-jit`) to plug into `Nds::run_frame_with_backends` while keeping `dsemu-core` `#![forbid(unsafe_code)]`.
- **`Gpu3dRenderer` (`gpu::gpu3d_soft`) and `HwGraphicsBackend` (`gpu::hw`):** Decouples the 3D Geometry Engine (`Gpu3d`) and per-scanline 2D engines (`Gpu2d`) from both the deterministic software rasterizer (`SoftRenderer3d`) and hardware backends (`dsemu-vulkan`).
- **`SpuBus` (`spu`):** Decouples SPU DMA reads and sound capture writes from concrete bus ownership.

## Dual-CPU Frame Loop

`Nds::run_frame` advances the system in slices of up to 64 master cycles (33.513982 MHz), tightened whenever a scheduled hardware event approaches within 8 cycles:

1. Step ARM9 (at 2x master clock, 67.027964 MHz), or ARM9 DMA / GXFIFO stall.
2. Sync ARM9 timers and run the 3D Geometry Engine up to ARM9's timestamp.
3. Catch ARM7 (and ARM7 DMA / timers) up to ARM9's timestamp.
4. Dispatch due scheduled events (`Lcd`, `Spu`, `Rtc`, `DisplayFifo`, Slot-1 ROM/SPI transfers, ARM7 SPI transfers, `Div`, `Sqrt`).
5. Repeat until `LCD_FINISH_FRAME` swaps the front and back framebuffers after scanline 262.
