# FreeBIOS, SPI Firmware, and RTC

`dsemu` ships with zero proprietary Nintendo binaries and boots commercial DS
cartridges out of the box using direct boot, built-in FreeBIOS, and generated
SPI firmware.

## Built-in FreeBIOS

`crates/dsemu-core/src/bios.rs` contains a pure-Rust ARM32 assembler that
emits the 4 KB NTR ARM9 BIOS and 16 KB NTR ARM7 BIOS directly from the logic of
Gilead Kutnick's BSD-2-Clause `freebios/src/bios_common.s` (see
`licenses/FreeBIOS.txt` and `ATTRIBUTION.md`).

- No `arm-none-eabi-gcc` cross-compiler is needed to build `dsemu`.
- Unit tests verify that both generated BIOS images match melonDS's compiled
  `FreeBIOS_Data.h` byte-for-byte via SHA-256.
- Provided SWI routines include `SoftReset`, `WaitByLoop`, `IntrWait`,
  `VBlankIntrWait`, `Halt`, `Stop`, `SoundBias`, `Div`, `CpuSet`, `CpuFastSet`,
  `Sqrt`, `GetCRC16`, `BitUnPack`, `LZ77UnCompWram`, `LZ77UnCompVram`,
  `RLUnCompWram`, `RLUnCompVram`, `Diff8bitUnFilterWram`, `Diff16bitUnFilter`,
  and the ARM7 sine, pitch, and volume tables.

## SPI Bus, Generated Firmware, Power Management, and Touchscreen

`crates/dsemu-core/src/spi.rs` implements the ARM7 SPI host (`SPICNT` at
`0x040001C0`, `SPIDATA` at `0x040001C2`) and its three attached devices:

- **Device 0 (`PowerMan`):** power management IC registers, battery status,
  backlight register, and software power-off detection.
- **Device 1 (`FirmwareMem`):** 128 KB generated NTR SPI flash image with valid
  header, Wi-Fi calibration block, access point entries, 1:1 touchscreen
  calibration, configurable user settings (`FirmwareProfile`: system language,
  favorite color, birthday, and nickname, defaulting to English / `"dsemu"`),
  and CRC-16 checksums.
- **Device 2 (`Tsc`):** 12-bit touchscreen and microphone ADC (`TouchX` on
  channel `0x50`, `TouchY` on channel `0x10`, and microphone input on channel
  `0x60` returning centered silence `0x800` when idle or deterministic white
  noise when Blow Mic is held).

## Real-Time Clock

`crates/dsemu-core/src/rtc.rs` implements the Seiko S-35180A serial RTC at ARM7
`0x04000138`:

- Bit-banged serial command and data protocol (12-hour and 24-hour BCD clock,
  status registers 1 and 2, alarms 1 and 2, clock adjust, and free register).
- 32,768 Hz periodic timer driven by `EventId::Rtc` on the 33.513982 MHz
  scheduler, including leap-year calendar rollover and `INT1`/`INT2` IRQ lines.
- Deterministic `2000-01-01 00:00:00` reset state in `dsemu-core` (and
  `dsemu-lab`), with host local wall-clock seeding in `apps/dsemu` on game load
  and reset via `Nds::set_rtc_unix_time`.
