//! ARM946E-S (ARMv5TE) and ARM7TDMI (ARMv4T) processor implementations,
//! ported from melonDS (`ARM.cpp`, `CP15.cpp`, `ARMInterpreter*.cpp`).
//!
//! Both CPUs share [`ArmState`] and execute against a clean [`ArmBus`] trait so
//! unit tests, future JIT backends, and the full Nintendo DS bus plug in cleanly
//! with zero `unsafe` code.

pub mod alu;
pub mod arm7;
pub mod arm9;
pub mod branch;
pub mod decode;
pub mod load_store;
pub mod system;

pub use arm7::Arm7;
pub use arm9::Arm9;

/// Condition code lookup table indexed by `cond = instr >> 28`, bit-tested by `1 << (CPSR >> 28)`.
pub const CONDITION_TABLE: [u16; 16] = [
    0xF0F0, // EQ
    0x0F0F, // NE
    0xCCCC, // CS
    0x3333, // CC
    0xFF00, // MI
    0x00FF, // PL
    0xAAAA, // VS
    0x5555, // VC
    0x0C0C, // HI
    0xF3F3, // LS
    0xAA55, // GE
    0x55AA, // LT
    0x0A05, // GT
    0xF5FA, // LE
    0xFFFF, // AL
    0x0000, // NV
];

/// Bus interface used by ARM9 and ARM7 CPUs during execution.
pub trait ArmBus {
    /// ARM9 8-bit bus read (outside ITCM/DTCM).
    fn arm9_read8(&mut self, addr: u32) -> u8;
    /// ARM9 16-bit bus read (outside ITCM/DTCM).
    fn arm9_read16(&mut self, addr: u32) -> u16;
    /// ARM9 32-bit bus read (outside ITCM/DTCM).
    fn arm9_read32(&mut self, addr: u32) -> u32;
    /// ARM9 8-bit bus write (outside ITCM/DTCM).
    fn arm9_write8(&mut self, addr: u32, val: u8);
    /// ARM9 16-bit bus write (outside ITCM/DTCM).
    fn arm9_write16(&mut self, addr: u32, val: u16);
    /// ARM9 32-bit bus write (outside ITCM/DTCM).
    fn arm9_write32(&mut self, addr: u32, val: u32);

    /// ARM7 8-bit bus read (receives `pc` for BIOS protection checks).
    fn arm7_read8(&mut self, addr: u32, pc: u32) -> u8;
    /// ARM7 16-bit bus read (receives `pc` for BIOS protection checks).
    fn arm7_read16(&mut self, addr: u32, pc: u32) -> u16;
    /// ARM7 32-bit bus read (receives `pc` for BIOS protection checks).
    fn arm7_read32(&mut self, addr: u32, pc: u32) -> u32;
    /// ARM7 8-bit bus write.
    fn arm7_write8(&mut self, addr: u32, val: u8, pc: u32);
    /// ARM7 16-bit bus write.
    fn arm7_write16(&mut self, addr: u32, val: u16, pc: u32);
    /// ARM7 32-bit bus write.
    fn arm7_write32(&mut self, addr: u32, val: u32, pc: u32);

    /// Returns ARM9 bus timing row `[N16, S16, N32, S32]` for 16 KB slot `addr >> 14`.
    fn arm9_bus_timings(&self, slot14: usize) -> [u8; 4];
    /// Returns ARM9 clock shift (`1` for NTR 67 MHz).
    fn arm9_clock_shift(&self) -> u8;
    /// Returns ARM7 bus timing row `[N16, S16, N32, S32]` for 32 KB slot `addr >> 15`.
    fn arm7_bus_timings(&self, slot15: usize) -> [u8; 4];

    /// Whether a halted CPU should wake on pending enabled interrupts.
    fn halt_interrupted(&self, cpu: usize) -> bool;
    /// Whether `IME` is enabled for `cpu`.
    fn ime_enabled(&self, cpu: usize) -> bool;
    /// Whether an IRQ is currently pending for `cpu` (`IME != 0 && (IE & IF) != 0`).
    fn irq_pending(&self, cpu: usize) -> bool;
    /// Takes any pending halt request issued by I/O or DMA for `cpu` (0 = none, 1 = halt, 2 = stop).
    fn take_halt_req(&mut self, cpu: usize) -> u8;

