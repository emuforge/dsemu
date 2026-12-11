# CPUs and CP15

The Nintendo DS contains two ARM processors running from a shared 33.513982 MHz
system clock:

- **ARM946E-S (`arm::Arm9`)** at 67.027964 MHz (2x system clock, `ARMv5TE` ISA)
  handling game logic, 3D geometry submission, 2D display registers, and Slot-1
  transfers.
- **ARM7TDMI (`arm::Arm7`)** at 33.513982 MHz (1x system clock, `ARMv4T` ISA)
  handling audio (SPU), SPI firmware/touchscreen/power management, RTC, keypad
  extensions, and background I/O.

## Pipeline and Execution Model

Both processors are ported from melonDS's cycle-timed interpreters (`ARM.cpp`,
`CP15.cpp`, `ARMInterpreter*.cpp`) behind the shared [`ArmCore`] and [`ArmBus`]
traits in `crates/dsemu-core/src/arm/`.

- `R15` holds `PC + 8` in ARM mode and `PC + 4` in Thumb mode during execution.
  The instruction prefetch pipeline (`next_instr[0..2]`) is materialized lazily
  via `fill_pipeline` on savestate capture so taken branches avoid redundant
  code fetches while keeping exact savestate round-trips.
- Static 4096-entry ARM and 1024-entry Thumb dispatch tables handle general
  decoding, paired with a compact 3-bit `top3` fast path for `B`/`BL`,
  pre-indexed `LDR`/`STR` immediate, and hot immediate ALU ops, plus contiguous
  burst memory loops for aligned `LDM`/`STM`/`PUSH`/`POP` transfers.
- ARM9 fetches instructions in 32-bit words (two Thumb instructions per word on
  even halfwords) and uses a unified 4 MB per-4 KB page table (`mem_timings`)
  packing waitstates alongside active-mode Protection Unit Read/Write/Execute
  permission bits.
- ARM7 fetches 16-bit Thumb or 32-bit ARM instructions via fast-pathed WRAM,
  BIOS7, and Main RAM code reads and overlaps Main RAM data/code fetches per
  `add_cycles_cd` / `add_cycles_cdi`.
- A single-byte `cpu_event_mask` on the bus collapses per-instruction IRQ, halt,
  and target-reschedule checks into one cold branch.

## ARM9 CP15 and Tightly Coupled Memory (TCM)

The ARM946E-S includes:

- **ITCM (32 KB):** Mapped from `0x00000000` up to the configured size (`c9,c1,1`)
  when enabled in CP15 control (`c1,c0,0` bit 18). Always 1-cycle access for both
  code and data.
- **DTCM (16 KB):** Mapped to an arbitrary aligned base (`c9,c1,0`) when enabled
  in CP15 control (bit 16). Data accesses only; 1-cycle access. Neither ITCM nor
  DTCM is visible to DMA channels on the AHB bus.
- **Protection Unit (PU):** Eight overlapping programmable regions (`c6,c0..c7`)
  defining user/privileged read, write, execute, and cacheability attributes per
  4 KB page. Violations raise Prefetch Abort or Data Abort exceptions.
