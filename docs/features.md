# Features

dsemu has the
[base](https://github.com/emuforge/harness/blob/main/guides/commandments.md#the-base)
that every emuforge core has, and emulates the Nintendo DS's hardware. **State** is
*done*, *planned*, or *not for this console* with the reason.

## The base

| Feature | State |
|---|---|
| One binary with standard wrapping: standalone, `--core`, and libretro | done (C API planned) |
| A game from its file on the command line (`.nds`, `.zip`), and the base's options | done |
| The menu overlay, from forge: pause, savestates, controls, settings, reset and quit | done |
| Window and fullscreen, aspect ratio, integer scaling, VSync, frame rate on screen, screenshots | done |
| Sound and volume (48 kHz stereo) | done |
| Gamepads on every port, plugged in at any time, and the keyboard | done |
| Standard button mapping, with every control able to be mapped again | done |
| The console's own saves (EEPROM, Flash, FRAM) | done |
| Ten savestate slots for each game, with pictures, and starting from a state | done |
| Settings kept between runs, and changed while a game runs (screen layout, screen gap) | done |
| Rewind and fast forward, from forge | done |
| 3D picture options (render scale, antialiasing, anisotropic filtering) | planned (with future Vulkan 3D renderer) |
| Widescreen | not for this console (fixed 256x192 dual LCDs) |
| Rumble | planned (optional Slot-2 Rumble Pak) |
| Disc/disk drive speed | not for this console (solid-state cartridges) |
| CPU execution backend choice (`--cpu`) | planned (interpreter done; JIT planned) |

## The console's hardware

| Hardware | State |
|---|---|
| Standard Nintendo DS ROMs (`.nds`, `.zip`) | done |
| ARM946E-S (67 MHz ARMv5TE + CP15 + ITCM/DTCM) and ARM7TDMI (33 MHz ARMv4T) | done |
| Built-in FreeBIOS (BSD-2-Clause) and generated SPI firmware with direct boot | done |
| Dual 2D engines (A and B), VRAM banking (banks A-I), display capture, and compositor | done |
| 3D geometry engine, GXFIFO, matrix stack, lighting, and software rasterizer | done |
| 16-channel SPU (PCM8, PCM16, IMA-ADPCM, PSG, Noise), sound capture, and hardware mixer | done |
| Slot-1 retail cartridges: EEPROM (512 B, 8 KB, 64 KB, 128 KB), Flash (256 KB-1 MB), FRAM, IR | done |
| Slot-1 NAND-save cartridges | planned (deferred pending independent verification) |
| Controls: D-pad, A/B/X/Y, L/R, Start/Select, touchscreen stylus, lid close | done |
| Real-time clock (RTC) | done |
| Microphone input | stubbed silent (`0x800`; capture omitted) |
| Slot-2 GBA cartridge bay | planned (deferred; will use MPL-2.0 Flash implementation) |
| Local wireless / Nintendo Wi-Fi Connection | non-network register/timer stub done; networking deferred |
| Nintendo DSi (TWL) extensions | planned (deferred) |

## Extras

Everything else is an
[extra](https://github.com/emuforge/harness/blob/main/guides/commandments.md#extras):
an optional crate that plugs in. There are none yet. Non-hardware audio interpolation
modes from melonDS are intentionally excluded from the core.
