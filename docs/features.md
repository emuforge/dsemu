# Features

dsemu has the
[base](https://github.com/emuforge/harness/blob/main/guides/commandments.md#the-base)
that every emuforge core has, and emulates the Nintendo DS's hardware. **State** is
*done*, *planned*, or *not for this console* with the reason.

## The base

| Feature | State |
|---|---|
| One binary with standard wrapping: standalone, `--core`, libretro, and WebAssembly (`dsemu-wasm`) | done (C API planned) |
| A game from its file on the command line (`.nds`, `.zip`), and the base's options | done |
| The menu overlay, from forge: pause, savestates, controls, settings, reset and quit | done |
| Window and fullscreen, aspect ratio, integer scaling, VSync, frame rate on screen, screenshots | done |
| Sound and volume (48 kHz stereo) | done |
| Gamepads on every port, plugged in at any time, and the keyboard | done |
| Standard button mapping, with every control able to be mapped again | done |
| The console's own saves (EEPROM, Flash, FRAM) | done |
| Ten savestate slots for each game, with pictures, and starting from a state | done |
| Settings kept between runs, and changed while a game runs (screen layout including Hybrid Top/Bottom, per-game screen rotation `0°`/`90°`/`180°`/`270°` and swap screens, screen gap, render scale, FXAA, texture filtering, DS firmware language and favorite color, GPU, CPU backend) | done |
| Rewind and fast forward, from forge | done |
| 3D picture options (render scale 1x-8x, FXAA, nearest/bilinear/anisotropic 4x/16x) | done |
| Widescreen | not for this console (fixed 256x192 dual LCDs) |
| Rumble | planned |
| Disc/disk drive speed | not for this console (solid-state cartridges) |
| CPU execution backend choice (`--cpu`: Automatic, JIT, Interpreter) | done |

## The console's hardware

| Hardware | State |
|---|---|
| Standard Nintendo DS ROMs (`.nds`, `.zip`) | done |
| ARM946E-S (67 MHz ARMv5TE + CP15 + ITCM/DTCM) and ARM7TDMI (33 MHz ARMv4T) | done |
| Built-in FreeBIOS (BSD-2-Clause) and generated SPI firmware with direct boot | done |
| Dual 2D engines (A and B), VRAM banking (banks A-I), display capture, and compositor | done |
| 3D geometry engine, GXFIFO, matrix stack, lighting, software rasterizer, and Vulkan hardware renderer | done |
| 16-channel SPU (PCM8, PCM16, IMA-ADPCM, PSG, Noise), sound capture, and hardware mixer | done |
| Slot-1 retail cartridges: EEPROM (512 B, 8 KB, 64 KB, 128 KB), Flash (256 KB-1 MB), FRAM, IR | done |
| Slot-1 NAND-save cartridges | planned |
| Controls: D-pad, A/B/X/Y, L/R, Start/Select, touchscreen stylus, lid close, Blow Mic noise, quick Swap Screens | done |
| Real-time clock (RTC) with host local wall-clock seeding in standalone | done |
| Microphone input | Blow Mic (deterministic noise) done; real host mic planned |
| Slot-2 GBA cartridge bay | planned |
| Local wireless / Nintendo Wi-Fi Connection | non-network register/timer stub done |
| Nintendo DSi (TWL) extensions | planned |

## Extras

Everything else is an
[extra](https://github.com/emuforge/harness/blob/main/guides/commandments.md#extras):
an optional crate that plugs in. There are none yet. Non-hardware audio interpolation
modes from melonDS are intentionally excluded from the core.
