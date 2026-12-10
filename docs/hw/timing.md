# Timing, Scheduler, Timers, DMA, and IPC

## Master Clock and Event Scheduler

All hardware events in `dsemu-core` run on the 33.513982 MHz ARM7 system clock
(`scheduler.rs`). Each frame spans 263 scanlines (560,190 system cycles at
~59.8261 Hz).

In each synchronization slice:

1. `Scheduler::next_target` chooses the earliest scheduled event timestamp,
   clamped to at most 64 system cycles ahead (stretching up to 8 cycles to land
   directly on a nearby event).
2. ARM9 runs up to `target << 1` (67 MHz ticks), unless stalled on GXFIFO or an
   active ARM9 DMA channel.
3. ARM9 timers and the 3D geometry engine catch up to ARM9's actual timestamp.
4. ARM7 runs up to `arm9_timestamp >> 1` (33 MHz ticks), servicing any active
   ARM7 DMA channels and ARM7 timers.
5. Due scheduled events (LCD scanlines, SPU ticks, Cart/SPI transfers, Math
   completion, RTC) fire in order.

## Hardware Timers

Both CPUs have 4 16-bit up-counting timers (`timers.rs`):

- Prescalers: 1, 64, 256, or 1024 system cycles (`TMxCNT_H` bits 0-1).
- Cascade mode (bit 2 on channels 1-3): increments on overflow of channel `n - 1`.
- Optional IRQ on overflow (bit 6).

## DMA Controller

Both CPUs have 4 DMA channels (`dma.rs`) supporting 16-bit and 32-bit transfers,
increment/decrement/fixed/reload addressing, repeat mode, and hardware start
triggers (immediate, VBlank, HBlank, display start, main memory display, Slot-1
cartridge, and ARM9 GXFIFO 112-word chunks).

Main RAM DMA transfers use melonDS's measured burst timing tables (`DMA_Timings.cpp`)
for 16-bit and 32-bit reads/writes to/from Main RAM, while Main RAM to Main RAM
transfers run non-sequentially (16 cycles per 16-bit unit, 18 per 32-bit unit).

## IPC and Math Unit

- **IPC (`ipc.rs`):** 4-bit bidirectional `IPCSYNC` handshake with optional remote
  IRQ, plus two 16-word `IPCFIFO` queues (`ARM9 -> ARM7` and `ARM7 -> ARM9`) with
  send-empty and receive-non-empty IRQs and error latches.
- **ARM9 Math Unit (`math.rs`):** Asynchronous 32/32, 64/32, and 64/64 signed
  divider (18 or 34 system cycles) and 32-bit/64-bit integer square root (13
  system cycles), scheduled through the event queue.
