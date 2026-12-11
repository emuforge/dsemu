# Performance

`dsemu` runs the full dual-CPU Nintendo DS NTR hardware (67 MHz ARM946E-S + 33 MHz ARM7TDMI
interpreters, dual 2D engines, 3D geometry engine, software 3D rasterizer, and 16-channel SPU)
in 100% safe Rust (`#![forbid(unsafe_code)]`) at roughly 7x to 10x real-time speed on a single
CPU core.

## Measured benchmarks

All measurements below ran the standard release build (`cargo build --release -p dsemu-dev`,
`lto = "thin"`, `codegen-units = 4`) for 600 emulated frames (10.03 seconds of console time at
59.8261 Hz) from direct boot, single-threaded, with software 2D/3D rendering and 48 kHz SPU output,
timed with `perf stat -e cycles:u,instructions:u` on the same Linux x86_64 host.

### Current build (`857c8d8`) vs. initial port baseline (`31f1547`)

Every optimization commit was checked for 100% bit-for-bit identical output across all 600 frames
(ARM9/ARM7 PCs, cycle timestamps, 4 MB Main RAM, top/bottom framebuffers, audio samples, and
savestate round-trips, plus 300-frame parity on *Chrono Trigger* and *The Legend of Zelda: Phantom
Hourglass* and `dsemu-lab steady` determinism checks).

| Game | Workload | Baseline (`31f1547`) | Current (`857c8d8`) | Speedup | Real-time | `cycles:u` delta | `instructions:u` delta |
|---|---|---|---|---|---|---|---|
| Castlevania: Dawn of Sorrow (USA) | 2D + save probing | 318.2 fps | 595.6 fps | 1.87x | 9.96x | -47.3% | -48.7% |
| New Super Mario Bros. (USA, Australia) | 2D + 3D title & menus | 295.8 fps | 587.5 fps | 1.99x | 9.82x | -50.0% | -51.8% |
| Mario Kart DS (USA, Australia) | 3D models, lighting, shading | 266.4 fps | 553.1 fps | 2.08x | 9.25x | -52.5% | -54.2% |
| Super Mario 64 DS (USA) | Heavy early-gen 3D (AA enabled) | 197.1 fps | 411.4 fps | 2.09x | 6.88x | -53.0% | -54.6% |

### Standalone desktop app CPU use

Running the full standalone desktop app (`apps/dsemu`, Mesa Intel Arc A750 OpenGL 4.6 under
`xvfb-run --volume 0 --frames 600`) on *New Super Mario Bros.* for 600 real-time frames (10.07 s
wall time, 0 late frames, 0 audio underruns):

| Build | User CPU | System CPU | Total CPU (% of 1 core at 60 fps) |
|---|---|---|---|
| Baseline (`31f1547`) | 2.76 s | 0.13 s | 28.7% |
| Round 1 (`1f1e2c3`) | 1.86 s | 0.12 s | 19.7% (-32.6% user CPU) |
| Current (`857c8d8`) | 1.57 s | 0.13 s | 16.9% (-43.1% user CPU) |

## What made the CPU paths faster

1. **Compact memory tables and bus fast paths:** unified ARM9 4 KB page timings and active-mode PU
   Read/Write/Exec permission bits into a single 4 MB table (freeing 6 MB of heap tables and shrinking
   bus timing lookup tables), inlined power-of-two Main RAM, WRAM, and ARM7 BIOS code-fetch fast
   paths with cold out-of-line I/O/VRAM slow paths, and contiguous burst memory loops for aligned
   `LDM`/`STM`/`PUSH`/`POP` transfers in DTCM, Main RAM, and ARM7 WRAM.
2. **Low-overhead ARM9 and ARM7 interpreter loops:** static 4096-entry ARM and 1024-entry Thumb
   dispatch tables with const-generic handlers, a single-byte `cpu_event_mask` collapsing per-step
   IRQ, halt, and target-reschedule checks into one cold branch, lazy instruction pipeline
   materialization (removing double-fetches on every taken branch while preserving exact savestates),
   a separate `thumb` mode flag breaking `CPSR` store-to-load stalls, branchless ARM9 cache-line
   fetch cycle calculation, and a compact L1I-resident 3-bit `top3` fast path for `B`/`BL`,
   pre-indexed `LDR`/`STR` immediate, and hot immediate ALU ops.
3. **2D scanline, palette, and sprite caches:** bank-level `dirty_any` fast-skip and contiguous
   dirty-run coalescing in `Vram::sync_flat`, pre-converted RGB18 standard and extended palette
   caches, SWAR branchless all-8-opaque tile fast paths in `draw_bg_text`, cached active-OAM sprite
   lists (`oam_gen`), lazy per-scanline OBJ/window clearing, hoisted blend-mode compositing,
   SWAR 6-bit-to-8-bit RGBA expansion, and zero-copy 3D scanline reads and screen blitting.
4. **3D software rasterizer optimizations:** `y_top`-bucketed sorted active polygon lists preserving
   exact ascending submission order, const reciprocal LUTs eliminating setup divisions on on-screen
   edges and spans, deferred perspective division until after depth test passes on Z-buffered spans,
   precomputed linear Z interpolation, hoisted per-polygon texture/blend parameters, const-generic
   per-format fast modulate spans with a flat-white `(63,63,63)` modulation shortcut, and SWAR 3D
   alpha blending.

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