    /// Gets the current CPU timestamp (ARM9 in 67 MHz ticks, ARM7 in 33 MHz ticks).
    fn cpu_timestamp(&self, cpu: usize) -> u64;
    /// Sets the current CPU timestamp.
    fn set_cpu_timestamp(&mut self, cpu: usize, ts: u64);
    /// Gets the current execution slice target timestamp for `cpu`.
    fn cpu_target(&self, cpu: usize) -> u64;

    /// Called if ARM9 hits an unexecutable exception vector region.
    fn stop_bad_exception_region(&mut self);

    /// Combined per-CPU event bitmask: bit 0 = IRQ pending, bit 1 = halt request, bit 2 = target changed.
    #[inline(always)]
    fn cpu_event_mask(&self, cpu: usize) -> u8 {
        u8::from(self.irq_pending(cpu)) | 2 | 4
    }

    /// Clears the mid-slice target-changed flag (bit 2) in [`Self::cpu_event_mask`].
    #[inline(always)]
    fn clear_target_event(&mut self, _cpu: usize) {}

    /// ARM7 16-bit instruction fetch (`pc == addr`, fast-paths WRAM, BIOS7, and Main RAM).
    #[inline(always)]
    fn arm7_code_read16(&mut self, addr: u32) -> u16 {
        self.arm7_read16(addr, addr)
    }

    /// ARM7 32-bit instruction fetch (`pc == addr`, fast-paths WRAM, BIOS7, and Main RAM).
    #[inline(always)]
    fn arm7_code_read32(&mut self, addr: u32) -> u32 {
        self.arm7_read32(addr, addr)
    }

    /// Optional direct view of 4 MB Main RAM for fast contiguous LDM/STM bursts.
    #[inline(always)]
    fn main_ram(&self) -> Option<&[u8; 0x40_0000]> {
        None
    }

    /// Optional mutable view of 4 MB Main RAM for fast contiguous LDM/STM bursts.
    #[inline(always)]
    fn main_ram_mut(&mut self) -> Option<&mut [u8; 0x40_0000]> {
        None
    }

    /// Optional direct view of 64 KB ARM7 WRAM for fast contiguous LDM/STM bursts.
    #[inline(always)]
    fn arm7_wram(&self) -> Option<&[u8; 0x1_0000]> {
        None
    }

    /// Optional mutable view of 64 KB ARM7 WRAM for fast contiguous LDM/STM bursts.
    #[inline(always)]
    fn arm7_wram_mut(&mut self) -> Option<&mut [u8; 0x1_0000]> {
        None
    }

    /// Marks the 1 KB Main RAM page containing `addr` as modified (for JIT code invalidation).
    #[inline(always)]
    fn mark_main_ram_dirty(&mut self, _addr: u32) {}

    /// Marks the 1 KB ARM7 WRAM page containing `addr` as modified (for JIT code invalidation).
    #[inline(always)]
    fn mark_wram7_dirty(&mut self, _addr: u32) {}
}

/// Core architectural state shared by ARM946E-S and ARM7TDMI.
#[repr(C)]
#[derive(Clone, Debug)]
pub struct ArmState {
    /// CPU index (`0` = ARM9, `1` = ARM7).
    pub num: u8,
    /// Accumulated cycles for the current instruction/step.
    pub cycles: i32,
    /// Halt state (`0` = running, `1` = halted waiting for IRQ, `2` = stopped for DMA/event).
    pub halted: u8,
    /// Current code region index (ARM7: `addr >> 24`).
    pub code_region: u32,
    /// Current code fetch cycle cost (ARM9: cycles, ARM7: `addr >> 15` slot index).
    pub code_cycles: i32,
    /// Last data access address (for ARM7 Main RAM parallelism timing).
    pub data_region: u32,
    /// Accumulated data access cycles for the current instruction.
    pub data_cycles: i32,
    /// Active general-purpose registers `R0..R15`.
    pub r: [u32; 16],
    /// Current Program Status Register.
    pub cpsr: u32,
    /// Banked FIQ registers (`R8..R14`, `SPSR_fiq` at index 7).
    pub r_fiq: [u32; 8],
    /// Banked SVC registers (`R13`, `R14`, `SPSR_svc`).
    pub r_svc: [u32; 3],
    /// Banked ABT registers (`R13`, `R14`, `SPSR_abt`).
    pub r_abt: [u32; 3],
    /// Banked IRQ registers (`R13`, `R14`, `SPSR_irq`).
    pub r_irq: [u32; 3],
    /// Banked UND registers (`R13`, `R14`, `SPSR_und`).
    pub r_und: [u32; 3],
    /// Currently executing instruction word (or 16-bit Thumb opcode in lower half).
    pub cur_instr: u32,
    /// 2-stage instruction prefetch pipeline.
    pub next_instr: [u32; 2],
    /// Exception vector base (`0xFFFF_0000` on ARM9, `0x0000_0000` on ARM7).
    pub exception_base: u32,
    /// Cached Thumb-mode bit (`(cpsr & 0x20) != 0`), separated from `cpsr` to avoid
    /// store-to-load forwarding stalls after flag-setting ALU instructions.
    pub thumb: bool,
}

