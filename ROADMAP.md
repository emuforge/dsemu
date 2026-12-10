# Roadmap

Where dsemu is going. `docs/status.md` says where it is.

1. **The base**: survey, license audit, attribution, logo, and headless melonDS reference build for lockstep verification.
2. **CPUs, bus, and timing**: ARM946E-S (ARMv5TE + CP15 + TCM), ARM7TDMI (ARMv4T), dual-CPU event scheduler, memory maps, IPC/FIFO, interrupts, timers, and DMA, verified against melonDS instruction traces.
3. **BIOS, firmware, and Slot-1 cartridges**: pure-Rust FreeBIOS generator (BSD-2-Clause), generated SPI firmware, RTC, touchscreen controller, power management, direct boot, and Slot-1 retail cartridges (EEPROM/Flash/FRAM saves).
4. **Video and audio**: dual 2D engines (`GPU2D_Soft`), VRAM banking, display capture, 3D geometry engine (`GPU3D`), software 3D rasterizer (`GPU3D_Soft`) behind a renderer trait, and 16-channel SPU hardware audio.
5. **Lockstep verification**: compare frame-by-frame memory hashes, screenshots, and audio against the pinned melonDS reference build across commercial DS games.
6. **App, libretro, dev CLI, and lab**: wire `forge-app` standalone mode (dual-screen layouts, mouse/touch stylus input, button mapping, menu, savestates), `apps/dsemu-libretro`, `apps/dsemu-dev`, and `apps/dsemu-lab`.
7. **Performance and ground-up extensions**: profile and optimize the software core (keeping bit-exact lockstep), then build ground-up extensions on clean internal boundaries (such as a Vulkan 3D renderer and a JIT CPU backend).
8. **More hardware and platforms**: DSi mode, Slot-2 GBA carts (using our MPL-2.0 Flash implementation), NAND-save carts (after independent verification), and additional platforms.

It is complete when it keeps all of
[the commandments](https://github.com/emuforge/harness/blob/main/guides/commandments.md).
`docs/status.md` lists those it does not keep yet.
