# The hardware

Reference pages describing each Nintendo DS (NTR) subsystem as implemented in `crates/dsemu-core`,
`crates/dsemu-vulkan`, and `crates/dsemu-jit`.

- **[CPUs and CP15](cpu.md):** ARM946E-S (67 MHz ARMv5TE + CP15 + ITCM/DTCM + PU), ARM7TDMI
  (33 MHz ARMv4T), interpreter architecture, and optional Cranelift JIT (`dsemu-jit`).
- **[Timing, Scheduler, Timers, DMA, and IPC](timing.md):** 33.51 MHz dual-CPU slice scheduler,
  memory maps, 8 hardware timers, 8 DMA channels with Main RAM burst timings, IPC FIFOs, and ARM9
  Math Unit.
- **[2D Graphics, VRAM, and Display Timing](video.md):** 263-line dual-LCD timing, VRAM banks
  A..I with 512-byte dirty flat mirrors, 2D Engines A & B (modes 0..7), sprites, windows,
  blending, and `DISPCAPCNT` display capture.
- **[3D Geometry Engine, Software Rasterizer, and Vulkan](gpu3d.md):** GXFIFO, matrix stacks,
  lighting, clipping, exact `SoftRenderer3d`, and `dsemu-vulkan` uber-shader hardware renderer
  and layered 2D/3D compositor.
- **[Sound Processing Unit (SPU)](audio.md):** 16 channels (PCM8/16, IMA-ADPCM, PSG, LFSR noise),
  2 sound capture units, hardware mixer, and deterministic 48 kHz stereo resampling.
- **[FreeBIOS, SPI Firmware, and RTC](bios.md):** pure-Rust ARM32 FreeBIOS generator, ARM7 SPI
  host (PowerMan, generated 128 KiB SPI firmware, TSC touchscreen/Blow Mic), and Seiko S-35180A
  RTC.
- **[Slot-1 Cartridges and Save Memory](cartridges.md):** dual-CPU Slot-1 bus, KEY1/KEY2
  encryption, direct boot secure area, ROM save-type table, EEPROM/Flash/FRAM/IR saves.
