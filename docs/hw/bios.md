# FreeBIOS, SPI Firmware, and RTC

**dsemu ships zero proprietary Nintendo binaries** and boots retail Nintendo DS cartridges out of
the box using direct boot, a pure-Rust BSD-2-Clause FreeBIOS generator, generated SPI firmware,
and an emulated Seiko S-35180A RTC (`crates/dsemu-core/src/bios.rs`, `spi.rs`, `rtc.rs`).

## Built-in FreeBIOS (`bios.rs`)

`crates/dsemu-core/src/bios.rs` embeds a pure-Rust ARM32 assembler that emits both the **4 KiB
NTR ARM9 BIOS** (`0xFFFF_0000`) and the **16 KiB NTR ARM7 BIOS** (`0x0000_0000`) directly from
the logic of Gilead Kutnick's BSD-2-Clause `freebios/src/bios_common.s` (`licenses/FreeBIOS.txt`):

- Requires no external `arm-none-eabi-gcc` cross-compiler to build.
- Unit tests verify both generated images match melonDS's compiled `FreeBIOS_Data.h` byte-for-byte
  via SHA-256.
- Implemented SWIs include `SoftReset` (`0x00`), `WaitByLoop` (`0x03`), `IntrWait` (`0x04`),
  `VBlankIntrWait` (`0x05`), `Halt` (`0x06`), `Stop` (`0x07`, ARM7), `SoundBias` (`0x08`, ARM7),
  `Div` (`0x09`), `CpuSet` (`0x0B`), `CpuFastSet` (`0x0C`), `Sqrt` (`0x0D`), `GetCRC16` (`0x0E`),
  `IsDebugger` (`0x0F`), `BitUnPack` (`0x10`), `LZ77UnCompWram` / `Vram` (`0x11` / `0x12`),
  `RLUnCompWram` / `Vram` (`0x14` / `0x15`), `Diff8bitUnFilterWram` / `Diff16bitUnFilter`
  (`0x16` / `0x18`, ARM9), plus the ARM7 sine, pitch, and volume lookup tables.

## ARM7 SPI bus (`spi.rs`)

Controlled exclusively by ARM7 via `SPICNT` (`0x0400_01C0`, clock divider, device select,
chip-select hold, IRQ enable) and `SPIDATA` (`0x0400_01C2`), with transfer completion scheduled on
`EventId::SpiTransfer`:

| Device | Name | Implementation |
|---|---|---|
| `0` | `PowerMan` | Power management IC registers (`0..4`), battery status, backlight control, and software power-off detection |
| `1` | `FirmwareMem` | 128 KiB generated NTR SPI flash image with valid header, Wi-Fi calibration block, AP slots, 1:1 touchscreen calibration, configurable user settings (`FirmwareProfile`: language, favorite color, birthday, nickname defaulting to English / `"dsemu"`), and CRC-16 checksums |
| `2` | `Tsc` | 12-bit touchscreen and microphone ADC (`TouchX` channel `0x50`, `TouchY` channel `0x10`, microphone channel `0x60` returning `0x800` silence when idle or deterministic LFSR white noise when **Blow Mic** is held) |

### Step-by-step: reading a touchscreen tap over ARM7 SPI

1. The player clicks or touches the bottom screen; `apps/dsemu` maps window coordinates through
   the active layout, screen gap, swap state, and rotation into DS pixel coordinates
   `(0..255, 0..191)` and passes them into `Nds::set_touch(Some((x, y)))`.
2. `spi.rs` latches `touch_x` and `touch_y` (mapped 1:1 to the generated firmware's calibration
   box) and clears the active-low pen-down bit in `EXTKEYIN` (`0x0400_0136` bit 6).
3. ARM7 selects SPI Device 2 (`Tsc`) in `SPICNT` and writes control bytes `0xD0` (`TouchX`,
   channel `0x50`) and `0x90` (`TouchY`, channel `0x10`) to `SPIDATA`.
4. Each byte schedules `EventId::SpiTransfer`; `Tsc` shifts out the 12-bit ADC reading across the
   next two SPI reads, and ARM7 forwards calibrated coordinates to ARM9 over IPC.

## Real-Time Clock (`rtc.rs`)

Seiko S-35180A bit-banged serial RTC mapped at ARM7 `0x0400_0138`:

- Supports 12-hour and 24-hour BCD clock/calendar (with leap-year rollover), status registers 1
  and 2, alarms 1 and 2, clock adjust, and free register.
- Driven by `EventId::Rtc` (32,768 Hz periodic tick on the 33.51 MHz scheduler) with `INT1`/`INT2`
  IRQ lines.
- Resets deterministically to `2000-01-01 00:00:00` in `dsemu-core` and `dsemu-lab`; `apps/dsemu`
  seeds host local wall-clock time on load and reset via `Nds::set_rtc_unix_time`.

## Sources and known gaps

- **Sources:** FreeBIOS (BSD-2-Clause, Copyright 2013 Gilead Kutnick), melonDS (`SPI.cpp`,
  `RTC.cpp`, `FreeBIOS.cpp`), and GBATEK.
- **Known gaps:** Live host microphone capture is not implemented (Blow Mic supplies deterministic
  white noise on TSC channel `0x60`); Nintendo's proprietary BIOS/firmware menu is never shipped
  or booted (titles direct-boot straight to their ARM9/ARM7 entry points).
