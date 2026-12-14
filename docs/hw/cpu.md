# CPUs and CP15

The Nintendo DS contains two ARM processors running from a shared `33,513,982 Hz` system clock:

- **ARM946E-S (`arm::Arm9`)** at `67,027,964 Hz` (`2x` system clock, `ARMv5TE` ISA): executes
  game logic, 3D geometry submission, 2D display updates, and Slot-1 transfers.
- **ARM7TDMI (`arm::Arm7`)** at `33,513,982 Hz` (`1x` system clock, `ARMv4T` ISA): executes
  SPU audio control, SPI firmware/touchscreen/power management, Seiko RTC, keypad extensions, and
  background I/O.

## ARM9 vs ARM7 memory maps

| Address range | ARM946E-S view | ARM7TDMI view |
|---|---|---|
| `0x0000_0000`..`0x01FF_FFFF` | ITCM (32 KiB mirrored up to configured CP15 size when enabled) | ARM7 FreeBIOS (16 KiB, read-protected past `arm7_bios_prot`) |
| `0x0200_0000`..`0x02FF_FFFF` | 4 MiB Main RAM (mirrored) | 4 MiB Main RAM (mirrored) |
| `0x0300_0000`..`0x037F_FFFF` | Shared WRAM (0, 16, or 32 KiB per `WRAMCNT`) | Shared WRAM (complement of ARM9 mapping) |
| `0x0380_0000`..`0x03FF_FFFF` | Shared WRAM mirror | 64 KiB ARM7 Private WRAM (mirrored) |
| `0x0400_0000`..`0x04FF_FFFF` | ARM9 I/O (2D A/B, 3D GXFIFO, DMA9, Timers, IPC, Math, Slot-1) | ARM7 I/O (SPU, SPI, RTC, Wi-Fi stub, DMA7, Timers, IPC, Slot-1) |
| `0x0500_0000`..`0x07FF_FFFF` | Palette RAM (2 KiB), VRAM (Engine A/B/LCDC), OAM (2 KiB) | ARM7 VRAM (banks C/D mapped at `0x0600_0000`) |
| `0x0800_0000`..`0x0AFF_FFFF` | Slot-2 GBA ROM / SRAM (open bus; not mounted) | Slot-2 GBA ROM / SRAM (open bus; not mounted) |
| `0xFFFF_0000`..`0xFFFF_0FFF` | ARM9 FreeBIOS (4 KiB, high exception vectors) | Unmapped |

DTCM (16 KiB) sits at any CP15-configured 4 KiB-aligned base on ARM9 (data accesses only;
invisible to DMA).

## Interpreter architecture (`crates/dsemu-core/src/arm/`)

Both processors are ported from melonDS (`ARM.cpp`, `CP15.cpp`, `ARMInterpreter*.cpp`) in safe
Rust behind `ArmCore` and `ArmBus`:

- `R15` reads as `PC + 8` in ARM state and `PC + 4` in Thumb state. Prefetch queues
  (`next_instr[0..2]`) are materialized lazily via `fill_pipeline` on savestate capture.
- Static 4,096-entry ARM and 1,024-entry Thumb dispatch tables combine with a `top3` fast path
  for hot branches, immediate loads/stores, and ALU ops, plus contiguous burst loops for aligned
  `LDM`/`STM`/`PUSH`/`POP`.
- ARM9 fetches 32-bit instruction words (decoding two Thumb instructions per even-halfword word)
  and packs waitstates plus active-mode Protection Unit Read/Write/Execute permission bits into a
  unified 4 MiB per-4 KiB page table (`mem_timings`).
- ARM7 fetches 16-bit Thumb or 32-bit ARM words with overlapped Main RAM data/code cycle
  accounting (`add_cycles_cd` / `add_cycles_cdi`).
- A single-byte `cpu_event_mask` collapses per-instruction IRQ, halt, and target-reschedule
  checks into one cold branch.

## ARM9 CP15, TCM, and Protection Unit

| CP15 register | Purpose |
|---|---|
| `c1,c0,0` | Control register: PU enable (bit 0), high vectors `0xFFFF_0000` (bit 13), DTCM enable (bit 16), ITCM enable (bit 18), cache bits |
| `c6,c0..c7` | 8 overlapping Protection Unit regions (size, base, user/privileged RWX, cacheability per 4 KiB page) |
| `c7,c0,4` | Wait for interrupt (`Halt` until enabled IRQ) |
| `c9,c1,0` / `c9,c1,1` | DTCM base/size (`16 KiB` active) and ITCM virtual size (`32 KiB` physical) |

## Optional Cranelift JIT (`crates/dsemu-jit`)

On native hosts (`Automatic` or `JIT (Fast)` CPU setting), `DsemuJit` compiles hot ARM9 and ARM7
basic blocks to native machine code using Cranelift in a `forge-jit-memory` W^X heap:

- **16 KiB FastMem LUTs:** Direct read/write pointer tables for Main RAM, WRAM, ITCM, and DTCM
  with zero-cost self-modifying-code (SMC) invalidation driven by `dsemu-core`'s 1 KiB code-page
  dirty tracker.
- **Tail-call L1 chaining & idle-loop skipping:** Linked blocks jump directly using
  `CallConv::Tail` without returning to Rust dispatch, and side-effect-free polling loops
  fast-forward to the slice target.
- **Automatic fallback:** Unhandled instructions or unsupported hosts (such as WebAssembly) fall
  back cleanly to the exact safe-Rust interpreter.

### Step-by-step: ARM9 SMC invalidation under `dsemu-jit`

1. Game code overlays new instructions into Main RAM (`0x0210_0000`) via CPU store or Slot-1 DMA.
2. `dsemu-core` sets the dirty bit for the affected 1 KiB page(s) in `code_dirty`.
3. Before entering or chaining into a compiled block in that page, `dsemu-jit` sees the dirty bit,
   invalidates cached blocks overlapping the modified page, clears the bit, and recompiles on
   next execution.

## Sources and known gaps

- **Sources:** Ported from melonDS (`ARM.cpp`, `CP15.cpp`, `ARMInterpreter*.cpp`), ARMv5TE /
  ARM946E-S / ARM7TDMI Architecture Reference Manuals, and GBATEK.
- **Known gaps:** Instruction/data cache content simulation (beyond CP15 timing/PU/TCM behavior)
  is not modeled separately; `dsemu-jit` is native-only and falls back to the interpreter on
  WebAssembly.
