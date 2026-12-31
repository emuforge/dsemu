# Features

dsemu implements the
[base](https://github.com/emuforge/harness/blob/main/guides/commandments.md#the-base) shared by
emuforge emulators alongside Nintendo DS (NTR) hardware emulation. **State** is *done*,
*started*, *planned*, or *not for this console* with the reason.

## The base

| Feature | State |
|---|---|
| Standalone app, `--core`, libretro core, `forge-c` v0.7 library, and WebAssembly core | started: standalone, libretro + `forge-c` (`apps/dsemu-libretro`), and zero-import Wasm (`apps/dsemu-wasm`) with WebGPU/WebGL2 `DS3D` rendering are done; unified single-binary wrapping is planned |
| Game loading from command line and file picker (`.nds`, `.zip`) without BIOS or firmware dumps | done |
| Shared `forge-app` mini-frontend pause menu (16 languages matching OS locale, DPI-aware landscape/portrait layouts, savestate slot cards with thumbnails, controls, settings, reset, quit) | done |
| Window, fullscreen, aspect ratio, integer scaling, VSync, FPS display, screenshots | done |
| Dual-screen layouts (Vertical, Horizontal, Hybrid Top/Bottom, Top/Bottom only), screen gap, per-game rotation (`0`/`90`/`180`/`270` deg) and swap screens | done |
| Audio output and volume control (48 kHz stereo) | done |
| Hot-plugged gamepads, keyboard, and layout/rotation-aware touchscreen pointer | done |
| Standard button mapping, customizable in menu (including Blow Mic, Swap Screens, Lid close) | done |
| Console saves (EEPROM, Flash, FRAM, IR passthrough) | done |
| Ten savestate slots per game with thumbnails and `--state` boot | done |
| Settings persisted between runs and applied live where hardware allows | done ([Using dsemu](using.md#settings)) |
| Rewind and fast forward (via `forge-app`) | done |
| 3D picture options (1x..8x render scale, FXAA, nearest/bilinear/anisotropic 4x/16x) | done |
| CPU execution backend choice (`Automatic`, `JIT (Fast)`, `Interpreter (Exact)`) | done |
| Widescreen and disc drive speed | not for this console: fixed 256x192 dual LCDs and solid-state cartridges |
| Rumble (Slot-2 DS Rumble Pak) | planned |
| Streaming from a server | done: `dsemu-vulkan` hands a streaming host (`emuserver-session`) each frame through a 3-slot async Linux DMA-BUF ring (`forge-c` `show_dmabuf`), which it encodes without reading pixels back |

## The console's hardware

| Hardware | State |
|---|---|
| Standard Nintendo DS (NTR) `.nds` ROMs (direct or inside `.zip`) | done |
| ARM946E-S (67 MHz ARMv5TE + CP15 + ITCM/DTCM + PU) and ARM7TDMI (33 MHz ARMv4T) | done (safe interpreter + Cranelift JIT) |
| Built-in FreeBIOS (BSD-2-Clause) and generated SPI firmware (configurable language and color) | done |
| Dual 2D engines (A & B), VRAM banks A..I, display capture (`DISPCAPCNT`), `DISP_MMEM_FIFO` | done |
| 3D geometry engine (GXFIFO, matrix stacks, lighting, clipping), software rasterizer, Vulkan hardware renderer, and WebAssembly `DS3D` WebGPU/WebGL2 packet renderer | done |
| 16-channel SPU (PCM8, PCM16, IMA-ADPCM, PSG, Noise), 2 capture units, hardware mixer | done |
| Slot-1 retail cartridges: KEY1/KEY2, EEPROM (512 B..128 KiB), Flash (256 KiB..1 MiB), FRAM, IR | done |
| Real-time clock (Seiko S-35180A) with host local wall-clock seeding in standalone | done |
| Controls: D-pad, A/B/X/Y, L/R, Start/Select, touchscreen stylus, lid close, Blow Mic noise | done |
| Live host microphone audio capture | planned |
| Slot-1 NAND-save cartridges | planned |
| Slot-2 GBA cartridge bay (GBA ROM, Rumble Pak, Memory Expansion Pak) | planned |
| Local wireless / Nintendo Wi-Fi Connection | started: non-network register/power/8 us timer stub done; networking planned |
| Nintendo DSi (TWL) extensions | planned |

## Extras

[Extras](https://github.com/emuforge/harness/blob/main/guides/commandments.md#extras) are optional
crates outside `crates/` that plug in at the app layer. None are bundled yet; non-hardware SPU
interpolation modes from melonDS are intentionally excluded from `dsemu-core`.
