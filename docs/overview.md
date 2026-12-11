# Nintendo DS games

dsemu plays games for the Nintendo DS in Rust, with built-in FreeBIOS and generated
SPI firmware so no proprietary BIOS or firmware files are required. [Status](status.md)
says what works today.

## Where it comes from

dsemu is a Rust port of [melonDS](https://github.com/melonDS-emu/melonDS) (GPL-3.0-or-later,
commit `068ef39083b4983819ee4ee25c748ff4be59f049`, Copyright 2016-2026 melonDS team) and uses
Gilead Kutnick's BSD-2-Clause FreeBIOS replacement. [The credits](../ATTRIBUTION.md) have the
full license breakdown and exclusions.

## What we added

- 100% safe Rust (`#![forbid(unsafe_code)]`) port of the standard Nintendo DS (NTR) core,
  with optimized single-threaded CPU, 2D, 3D, DMA, and SPU paths.
- GPU-first Vulkan 3D rasterizer and layered 2D/3D compositor (`dsemu-vulkan`) with 1x-8x
  internal resolution, FXAA, texture filtering, Hybrid screen layouts, and zero-copy
  Vulkan-to-OpenGL sharing, falling back automatically to CPU rendering when no GPU is available.
- Optional Cranelift ARM9/ARM7 block recompiler (`dsemu-jit`) with 16 KB FastMem lookup tables,
  tail-call L1 chaining, and idle-loop skipping, falling back automatically to the interpreter
  on unsupported targets such as WebAssembly.
- Pure-Rust FreeBIOS image generator (no external ARM cross-assembler required) and
  generated `dsemu` SPI firmware.
- Integration with emuforge's shared app, menu, savestate, libretro, and lab stack (`forge`).
