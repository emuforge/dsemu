# Performance

`dsemu` runs the full dual-CPU Nintendo DS NTR hardware (67 MHz ARM946E-S + 33 MHz ARM7TDMI
interpreters, dual 2D engines, 3D geometry engine, software 3D rasterizer, and 16-channel SPU)
in 100% safe Rust (`#![forbid(unsafe_code)]`) at roughly 6x to 9x real-time speed on a single
CPU core.

## Measured benchmarks

All measurements below ran the standard release build (`cargo build --release -p dsemu-dev`,
`lto = "thin"`, `codegen-units = 4`) for 600 emulated frames (10.03 seconds of console time at
59.8261 Hz) from direct boot, single-threaded, with software 2D/3D rendering and 48 kHz SPU output,
timed with `perf stat -e cycles:u,instructions:u` on the same Linux x86_64 host.

### Current build vs. initial port baseline (`31f1547`)

Every optimization round was checked for 100% bit-for-bit identical output across all 600 frames
(ARM9/ARM7 PCs, cycle timestamps, 4 MB Main RAM, top/bottom framebuffers, audio samples, and
savestate round-trips).

| Game | Workload | Baseline (`31f1547`) | Current | Speedup | Real-time | `cycles:u` delta | `instructions:u` delta |
|---|---|---|---|---|---|---|---|
| Castlevania: Dawn of Sorrow (USA) | 2D + save probing | 318.2 fps | 544.5 fps | 1.71x | 9.10x | -42.1% | -42.1% |
| New Super Mario Bros. (USA, Australia) | 2D + 3D title & menus | 295.8 fps | 484.8 fps | 1.64x | 8.10x | -39.5% | -39.1% |
| Mario Kart DS (USA, Australia) | 3D models, lighting, shading | 266.4 fps | 466.9 fps | 1.75x | 7.80x | -43.6% | -42.7% |
| Super Mario 64 DS (USA) | Heavy early-gen 3D (AA enabled) | 197.1 fps | 368.2 fps | 1.87x | 6.15x | -47.4% | -46.2% |

### Standalone desktop app CPU use

Running the full standalone desktop app (`apps/dsemu`, Mesa Intel Arc A750 OpenGL 4.6 under
`xvfb-run --volume 0 --frames 600`) on *New Super Mario Bros.* for 600 real-time frames (10.07 s
wall time, 0 late frames, 0 audio underruns):

| Build | User CPU | System CPU | Total CPU (% of 1 core at 60 fps) |
|---|---|---|---|
| Baseline (`31f1547`) | 2.76 s | 0.13 s | 28.7% |
| Current | 1.86 s | 0.12 s | 19.7% (-32.6% user CPU) |

## What made the CPU paths faster

1. **Bus and timing fast paths:** inlined power-of-two Main RAM and WRAM (Shared WRAM + ARM7 WRAM)
   accesses with cold out-of-line I/O/VRAM slow paths, fixed-size `Box<[T; N]>` PU/timing tables
   for bounds-check elision, cached ARM7 code waitstates, 4-page chunked `Arm9::update_region_timings`,
   and bit-scan (`trailing_zeros`) block load/store (`LDM`/`STM`/`PUSH`/`POP`).
2. **Static ARM/Thumb decode and specialized handlers:** compile-time 4096-entry ARM and 1024-entry
   Thumb dispatch tables with const-generic ALU and word/byte/halfword load/store handlers, plus
   branchless CPSR flag packing.
3. **2D scanline and VRAM sync optimizations:** bank-level `dirty_any` fast-skip and contiguous
   dirty-run coalescing in `Vram::sync_flat`, 8-pixel tile-at-a-time text BG rendering with zero-tile
   skipping, hoisted 2D blend-mode compositing, SWAR 6-bit-to-8-bit RGBA expansion, and zero-copy
   3D scanline reads and vertical screen blitting.
4. **3D software rasterizer optimizations:** compact L1-resident polygon Y-bounds table, deferred
   perspective division until after depth test passes on Z-buffered spans, precomputed Z-step
   interpolation, hoisted per-polygon texture/blend parameters, const-generic per-format fast
   modulate spans (including interior pixels when AA is enabled), and SWAR 3D alpha blending.

## Reproducing benchmarks

```sh
cargo build --release -p dsemu-dev
unzip -p "path/to/game.zip" | perf stat -e cycles:u,instructions:u target/release/dsemu-dev bench - 600
```

## Future performance work

`dsemu-core` isolates its major hot loops behind clean internal boundaries (`ArmBus`,
`CpuBackend`, `Gpu3dRenderer`, `SpuBus`) so future ground-up extensions can plug in without
changing the deterministic standard build:

- **Vulkan 3D renderer:** a ground-up `Gpu3dRenderer` backend for upscaled rendering and lower
  CPU rasterization cost.
- **CPU JIT backend:** a ground-up `CpuBackend` dynamic recompiler for ARM9/ARM7 hot blocks while
  keeping the cycle-exact interpreter as the deterministic standard.
