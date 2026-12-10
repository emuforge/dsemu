# Status

What works today, and what does not. [Roadmap](../ROADMAP.md) says what comes next. What games do
on dsemu belongs in its compatibility database on emuforge.org, and never here.

## The console

| Subsystem | State | Notes |
|---|---|---|
| CPUs (ARM946E-S + ARM7TDMI) | not started | Planned interpreter port from melonDS (`068ef39`) |
| Memory, Bus, IPC, Timers, DMA | not started | Dual-CPU scheduler and memory maps |
| Built-in BIOS & SPI Firmware | not started | Pure-Rust FreeBIOS generator (BSD-2-Clause) + generated SPI firmware |
| Slot-1 Cartridges & Saves | not started | Retail ROM + EEPROM/Flash/FRAM; NAND carts deferred |
| 2D Graphics (Engines A & B) | not started | Software `GPU2D_Soft` + VRAM banks A-I + display capture |
| 3D Graphics (Geometry + Rasterizer) | not started | Software `GPU3D_Soft` behind renderer trait; Vulkan planned later |
| Audio (16-channel SPU) | not started | Hardware output only (no non-hardware interpolation extras) |
| Input (Buttons + Touchscreen + Lid) | not started | Pointer-mapped touchscreen; microphone stubbed silent |
| Savestates | not started | Deterministic `forge-state` versioned snapshots |

## The app

None of the applications (`apps/dsemu`, `apps/dsemu-libretro`, `apps/dsemu-dev`, `apps/dsemu-lab`)
are wired up yet. A WebAssembly target (`apps/dsemu-wasm`) is intentionally omitted for now.

## Commandments not kept yet

[What every core has to have](https://github.com/emuforge/harness/blob/main/guides/commandments.md),
and what is missing here. Take a row out when a test shows that it is kept.

| | Missing |
|---|---|
| 1 to 9 | emulator core, app, libretro, lab, tests, and lockstep verification not built yet |

## Known gaps and guesses

- No real Nintendo DS hardware with a flashcart or debug interface is available to the developer;
  verification rests on lockstep comparison against the pinned melonDS build, public hardware test
  ROMs, and GBATEK documentation.