impl ArmState {
    /// Creates a new state for `num` (`0` = ARM9, `1` = ARM7).
    #[must_use]
    pub fn new(num: u8) -> Self {
        Self {
            num,
            cycles: 0,
            halted: 0,
            code_region: 0,
            code_cycles: 0,
            data_region: 0,
            data_cycles: 0,
            r: [0; 16],
            cpsr: 0x0000_00D3,
            r_fiq: [0, 0, 0, 0, 0, 0, 0, 0x10],
            r_svc: [0, 0, 0x10],
            r_abt: [0, 0, 0x10],
            r_irq: [0, 0, 0x10],
            r_und: [0, 0, 0x10],
            cur_instr: 0,
            next_instr: [0; 2],
            exception_base: if num != 0 { 0x0000_0000 } else { 0xFFFF_0000 },
            thumb: false,
        }
    }

    /// Resets registers and mode state (caller must invoke `jump_to(exception_base)`).
    pub fn reset_regs(&mut self) {
        self.cycles = 0;
        self.halted = 0;
        self.r = [0; 16];
        self.cpsr = 0x0000_00D3;
        self.thumb = false;
        self.r_fiq = [0, 0, 0, 0, 0, 0, 0, 0x10];
        self.r_svc = [0, 0, 0x10];
        self.r_abt = [0, 0, 0x10];
        self.r_irq = [0, 0, 0x10];
        self.r_und = [0, 0, 0x10];
        self.exception_base = if self.num != 0 { 0x0000_0000 } else { 0xFFFF_0000 };
    }

    /// Sets halt level (a soft stop `2` never overrides a hard halt `1`).
    #[inline]
    pub fn halt(&mut self, level: u8) {
        if level == 2 && self.halted == 1 {
            return;
        }
        self.halted = level;
    }

    /// Tests an ARM condition code against current `CPSR` flags.
    #[inline(always)]
    #[must_use]
    pub fn check_condition(&self, code: u32) -> bool {
        if code == 0xE {
            return true;
        }
        (CONDITION_TABLE[(code & 0xF) as usize] & (1u16 << (self.cpsr >> 28))) != 0
    }

    /// Updates the carry flag (`C`, bit 29).
    #[inline(always)]
    pub fn set_c(&mut self, c: bool) {
        self.cpsr = (self.cpsr & !0x2000_0000) | (u32::from(c) << 29);
    }

    /// Updates negative (`N`, bit 31) and zero (`Z`, bit 30) flags.
    #[inline(always)]
    pub fn set_nz(&mut self, n: bool, z: bool) {
        self.cpsr = (self.cpsr & !0xC000_0000) | (u32::from(n) << 31) | (u32::from(z) << 30);
    }

    /// Updates `N`, `Z`, `C`, and `V` flags.
    #[inline(always)]
    pub fn set_nzcv(&mut self, n: bool, z: bool, c: bool, v: bool) {
        self.cpsr = (self.cpsr & !0xF000_0000)
            | (u32::from(n) << 31)
            | (u32::from(z) << 30)
            | (u32::from(c) << 29)
            | (u32::from(v) << 28);
    }

