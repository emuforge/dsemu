# Releases

Versioned release notes for dsemu. Live per-game compatibility results are tracked in the
[compatibility database](https://emuforge.org/emulators/dsemu/compatibility/), never here.

## 0.1.3

Hardware-accelerated WebAssembly 3D rendering (`DS3D` over WebGPU and WebGL2), a 3-slot async Linux
DMA-BUF ring for `emuserver` streaming, zero-copy/staged presentation on Android and macOS, Android
performance hints, and the shared `forge` (`33bd5a5`) mini-frontend pause menu and WebAssembly
worker runtime.

- **WebAssembly `DS3D` WebGPU/WebGL2 renderer:** added `dsemu-gpu-packet` and `dsemu-gpu.mjs` so
  `dsemu-wasm` emits compact `DS3D` GPU command packets rendered in browsers via WebGPU or WebGL2
  (supporting 1x to 8x render scale, texture filtering, FXAA, and all dual-screen layouts) with
  automatic CPU software fallback.
- **3-slot async Linux DMA-BUF ring:** upgraded `dsemu-vulkan` and `dsemu` Linux DMA-BUF export to
  a 3-slot asynchronous ring so `emuserver` encodes frames directly from GPU memory without stalls
  or readback.
- **Android and macOS presentation and performance:** added zero-copy/staged picture sharing
  (`forge-gpu-picture`) on Android and macOS and Android ADPF performance hints.
- **Shared mini-frontend pause menu (`forge` `33bd5a5`):** standalone builds now use `forge-app`'s
  shared in-game pause menu localized in 16 languages (matching the OS locale automatically) with
  DPI-aware landscape and portrait layouts, savestate slot cards with thumbnails, and mouse,
  keyboard, gamepad, and touch navigation, while preserving cross-platform `forge-state` / `EMUFORG`
  savestate compatibility.
- **WebAssembly runtime and `wasmemu` publishing:** bundled `forge`'s shared `emuforge-worker.mjs`
  runtime alongside the `wasmemu-ui.wasm` overlay and automated `wasmemu` channel publishing
  (`stable` and `nightly` at `wasmemu.emuforge.org`).
- **Build checks and documentation:** added `bins` verification to `tools/check.sh`, fixed
  `dsemu-dev --help` exit behavior and usage text, updated `forge-c` ABI (`0.7`) references, and
  expanded documentation covering standalone, the emuforge frontend, emuserver, and wasmemu.

## 0.1.2

The same emulation as 0.1.1. A game streamed from an emuforge server is encoded where the GPU drew it.

- **Streaming from a server:** where emuserver streams the game, each frame goes to the GPU's video encoder
  where it was drawn, as a Linux dmabuf, and is not read back. The app's own window is as before.
- **For front ends:** core interface 0.4 (`Screen::accepts_dmabuf` and `show_dmabuf`).

## 0.1.1

The same emulation as 0.1.0, with the newer shared app and core interface from `forge`.

- **On a touch screen,** a finger on the picture is the stylus, also in the emuforge app.
- **Smaller downloads:** the Linux programs, libraries and AppImages have no debug information. CI keeps
  it apart, for reading crash reports.
- **Every button has a default key,** also one that a gamepad does not have.
- **For front ends:** core interface 0.3. A page is told the exact shape of the picture, so a game in a
  browser looks as it does in the app.
- **The app** looks at gamepads less often while there is none, which uses less of the processor.

## 0.1.0 - Alpha baseline

First alpha baseline release of dsemu, a Rust Nintendo DS (NTR) emulator core and standalone app
licensed under GPL-3.0-or-later. **No Nintendo BIOS or firmware files are needed:** dsemu ships a
pure-Rust FreeBIOS generator (BSD-2-Clause) and generated SPI firmware so `.nds` ROMs boot
directly out of the box.

This is an alpha baseline release establishing a clean versioned starting point across desktop,
mobile, libretro, `forge-c`, and WebAssembly targets.

### Supported formats and hardware

- **Game formats:** Standard Nintendo DS (NTR) `.nds` cartridge ROMs, directly or inside `.zip`
  archives.
- **Dual CPUs:** ARM946E-S (67.03 MHz, ARMv5TE + CP15 + 32 KiB ITCM / 16 KiB DTCM + Protection
  Unit) and ARM7TDMI (33.51 MHz, ARMv4T) via cycle-timed safe-Rust interpreters (`dsemu-core`)
  plus optional Cranelift native block recompiler (`dsemu-jit`) with 16 KiB FastMem lookup
  tables, tail-call L1 chaining, and idle-loop skipping.
- **Built-in BIOS and firmware:** Pure-Rust ARM32 FreeBIOS generator (4 KiB ARM9, 16 KiB ARM7)
  and 128 KiB generated SPI firmware with configurable language and favorite color, PowerMan,
  touchscreen / Blow Mic ADC, and Seiko S-35180A RTC (seeded from host local wall-clock time in
  standalone mode).
- **2D and 3D graphics:** Dual 2D engines (A and B, modes 0..7), VRAM banks A..I with 512-byte
  dirty-tracked flat mirrors, `DISPCAPCNT` display capture, 3D geometry engine (GXFIFO, matrix
  stacks, lighting, clipping), exact CPU `SoftRenderer3d`, and GPU-first `dsemu-vulkan`
  uber-shader Vulkan 3D renderer and layered 2D/3D compositor (1x to 8x internal resolution,
  FXAA, nearest/bilinear/anisotropic 4x/16x filtering, hi-res `DISPCAPCNT`, MoltenVK on
  macOS/iOS, and automatic software fallback).
- **Audio and Slot-1 storage:** 16-channel SPU (PCM8, PCM16, IMA-ADPCM, PSG, LFSR noise), 2 sound
  capture units, deterministic 48 kHz stereo resampling, and Slot-1 retail cartridges (KEY1/KEY2,
  EEPROM 512 B..128 KiB, Flash 256 KiB..1 MiB, FRAM, IR passthrough).

### App and core features

- Shared `forge-app` standalone interface with 6 screen layouts (Vertical, Horizontal, Hybrid
  Top/Bottom, Top/Bottom only), configurable screen gap, per-game rotation (`0`/`90`/`180`/`270`
  degrees) and screen swap (menu toggle and bindable hotkey), layout/rotation-aware touchscreen
  mapping, bindable Blow Mic deterministic white noise, customizable controls, rewind, fast
  forward, and ten versioned `forge-state` savestate slots with thumbnails.
- Dual-interface native core library (`dsemu-libretro`) exporting both libretro (`retro_*`) and
  `forge-c` v0.2 (`emuforge_*`) APIs with Nintendo DS controller SVG/layout assets and ROM header
  identification, plus zero-import WebAssembly core (`dsemu-wasm`) and developer/lab tools
  (`dsemu-dev`, `dsemu-lab`).

### Published platforms and artifacts

All artifacts carry GitHub build provenance attestations (`gh attestation verify --signer-repo emuforge/forge`) and SHA-256
checksums (`SHA256SUMS`):

- **Linux x86-64 and arm64 (glibc 2.28+ and musl):** AppImage, `.tar.gz` standalone bundle,
  `dsemu-lab` tarball, and libretro / `forge-c` core zip.
- **macOS arm64 (Apple silicon, macOS 12+):** `dsemu.app` with bundled MoltenVK and libretro /
  `forge-c` core zip.
- **iOS arm64:** Unsigned/ad-hoc `.ipa` with bundled `MoltenVK.framework` for sideloading and
  `dsemu_core.framework` zip.
- **Windows x86-64:** Portable `.zip` with static MSVC CRT and libretro / `forge-c` core zip.
- **Android arm64:** Signed `.apk` and libretro / `forge-c` core zip.
- **WebAssembly (`wasm32`):** Zero-import `.wasm` core bundle running the safe-Rust interpreter
  and software renderer.

### Known limitations

- Intel macOS (`x86_64`) is not built.
- Nintendo DSi (TWL) mode, Slot-2 GBA cartridge bay (GBA ROM, Rumble Pak, Memory Expansion Pak),
  Slot-1 NAND-save cartridges, live host microphone capture, and local Wi-Fi / WFC networking are
  not implemented yet.
- Gamepad-driven virtual stylus and dual OS windows are planned for later milestones.

### Documentation and attribution

- [Using dsemu](using.md) | [Status](status.md) | [Features](features.md) |
  [Architecture](architecture.md) | [Savestates](savestates.md) | [Releasing](releasing.md)
- Credits, licenses, and explicit exclusions: [Attribution](../ATTRIBUTION.md)
- Live per-game test results: [compatibility database](https://emuforge.org/emulators/dsemu/compatibility/)

## 0.0.1

Early pre-alpha infrastructure tag exporting the `forge-c` v0.2 ABI and Nintendo DS controller
SVG/layout assets alongside standalone, libretro, and WebAssembly packaging.
