# Attribution

dsemu is a Rust port, and so a derived work, of melonDS. Its authors did the
research that this emulator rests on. They have no part in dsemu: please report
its problems here, and not to them.

## The base

- **Project:** melonDS (<https://github.com/melonDS-emu/melonDS>)
- **Authors:** Copyright 2016-2026 melonDS team (Arisotura and contributors)
- **License:** GPL-3.0-or-later (verified in root `LICENSE`, `README.md`, and
  file headers across `src/*.{cpp,h}` and `src/NDSCart/*`, all carrying
  `version 3 of the License, or (at your option) any later version`). This
  allows a Rust port under GPL-3.0-or-later.
- **Commit:** `068ef39083b4983819ee4ee25c748ff4be59f049` (2026-12-10)
- **What is ported:** Standard Nintendo DS (NTR) core hardware:
  - ARM946E-S (ARMv5TE + CP15 + TCM) and ARM7TDMI (ARMv4T) interpreters
  - Dual-CPU event scheduler, memory maps, IPC/FIFO, interrupts, timers, and DMA
  - Slot-1 retail cartridge interface and EEPROM/Flash/FRAM saves (with ROM save-type table)
  - SPI bus, generated SPI firmware, touchscreen controller, power management, and RTC
  - Dual 2D graphics engines (`GPU2D_Soft`), VRAM bank mapping, display capture, and compositor
  - 3D geometry engine (`GPU3D`) and software rasterizer (`GPU3D_Soft`)
  - 16-channel SPU audio hardware mixer and sound capture (hardware output only; no non-hardware interpolation extras)
- **Explicitly excluded (never ported):**
  - `src/GBACart.cpp` lines 348-450 and `src/GBACart.h` lines 155-164 (DeSmuME GPL-2.0-only Flash code, incompatible with GPL-3.0)
  - `src/frontend/` (including `qt_sdl/InputConfig/resources/` non-commercial artwork and unheadered `duckstation/` files; replaced by `forge-app`)
  - Non-hardware audio interpolation extras in `src/SPU.cpp` (`InterpCos`, `InterpCubic`, `InterpSNESGauss`)
  - `src/NDSCart/CartRetailNAND.cpp` hardware-dumped `iddata`/`iddata2` tables (deferred)

The notices its licenses ask to keep are in `licenses/`.

## Built-in BIOS replacement

- **Project:** FreeBIOS (included in melonDS `freebios/src/bios_common.s` and `src/FreeBIOS.{h,cpp}`)
- **Author:** Copyright (c) 2013, Gilead Kutnick (Exophase); build Makefiles `CC0-1.0` by Adrian "asie" Siekierka
- **License:** BSD-2-Clause (`licenses/FreeBIOS.txt`), compatible with GPL-3.0-or-later
- **Provenance:** Written from public Nintendo DS hardware documentation, not derived from Nintendo's BIOS. dsemu generates the ARM9 and ARM7 BIOS images directly in Rust from the `bios_common.s` implementation, with no proprietary Nintendo BIOS, firmware, or Blowfish key blobs.

## Others

- **GBATEK** (Martin Korth, <https://problemspac.es/gbatek/> / <https://problemkaputt.de/gbatek.htm>): public Nintendo DS hardware documentation used to verify register semantics, timing, and architecture docs.
- **ARM Architecture Reference Manual (ARMv5TE / ARM946E-S / ARM7TDMI)**: public processor architecture reference.
- **Cranelift** (`cranelift-codegen`, `cranelift-frontend`, `cranelift-native`, Apache-2.0 WITH
  LLVM-exception): native code generation backend used by `dsemu-jit`.
- **ash** (MIT / Apache-2.0): Vulkan FFI bindings used by `dsemu-vulkan`.
- This software is based in part on the work of the Independent JPEG Group (through the
  `jpeg-encoder` crate, which writes screenshots).