    /// Swaps banked registers when transitioning between ARM processor modes.
    pub fn swap_banks(&mut self, old_mode: u32, new_mode: u32) {
        let old_m = old_mode & 0x1F;
        let new_m = new_mode & 0x1F;
        if old_m == new_m {
            return;
        }

        match old_m {
            0x11 => {
                for i in 0..7 {
                    std::mem::swap(&mut self.r[8 + i], &mut self.r_fiq[i]);
                }
            }
            0x12 => {
                std::mem::swap(&mut self.r[13], &mut self.r_irq[0]);
                std::mem::swap(&mut self.r[14], &mut self.r_irq[1]);
            }
            0x13 => {
                std::mem::swap(&mut self.r[13], &mut self.r_svc[0]);
                std::mem::swap(&mut self.r[14], &mut self.r_svc[1]);
            }
            0x17 => {
                std::mem::swap(&mut self.r[13], &mut self.r_abt[0]);
                std::mem::swap(&mut self.r[14], &mut self.r_abt[1]);
            }
            0x1B => {
                std::mem::swap(&mut self.r[13], &mut self.r_und[0]);
                std::mem::swap(&mut self.r[14], &mut self.r_und[1]);
            }
            _ => {}
        }

        match new_m {
            0x11 => {
                for i in 0..7 {
                    std::mem::swap(&mut self.r[8 + i], &mut self.r_fiq[i]);
                }
            }
            0x12 => {
                std::mem::swap(&mut self.r[13], &mut self.r_irq[0]);
                std::mem::swap(&mut self.r[14], &mut self.r_irq[1]);
            }
            0x13 => {
                std::mem::swap(&mut self.r[13], &mut self.r_svc[0]);
                std::mem::swap(&mut self.r[14], &mut self.r_svc[1]);
            }
            0x17 => {
                std::mem::swap(&mut self.r[13], &mut self.r_abt[0]);
                std::mem::swap(&mut self.r[14], &mut self.r_abt[1]);
            }
            0x1B => {
                std::mem::swap(&mut self.r[13], &mut self.r_und[0]);
                std::mem::swap(&mut self.r[14], &mut self.r_und[1]);
            }
            _ => {}
        }
    }

    /// Reads the current mode's `SPSR`, or returns `None` in User/System/invalid modes.
    #[inline]
    #[must_use]
    pub fn spsr(&self) -> Option<u32> {
        match self.cpsr & 0x1F {
            0x11 => Some(self.r_fiq[7]),
            0x12 => Some(self.r_irq[2]),
            0x13 => Some(self.r_svc[2]),
            0x14..=0x17 => Some(self.r_abt[2]),
            0x18..=0x1B => Some(self.r_und[2]),
            _ => None,
        }
    }

    /// Mutable access to the current mode's `SPSR`.
    #[inline]
    pub fn spsr_mut(&mut self) -> Option<&mut u32> {
        match self.cpsr & 0x1F {
            0x11 => Some(&mut self.r_fiq[7]),
            0x12 => Some(&mut self.r_irq[2]),
            0x13 => Some(&mut self.r_svc[2]),
            0x14..=0x17 => Some(&mut self.r_abt[2]),
            0x18..=0x1B => Some(&mut self.r_und[2]),
            _ => None,
        }
    }
}

/// Unified CPU interface implemented by [`Arm9`] and [`Arm7`] so all ARM/Thumb
/// instruction handlers compile statically for each core.
pub trait ArmCore {
    /// Immutable access to architectural state.
    fn state(&self) -> &ArmState;
    /// Mutable access to architectural state.
    fn state_mut(&mut self) -> &mut ArmState;
    /// Returns `true` for ARM9 (ARMv5TE) and `false` for ARM7 (ARMv4T).
    fn is_arm9(&self) -> bool;

    /// Switches processor mode (updating ARM9 PU map when `!phony`).
    fn update_mode(&mut self, old_mode: u32, new_mode: u32, phony: bool);
    /// Restores `CPSR` from `SPSR` and updates mode.
    fn restore_cpsr(&mut self) {
        let old_cpsr = self.state().cpsr;
        if let Some(spsr) = self.state().spsr() {
            self.state_mut().cpsr = spsr;
        }
        self.state_mut().cpsr |= 0x0000_0010;
        let new_cpsr = self.state().cpsr;
        self.update_mode(old_cpsr, new_cpsr, false);
    }

    /// Branches to `addr` (switching ARM/Thumb via bit 0, optionally restoring `CPSR`).
    fn jump_to<B: ArmBus>(&mut self, bus: &mut B, addr: u32, restore_cpsr: bool);

