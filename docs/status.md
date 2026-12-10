# Status

What works today, and what does not. [Roadmap](../ROADMAP.md) says what comes next. What games do
on dsemu belongs in its compatibility database on emuforge.org, and never here.

## The console

| Subsystem | State | Notes |
|---|---|---|
| CPUs (ARM946E-S + ARM7TDMI) | working | Cycle-exact interpreter port from melonDS (`068ef39`), `#![forbid(unsafe_code)]` |
| Memory, Bus, IPC, Timers, DMA | working | Dual-CPU scheduler, waitstate tables, Main RAM DMA burst timings, IPC FIFOs |
| Built-in BIOS & SPI Firmware | working | Pure-Rust FreeBIOS generator (BSD-2-Clause, byte-identical to melonDS) + generated SPI firmware + direct boot |
| Slot-1 Cartridges & Saves | working | Retail ROM (KEY1/KEY2), EEPROM (512 B, 8 KB, 64 KB, 128 KB), Flash (256 KB-1 MB), IR wrapper; NAND carts deferred |
| 2D Graphics (Engines A & B) | working | Software `GPU2D`, VRAM banks A-I with coherent flat mirrors, display capture, blending, windows, mosaic |
| 3D Graphics (Geometry + Rasterizer) | working | Full `GPU3D` geometry engine, GXFIFO, matrix stack, lighting, clipping, and `SoftRenderer3d` behind `Gpu3dRenderer` trait |
| Audio (16-channel SPU) | working | PCM8, PCM16, IMA-ADPCM, PSG, Noise, 2 capture units, deterministic 48 kHz resampler |
| Input (Buttons + Touchscreen + Lid) | working | Full DS buttons, lid switch, pointer-mapped bottom touchscreen; microphone is a silent stub (`0x800`) |
| Savestates | working | Deterministic versioned `forge-state` snapshots verified with `dsemu-lab steady` |

## The app and tools

- `apps/dsemu`: standalone `forge-app` desktop frontend with vertical/horizontal/single-screen
  layouts, configurable screen gap, mouse-to-touchscreen mapping, savestates, battery save
  persistence, controls menu, and Linux desktop metadata (`packaging/linux/`).
- `apps/dsemu-libretro`: libretro core via `forge-libretro`, verified with `forge-libretro-check`.
- `apps/dsemu-dev`: headless developer CLI (`run` for lockstep state/framebuffer hashes and PPM
  dumps, `bench` for FPS profiling).
- `apps/dsemu-lab`: `forge-sweep` compatibility lab using lowercase SHA-1 of the complete `.nds`
  ROM file (`identify`, `steady`, `sweep`).
- `apps/dsemu-wasm`: intentionally omitted for now.

## Lockstep verification

Compared frame-by-frame against the pinned headless melonDS reference build (`068ef39`,
interpreter + single-threaded `SoftRenderer`, deterministic RTC `2000-01-01 00:00:00`):

- 600/600 single-cycle (`ARM9Timestamp`, `ARM7Timestamp`, `PC`), 4 MB Main RAM, and top/bottom
  framebuffer exact matches on *New Super Mario Bros.* and *Mario Kart DS*.
- 300/300 exact framebuffer matches on *Super Mario 64 DS* (300/300 state), *Chrono Trigger*
  (300/300 state), *The Legend of Zelda: Phantom Hourglass* (300/300 state), and *Castlevania:
  Dawn of Sorrow* (298/300 Main RAM, 300/300 framebuffers).

## Commandments not kept yet

[What every core has to have](https://github.com/emuforge/harness/blob/main/guides/commandments.md),
and what is missing here. Take a row out when a test shows that it is kept.

| | Missing |
|---|---|
| 3 (wrapping) | C API (`forge-c`) and WebAssembly (`apps/dsemu-wasm`) are not built yet |
| 6 (compatibility database) | Full library sweep and publication to `dsemu-compatibility` not run yet |
| 9 (releases) | Release packaging scripts and CI workflows not enabled yet |

## Known gaps and guesses

- No real Nintendo DS hardware with a flashcart or debug interface is available to the developer;
  verification rests on lockstep comparison against the pinned melonDS build, unit tests, and
  GBATEK documentation.
- Microphone input returns centered silence (`0x800`); real audio capture is not implemented.
- Wi-Fi (`0x04800000..0x04810000`) implements non-network register/power-state and 8 us timer
  behavior for boot parity; wireless networking / local multiplayer is deferred.
- DSi (TWL) extensions, Slot-2 GBA cartridges, and Slot-1 NAND-save cartridges are deferred.
