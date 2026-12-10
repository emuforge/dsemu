# Performance

`dsemu` runs the full dual-CPU Nintendo DS NTR hardware (67 MHz ARM946E-S + 33 MHz ARM7TDMI
interpreters, dual 2D engines, 3D geometry engine, software 3D rasterizer, and 16-channel SPU)
in 100% safe Rust (`#![forbid(unsafe_code)]`) at well over 3x to 5x real-time speed on a single
CPU core.

## Measured benchmarks

All measurements below ran the standard release build (`cargo build --release -p dsemu-dev`,
`lto = "thin"`, `codegen-units = 4`) for 600 emulated frames (10.03 seconds of console time at
59.8261 Hz) from direct boot, single-threaded, with software 2D/3D rendering and 48 kHz SPU output:

| Game | Workload | `dsemu-dev bench` (600 frames) | Speed | Real-time factor |
|---|---|---|---|---|
| Castlevania: Dawn of Sorrow (USA) | 2D + save probing | 1.882 s | 318.9 fps | 5.33x |
| New Super Mario Bros. (USA, Australia) | 2D + 3D title & menus | 2.013 s | 298.1 fps | 4.98x |
| Mario Kart DS (USA, Australia) | 3D models, lighting, shading | 2.302 s | 260.6 fps | 4.36x |
| Super Mario 64 DS (USA) | Heavy early-gen 3D | 3.095 s | 193.9 fps | 3.24x |

On the standalone desktop app (`apps/dsemu`, Mesa Intel Arc A750 OpenGL 4.6 under `xvfb-run`),
running *New Super Mario Bros.* for 600 frames completed in 10.09 s with 0 late frames and 0
audio underruns.

For comparison, the headless C++ melonDS reference harness (commit `068ef39`, interpreter +
single-threaded `SoftRenderer`, `-O2`, which also computes per-frame Main RAM and framebuffer
FNV-1a hashes) ran the same 600-frame workloads in 3.873 s (154.9 fps), 3.857 s (155.6 fps),
4.080 s (147.1 fps), and 4.833 s (124.1 fps) respectively.

## Reproducing benchmarks

```sh
cargo build --release -p dsemu-dev
unzip -p "path/to/game.zip" | target/release/dsemu-dev bench - 600
```

## Future performance work

`dsemu-core` already isolates its major hot loops behind clean internal boundaries (`ArmBus`,
`CpuBackend`, `Gpu3dRenderer`, `SpuBus`) so future ground-up extensions can plug in without
changing the deterministic standard build:

- **Vulkan 3D renderer:** a ground-up `Gpu3dRenderer` backend for upscaled rendering and lower
  CPU rasterization cost.
- **CPU JIT backend:** a ground-up `CpuBackend` dynamic recompiler for ARM9/ARM7 hot blocks while
  keeping the cycle-exact interpreter as the deterministic standard.
- **Interpreter and rasterizer micro-optimizations:** instruction dispatch table tuning and
  span-level SIMD/vectorized inner loops verified against the melonDS lockstep suite.