    /// Triggers an IRQ exception if `CPSR.I == 0`.
    fn trigger_irq<B: ArmBus>(&mut self, bus: &mut B) {
        if (self.state().cpsr & 0x80) != 0 {
            return;
        }
        let old_cpsr = self.state().cpsr;
        let new_cpsr = (old_cpsr & !0xFF) | 0xD2;
        self.state_mut().cpsr = new_cpsr;
        self.update_mode(old_cpsr, new_cpsr, false);
        self.state_mut().r_irq[2] = old_cpsr;
        let lr = self.state().r[15].wrapping_add(if (old_cpsr & 0x20) != 0 { 2 } else { 0 });
        self.state_mut().r[14] = lr;
        let vec = self.state().exception_base.wrapping_add(0x18);
        self.jump_to(bus, vec, false);
    }

    /// 8-bit data read with CPU timing updates.
    fn data_read8<B: ArmBus>(&mut self, bus: &mut B, addr: u32) -> u32;
    /// 16-bit data read with CPU timing updates.
    fn data_read16<B: ArmBus>(&mut self, bus: &mut B, addr: u32) -> u32;
    /// 32-bit non-sequential data read with CPU timing updates.
    fn data_read32<B: ArmBus>(&mut self, bus: &mut B, addr: u32) -> u32;
    /// 32-bit sequential data read (accumulates into `data_cycles`).
    fn data_read32_s<B: ArmBus>(&mut self, bus: &mut B, addr: u32) -> u32;
    /// 8-bit data write with CPU timing updates.
    fn data_write8<B: ArmBus>(&mut self, bus: &mut B, addr: u32, val: u8);
    /// 16-bit data write with CPU timing updates.
    fn data_write16<B: ArmBus>(&mut self, bus: &mut B, addr: u32, val: u16);
    /// 32-bit non-sequential data write with CPU timing updates.
    fn data_write32<B: ArmBus>(&mut self, bus: &mut B, addr: u32, val: u32);
    /// 32-bit sequential data write (accumulates into `data_cycles`).
    fn data_write32_s<B: ArmBus>(&mut self, bus: &mut B, addr: u32, val: u32);

    /// Adds code-only instruction cycles.
    fn add_cycles_c<B: ArmBus>(&mut self, bus: &B);
    /// Adds code + internal instruction cycles.
    fn add_cycles_ci<B: ArmBus>(&mut self, bus: &B, num_i: i32);
    /// Adds code + data + internal instruction cycles (`LDR`/`LDM`/`SWP`).
    fn add_cycles_cdi<B: ArmBus>(&mut self, bus: &B);
    /// Adds code + data instruction cycles (`STR`/`STM`).
    fn add_cycles_cd<B: ArmBus>(&mut self, bus: &B);

    /// Fast contiguous aligned multi-word load for `LDM`/`POP` (returns `false` to use per-word path).
    #[inline(always)]
    fn try_burst_read32<B: ArmBus>(&mut self, _bus: &mut B, _addr: u32, _mask: u32) -> bool {
        false
    }

    /// Fast contiguous aligned multi-word store for `STM`/`PUSH` (returns `false` to use per-word path).
    #[inline(always)]
    fn try_burst_write32<B: ArmBus>(&mut self, _bus: &mut B, _addr: u32, _mask: u32) -> bool {
        false
    }

    /// Writes a CP15 register (ARM9 only).
    fn cp15_write<B: ArmBus>(&mut self, _bus: &B, _id: u32, _val: u32) {}
    /// Reads a CP15 register (ARM9 only).
    fn cp15_read(&self, _id: u32) -> u32 {
        0
    }
}

/// Execution backend selector for ARM9 and ARM7 CPUs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CpuBackend {
    /// Cycle-accurate ARM9/ARM7 interpreter matching melonDS (standard build).
    #[default]
    Interpreter,
    /// Optional Cranelift block recompiler (`dsemu-jit`).
    Jit,
}

/// Pluggable JIT execution backend for ARM9 and ARM7 (implemented by `dsemu-jit`).
pub trait CpuJitBackend {
    /// Executes ARM9 until `bus.cpu_timestamp(0) >= bus.cpu_target(0)` or halted.
    fn execute_arm9(&mut self, arm9: &mut Arm9, bus: &mut crate::bus::Bus);
    /// Executes ARM7 until `bus.cpu_timestamp(1) >= bus.cpu_target(1)` or halted.
    fn execute_arm7(&mut self, arm7: &mut Arm7, bus: &mut crate::bus::Bus);
    /// Flushes all compiled code caches (called on reset or savestate load).
    fn invalidate_all(&mut self);
}
