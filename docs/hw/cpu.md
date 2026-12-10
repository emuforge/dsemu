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

- Each CPU maintains a 2-stage instruction prefetch pipeline (`NextInstr[0..2]`).
  `R15` holds `PC + 8` in ARM mode and `PC + 4` in Thumb mode during execution.
- ARM9 fetches instructions in 32-bit words (two Thumb instructions per word on
  even halfwords) and uses its 4 KB-paged Protection Unit (`pu_priv_map` /
  `pu_user_map`) and `mem_timings` table for waitstate calculation.
- ARM7 fetches 16-bit Thumb or 32-bit ARM instructions directly from the 32 KB-paged
  bus timing table and overlaps Main RAM data/code fetches per `AddCycles_CD` /
  `AddCycles_CDI`.
- Future JIT backends can plug in via `CpuBackend` against the same `ArmState`
  and `ArmBus` boundaries without altering the memory map or scheduler.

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
