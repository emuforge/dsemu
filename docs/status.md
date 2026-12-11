# Status

What works today, and what does not. [Roadmap](../ROADMAP.md) says what comes next. What games do
on dsemu belongs in its compatibility database on emuforge.org, and never here.

## The console

| Subsystem | State | Notes |
|---|---|---|
| CPUs (ARM946E-S + ARM7TDMI) | working | Cycle-exact interpreter in `dsemu-core` (`#![forbid(unsafe_code)]`) plus optional `dsemu-jit` Cranelift block recompiler (`--cpu automatic`, `jit`, `interpreter`) with 16 KB FastMem LUTs, tail-call L1 chaining, and idle-loop skipping |
| Memory, Bus, IPC, Timers, DMA | working | Dual-CPU scheduler, waitstate tables, Main RAM DMA burst timings, IPC FIFOs |
| Built-in BIOS & SPI Firmware | working | Pure-Rust FreeBIOS generator (BSD-2-Clause, byte-identical to melonDS) + generated `dsemu` SPI firmware with configurable language/profile (`FirmwareProfile`) + direct boot |
| Slot-1 Cartridges & Saves | working | Retail ROM (KEY1/KEY2), EEPROM (512 B, 8 KB, 64 KB, 128 KB), Flash (256 KB-1 MB), IR wrapper; NAND saves not implemented |
| 2D Graphics (Engines A & B) | working | Software `GPU2D`, VRAM banks A-I with coherent flat mirrors, RGB18 palette and OAM sprite caches, display capture, blending, windows, mosaic |
| 3D Graphics (Geometry + Rasterizer) | working | Full `GPU3D` geometry engine, GXFIFO, matrix stack, lighting, clipping, `SoftRenderer3d` (CPU standard), and `dsemu-vulkan` uber-shader Vulkan renderer (1x-8x, FXAA, bilinear/anisotropic 4x/16x, hi-res `DISPCAPCNT` dual-screen 3D) |
| Audio (16-channel SPU) | working | PCM8, PCM16, IMA-ADPCM, PSG, Noise, 2 capture units, deterministic 48 kHz resampler |
| Input (Buttons + Touchscreen + Lid + Mic) | working | Full DS buttons, configurable lid switch (unbound by default), bindable Blow Mic (deterministic white noise on TSC channel `0x60`), bindable Swap Screens toggle, pointer-mapped bottom touchscreen across layouts and rotations |
| Savestates | working | Deterministic versioned `forge-state` snapshots verified with `dsemu-lab steady` |

## The app and tools

- `apps/dsemu`: standalone `forge-app` desktop frontend with GPU-first Vulkan rendering (automatic
  GPU selection with zero-copy Vulkan-to-OpenGL sharing and CPU software fallback), automatic
  CPU selection (Cranelift JIT on native hosts with interpreter fallback on WebAssembly), Vertical,
  Horizontal, Hybrid Top, Hybrid Bottom, and single-screen layouts, per-game screen rotation
  (`0°`/`90° CW`/`180°`/`270° CW`) and screen swap (menu toggle + bindable hotkey), configurable
  screen gap, 1x-8x render scale, FXAA, nearest/bilinear/anisotropic texture filtering, rotated and
  scaled multi-rect touchscreen mapping, bindable Blow Mic noise input, host local wall-clock RTC
  seeding, DS firmware system language and favorite color settings, savestates, battery save
  persistence, controls menu, and Linux desktop metadata (`packaging/linux/`).
- `apps/dsemu-libretro`: libretro core via `forge-libretro`, verified with `forge-libretro-check`.
- `apps/dsemu-wasm`: WebAssembly core via `forge-wasm` (`wasm32-unknown-unknown`, zero-import ABI,
  automatic interpreter fallback).
- `apps/dsemu-dev`: headless developer CLI (`run` for lockstep state/framebuffer hashes and PPM
  dumps, `bench`, `vk-bench`, `vk-compare`, `jit-compare`, `jit-bench`, and `state-bench`).
- `apps/dsemu-lab`: `forge-sweep` compatibility and determinism lab using lowercase SHA-1 of the
  complete `.nds` ROM file (`identify`, `steady`, `sweep`).

## Verification

- Verified frame-by-frame against the pinned headless melonDS reference build (`068ef39`,
  interpreter + single-threaded `SoftRenderer`, deterministic RTC `2000-01-01 00:00:00`) for
  cycle-exact CPU timestamps, 4 MB Main RAM hashes, and top/bottom framebuffers.
- Every optimization pass is checked for 100% bit-exact parity across 600-frame runs, plus
  determinism and savestate round-trip verification via `dsemu-lab steady` and
  `forge-libretro-check`.

## Commandments not kept yet

[What every core has to have](https://github.com/emuforge/harness/blob/main/guides/commandments.md),
and what is missing here. Take a row out when a test shows that it is kept.

| | Missing |
|---|---|
| 3 (wrapping) | C API (`forge-c`) not built yet |
| 6 (compatibility database) | Library sweep and publication to `dsemu-compatibility` not run yet |
| 9 (releases) | Waiting on first Nightly CI release run after push to `main` |

## Known gaps and guesses

- No real Nintendo DS hardware with a flashcart or debug interface is available to the developer;
  verification rests on lockstep comparison against the pinned melonDS build, unit tests, and
  GBATEK documentation.
- Microphone input supports a bindable Blow Mic deterministic white noise button; real host audio
  capture is not implemented.
- Wi-Fi (`0x04800000..0x04810000`) implements non-network register/power-state and 8 us timer
  behavior for boot parity; wireless networking is not implemented.
- DSi (TWL) extensions, Slot-2 GBA cartridges, and Slot-1 NAND-save cartridges are not implemented.
