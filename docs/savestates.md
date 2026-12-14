# Savestates

dsemu serializes the entire Nintendo DS console deterministically through `forge-state`
(`crates/dsemu-core/src/state.rs`). Savestates are strictly backend-independent: a state captured
under Vulkan + JIT loads identically on CPU software + interpreter (and on WebAssembly), and vice
versa.

## Format and sections

Every section is written in fixed order as little-endian fields prefixed by a 4-byte ASCII tag,
a section version number, and a byte length. `state_nds` uses one bidirectional code path for
saving and loading so section schemas cannot drift apart.

| Order | Section tag | Version | Owning module | Contents |
|---|---|---|---|---|
| 1 | `ARM9` | `1` | `arm/arm9.rs` | ARM946E-S registers (`r0`..`r15`, banked modes, CPSR/SPSR, pipeline, halt/IRQ/cycles), CP15 control/PU/TCM registers, 32 KiB ITCM, 16 KiB DTCM |
| 2 | `ARM7` | `1` | `arm/arm7.rs` | ARM7TDMI registers (`r0`..`r15`, banked modes, CPSR/SPSR, pipeline, halt/IRQ/cycles) |
| 3 | `BUS\0` | `1` | `bus.rs`, `dma.rs` | 4 MiB Main RAM, 32 KiB Shared WRAM, 64 KiB ARM7 WRAM, `arm7_bios_prot`, `wram_cnt`, `cur_cpu`, CPU timestamps, interrupt/power/exmem/keypad latches, frame counters, `dma9_fill`, and all 8 DMA channels (`dmas[0..8]`) |
| 4 | `SCHD` | `1` | `scheduler.rs` | `sys_timestamp`, active event `mask`, and all 12 `SchedEvent` slots (`timestamp`, `func_id`, `param`) |
| 5 | `TIMR` | `1` | `timers.rs` | All 8 hardware timers (4 ARM9 + 4 ARM7): reload, counter, control, prescaler, and timestamp state |
| 6 | `IPC\0` | `1` | `ipc.rs` | `IPCSYNC` latches, `IPCFIFO` control/error state, and both 16-word `ARM9 -> ARM7` and `ARM7 -> ARM9` FIFOs |
| 7 | `MATH` | `1` | `math.rs` | ARM9 hardware divider (`DIVCNT`, numerator, denominator, quotient, remainder) and square root (`SQRTCNT`, input, result) |
| 8 | `WIFI` | `1` | `bus.rs` | Non-network Wi-Fi stub registers, power state, and 8 us timer state |
| 9 | `RTC\0` | `1` | `rtc.rs` | Seiko S-35180A serial shift state, status/alarm/adjust/free registers, and BCD date/time |
| 10 | `SPI\0` | `2` | `spi.rs` | `SPICNT`, `PowerMan` registers, `FirmwareMem` command/address state (omitting static 128 KiB firmware bytes), and `Tsc` touchscreen/mic state (`version 2` adds `mic_blow` and `mic_lfsr`; `version 1` is still read with `mic_blow = false` and `Tsc::DEFAULT_MIC_LFSR`) |
| 11 | `CART` | `1` | `cart/` | Dual Slot-1 interfaces (`ARM9`/`ARM7`), ROM transfer/encryption state (KEY1/KEY2, FIFO, counters), and cartridge save memory blob + SPI state machine (EEPROM/Flash/FRAM/IR) |
| 12 | `SPU\0` | `1` | `spu.rs` | All 16 SPU channels (ADPCM/PCM/PSG/noise phase, step, sample latches), 2 sound capture units, `SOUNDCNT`/`SOUNDBIAS`, and 48 kHz resampler state |
| 13 | `VRAM` | `1` | `gpu/vram.rs` | Raw VRAM banks A..I (656 KiB total) and `VRAMCNT_A..I` mapping control registers (derived flat mirrors are rebuilt on load) |
| 14 | `GPU2` | `1` | `gpu/gpu2d.rs`, `gpu/mod.rs` | Both 2D engines (A and B: registers, palette RAM, OAM, mosaic/blend/window state), `DISPSTAT`/`VCOUNT`, `MASTER_BRIGHT`, `DISPCAPCNT`, `DISP_MMEM_FIFO`, screen swap/enable state, and front top/bottom 256x192 RGBA framebuffers |
| 15 | `GX3D` | `1` | `gpu/gpu3d.rs` | Geometry Engine GXFIFO (256 entries), 4-entry command pipe, 64-entry stall queue, matrix stacks, lighting/material/viewport/fog/toon/edge registers, and double-buffered Vertex RAM (6,144 vertices) and Polygon RAM (2,048 polygons) |

In the standalone app, `forge-app` wraps the raw state bytes with an `EMUFORG\x01` `FILE` header,
thumbnail, and integrity checksum.

## Save and load protocol

- **Saving (`Nds::save_state`):**
  1. Calls `arm9.fill_pipeline(&mut bus)` and `arm7.fill_pipeline(&mut bus)` to materialize the
     lazy 2-entry instruction prefetch pipelines identically to a straight cycle-stepped core.
  2. Writes all 15 sections into a `StateIo::save()` buffer and returns raw bytes.
- **Loading (`Nds::load_state`):**
  1. Validates framing with `forge_state::check(bytes)`.
  2. Deserializes all 15 sections via `state_nds`.
  3. Rebuilds all derived tables deterministically: `bus.rebuild_after_load()` (VRAM dirty-block
     flat mirrors, palette/OAM caches, memory routing), `arm9.update_dtcm_setting()`,
     `arm9.update_itcm_setting()`, `arm9.update_pu_regions(&self.bus, true)`, and clears
     `arm9_timings_dirty`. Native JIT caches (`dsemu-jit`) and Vulkan upload state
     (`dsemu-vulkan`) invalidate automatically on state load.

## Versioning and verification

When extending a section, increment its version number and retain backward-compatible deserialization
for all older versions (as done for `SPI\0` v1 -> v2). Determinism and savestate round-trips are
verified via unit tests in `crates/dsemu-core/src/state.rs`, `dsemu-lab steady`, and
`forge-libretro-check`.

## Known limitations

- Cartridge save RAM is included in `CART`; loading an older state restores in-memory save RAM
  to that snapshot.
- `Nds::load_state` validates framing first with `forge_state::check`, but does not snapshot a
  rollback copy internally if an individual field fails mid-stream.
- Because `BUS\0` (4 MiB Main RAM), `VRAM` (656 KiB), `GPU2` (framebuffers), and `GX3D`
  (vertex/polygon RAM) are serialized uncompressed in the core, raw core states are several
  megabytes before front-end compression.
