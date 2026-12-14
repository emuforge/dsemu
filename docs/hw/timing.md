# Timing, Scheduler, Timers, DMA, and IPC

Dual-CPU synchronization, hardware event scheduling, timers, DMA burst timing, IPC communication,
and the ARM9 Math Unit (`crates/dsemu-core/src/scheduler.rs`, `timers.rs`, `dma.rs`, `ipc.rs`,
`math.rs`).

## Dual-CPU scheduler (`scheduler.rs`)

All hardware events live in a fixed 12-slot bitmask queue clocked at `33,513,982 Hz` (`sys_timestamp`):

| Slot | `EventId` | Subsystem |
|---|---|---|
| `0` | `Lcd` | Scanline HDraw/HBlank/VBlank transitions (263 lines, 2,130 ticks/line = 560,190 ticks/frame) |
| `1` | `Spu` | 32,728.5 Hz audio sample tick (every 1,024 system ticks) |
| `2` | `Wifi` | Non-network Wi-Fi 8 us timer stub |
| `3` | `Rtc` | Seiko S-35180A 32,768 Hz periodic tick |
| `4` | `DisplayFifo` | Main-memory display FIFO DMA pacing |
| `5`, `7` | `CartRomTransfer9`, `CartRomTransfer7` | Slot-1 ROM word transfer completion for ARM9 / ARM7 |
| `6`, `8` | `CartSpiTransfer9`, `CartSpiTransfer7` | Slot-1 save-chip SPI transfer completion for ARM9 / ARM7 |
| `9` | `SpiTransfer` | ARM7 SPI bus transfer completion (PowerMan, Firmware, TSC) |
| `10` | `Div` | ARM9 hardware divider completion (18 or 34 system ticks) |
| `11` | `Sqrt` | ARM9 hardware square root completion (13 system ticks) |

Each synchronization slice clamps to `MAX_ITERATION_CYCLES = 64` system ticks, stretching by up
to `ITERATION_CYCLE_MARGIN = 8` ticks to land directly on a nearby scheduled event.

## Hardware timers (`timers.rs`)

Both ARM9 (`0x0400_0100`..`0x0400_010E`) and ARM7 (`0x0400_0100`..`0x0400_010E`) have four
16-bit up-counting timers:

- **Prescalers (`TMxCNT_H` bits 1..0):** `1`, `64`, `256`, or `1,024` system ticks (33.51 MHz).
- **Cascade mode (bit 2, channels 1..3):** increments when timer `n - 1` overflows.
- **Overflow IRQ (bit 6):** raises `IRQ_TIMER0`..`IRQ_TIMER3` on the owning CPU.

## DMA controllers (`dma.rs`)

Both CPUs have 4 DMA channels (`0x0400_00B0`..`0x0400_00DF`, plus `DMAxFILL` at `0x0400_00E0` on
ARM9):

| CPU | Supported start modes (`DMAxCNT_H`) | Notes |
|---|---|---|
| ARM9 (channels 0..3) | `0` Immediate, `1` VBlank, `2` HBlank, `3` Display Start, `4` Main Memory Display, `5` Slot-1 Cart, `6` Slot-2 GBA (stub), `7` GXFIFO (up to 112 words per burst) | 16-bit or 32-bit; cannot access ITCM or DTCM |
| ARM7 (channels 0..3) | `0` Immediate, `1` VBlank, `2` Slot-1 Cart, `3` Wi-Fi / Slot-2 | 16-bit or 32-bit; lower priority than ARM7 CPU only when idle |

Main RAM DMA transfers use melonDS's measured burst timing tables (`DMA_Timings.cpp`):
non-Main-RAM to/from Main RAM bursts use sequential timing, while Main RAM to Main RAM runs
non-sequentially (`16` cycles per 16-bit unit, `18` per 32-bit unit).

## IPC and ARM9 Math Unit (`ipc.rs`, `math.rs`)

| Register | Address | Purpose |
|---|---|---|
| `IPCSYNC` | `0x0400_0180` | 4-bit bidirectional status bits (`bits 0..3` read remote, `bits 8..11` write local), bit 13 sends remote `IRQ_IPC_SYNC`, bit 14 enables local IRQ |
| `IPCFIFOCNT` | `0x0400_0184` | 16-word FIFO send/recv empty/full flags, send-empty & recv-not-empty IRQ enables, flush (bit 3), error latch (bit 14), enable (bit 15) |
| `IPCFIFOSEND` / `IPCFIFORECV` | `0x0400_0188` / `0x0410_0000` | Push to outgoing 16-word FIFO / pop from incoming 16-word FIFO |
| `DIVCNT`..`DIVREM` | `0x0400_0280`..`0x0400_02AF` | Async signed 32/32 (`18` ticks), 64/32 (`34` ticks), and 64/64 (`34` ticks) divider with divide-by-zero flag |
| `SQRTCNT`..`SQRTPARAM` | `0x0400_02B0`..`0x0400_02BF` | Async 32-bit / 64-bit integer square root (`13` ticks) |

### Step-by-step: ARM9 to ARM7 IPC message delivery

1. ARM9 writes a 32-bit command word to `IPCFIFOSEND` (`0x0400_0188`).
2. `ipc.rs` pushes the word into the 16-word `ARM9 -> ARM7` queue. If the queue was empty and
   ARM7 enabled receive-non-empty IRQ (`IPCFIFOCNT` bit 10), `bus.rs` raises `IRQ_IPC_RECV` on
   ARM7.
3. On the next half of the 64-cycle synchronization slice, ARM7 catches up to `arm9_timestamp >> 1`,
   takes `IRQ_IPC_RECV`, and reads the word from `IPCFIFORECV` (`0x0410_0000`).
4. If popping empties the queue and ARM9 enabled send-empty IRQ (bit 2), `bus.rs` raises
   `IRQ_IPC_SEND` on ARM9.

## Sources and known gaps

- **Sources:** Ported from melonDS (`NDS.cpp`, `DMA.cpp`, `DMA_Timings.cpp`, `IPC.cpp`,
  `Math.cpp`) and GBATEK.
- **Known gaps:** Wi-Fi (`EventId::Wifi`) models only the 8 us timer and non-network register
  power state; Slot-2 DMA transfers return open bus because Slot-2 cartridges are not mounted.
