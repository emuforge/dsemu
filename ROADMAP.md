# Roadmap

Where dsemu is going. `docs/status.md` says where it is today.

- **Core:** Standard Nintendo DS (NTR) hardware is running in safe Rust (`#![forbid(unsafe_code)]`) with built-in FreeBIOS, generated SPI firmware, software 2D/3D, 16-channel SPU, Slot-1 retail cartridges/saves, deterministic savestates, standalone desktop app, libretro core, dev CLI, and lab runner.
- **Hardware GPU & JIT:** GPU-first Vulkan 3D renderer and layered 2D/3D compositor (`dsemu-vulkan`, 1x-8x scale, FXAA, bilinear/anisotropic filtering, Hybrid layouts, zero-copy Unix sharing, automatic software fallback) and optional Cranelift ARM9/ARM7 recompiler (`dsemu-jit`, 16 KB FastMem LUTs, tail-call L1 chaining, automatic interpreter fallback).
- **Next:** Release packaging and CI pre-releases, initial compatibility database sweeps, app playtesting, and remaining core wrappers.

It is complete when it keeps all of
[the commandments](https://github.com/emuforge/harness/blob/main/guides/commandments.md).
`docs/status.md` lists those it does not keep yet.
