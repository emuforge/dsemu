# Roadmap

Where dsemu is going. `docs/status.md` says where it is today.

- **Core:** Standard Nintendo DS (NTR) hardware is running in safe Rust (`#![forbid(unsafe_code)]`) with built-in FreeBIOS, generated SPI firmware with configurable language and profile, software 2D/3D, 16-channel SPU, Slot-1 retail cartridges/saves, deterministic Blow Mic noise, RTC with host local-time seeding in standalone, deterministic savestates, standalone desktop app, libretro core, dev CLI, and lab runner.
- **Hardware GPU & JIT:** GPU-first Vulkan 3D renderer and layered 2D/3D compositor (`dsemu-vulkan`, 1x-8x scale, FXAA, bilinear/anisotropic filtering, Hybrid layouts, `0°`/`90°`/`180°`/`270°` screen rotation, quick swap screens, zero-copy Unix sharing, automatic software fallback) and optional Cranelift ARM9/ARM7 recompiler (`dsemu-jit`, 16 KB FastMem LUTs, tail-call L1 chaining, automatic interpreter fallback).
- **Next:** Release packaging and CI pre-releases (Linux, macOS, Windows, Android), initial compatibility database sweep and publication, app playtesting, and remaining core wrappers (WebAssembly, C API).
- **Post-1.0:** Gamepad stylus mode, Slot-2 GBA cartridge / Rumble Pak / Memory Expansion Pak mounts, Slot-1 NAND-save cartridges, optional `forge` extras (Action Replay cheats, SPU interpolation/DAC options), DSi (TWL) mode, local Wi-Fi / WFC networking, live host microphone capture, and dual OS windows.

It is complete when it keeps all of
[the commandments](https://github.com/emuforge/harness/blob/main/guides/commandments.md).
`docs/status.md` lists those it does not keep yet.
