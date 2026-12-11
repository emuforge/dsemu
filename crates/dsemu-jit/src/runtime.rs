//! Low-level JIT runtime: `JitCtx` ABI, `CodeMemory` heap, `extern "C"` bus/interpreter helpers,
//! and compiled block invocation (`#![allow(unsafe_code)]` isolated to this module).
#![allow(unsafe_code)]

use dsemu_core::arm::{Arm7, Arm9, ArmBus, ArmCore, ArmState, branch, decode};
use dsemu_core::bus::Bus;
use forge_jit_memory::CodeMemory;

use crate::cache::{FastMemPage, L1Entry};

/// Opaque entry pointer to a compiled `CallConv::Tail` ARM9 / ARM7 basic block.
pub(crate) type BlockPtr = *const u8;

/// Signature of the single C-to-Tail trampoline compiled once at JIT initialization.
pub(crate) type TrampolineFn = unsafe extern "C" fn(*mut JitCtx, BlockPtr);

/// Default executable code heap size (64 MiB).
pub(crate) const DEFAULT_HEAP_BYTES: usize = 64 * 1024 * 1024;

/// Dual-mapped W^X code heap backed by `forge-jit-memory`.
pub(crate) struct CodeHeap {
    memory: CodeMemory,
}

impl CodeHeap {
    /// Reserves `size` bytes of executable code memory, or returns `None` on unsupported platforms.
    pub(crate) fn new(size: usize) -> Option<Self> {
        Some(Self { memory: CodeMemory::new(size).ok()? })
    }

    /// Copies compiled `CallConv::Tail` machine code into the heap aligned to 16 bytes.
    pub(crate) fn push_block(&mut self, code: &[u8]) -> Option<BlockPtr> {
        self.memory.align(16);
        self.memory.push(code)
    }

    /// Copies the C-ABI trampoline into the heap and returns its callable function pointer.
    pub(crate) fn push_trampoline(&mut self, code: &[u8]) -> Option<TrampolineFn> {
        self.memory.align(16);
        let ptr = self.memory.push(code)?;
        // SAFETY: `ptr` points to 16-byte aligned machine code emitted by Cranelift with
        // `TrampolineFn`'s exact C ABI signature, synchronized for instruction fetch by `CodeMemory::push`.
        let func: TrampolineFn = unsafe { std::mem::transmute::<*const u8, TrampolineFn>(ptr) };
        Some(func)
    }

    /// Returns how many bytes of the heap have been allocated.
    #[inline]
    pub(crate) fn used(&self) -> usize {
        self.memory.used()
    }
}

/// Table of `extern "C"` slow-path and fallback callbacks referenced from compiled JIT code.
#[repr(C)]
pub(crate) struct HelperTable {
    /// Slow-path 8-bit data read (adds cycles + syncs `ctx.ts`, sets `force_exit` on event/abort).
    pub read8: extern "C" fn(*mut JitCtx, u32, i32) -> u32,
    /// Slow-path 16-bit data read (adds cycles + syncs `ctx.ts`, sets `force_exit` on event/abort).
    pub read16: extern "C" fn(*mut JitCtx, u32, i32) -> u32,
    /// Slow-path 32-bit data read (adds cycles + syncs `ctx.ts`, sets `force_exit` on event/abort).
    pub read32: extern "C" fn(*mut JitCtx, u32, i32) -> u32,
    /// Slow-path 8-bit data write (adds cycles + syncs `ctx.ts`, sets `force_exit` on event/abort).
    pub write8: extern "C" fn(*mut JitCtx, u32, u32, i32),
    /// Slow-path 16-bit data write (adds cycles + syncs `ctx.ts`, sets `force_exit` on event/abort).
    pub write16: extern "C" fn(*mut JitCtx, u32, u32, i32),
    /// Slow-path 32-bit data write (adds cycles + syncs `ctx.ts`, sets `force_exit` on event/abort).
    pub write32: extern "C" fn(*mut JitCtx, u32, u32, i32),
    /// Branches via `ArmCore::jump_to(bus, addr, restore_cpsr != 0)` and updates `ctx.ts`.
    pub jump_to: extern "C" fn(*mut JitCtx, u32, u32),
    /// Executes one full ARM instruction via `dsemu-core`'s interpreter (`instr`, `pf`, `code_cycles`).
    pub interp_arm: extern "C" fn(*mut JitCtx, u32, u32, i32),
    /// Executes one full Thumb instruction via `dsemu-core`'s interpreter (`instr`, `pf`, `code_cycles`).
    pub interp_thumb: extern "C" fn(*mut JitCtx, u32, u32, i32),
    /// Cold helper called when an inline fast-path store hits a Main RAM or ARM7 WRAM code page.
    pub smc_mark: extern "C" fn(*mut JitCtx, u32, u32),
}

/// Execution context passed as argument 0 (`*mut JitCtx`) to every compiled block.
#[repr(C)]
pub(crate) struct JitCtx {
    /// Pointer to `Arm9::state` or `Arm7::state`.
    pub state: *mut ArmState,
    /// Opaque pointer to `Arm9` or `Arm7`.
    pub cpu: *mut u8,
    /// Pointer to `Bus`.
    pub bus: *mut Bus,
    /// Pointer to 4 MB Main RAM (`bus.main_ram`).
    pub main_ram: *mut u8,
    /// Pointer to 16 KB ARM9 DTCM (`arm9.dtcm`, null on ARM7).
    pub dtcm: *mut u8,
    /// Pointer to 32 KB ARM9 ITCM (`arm9.itcm`, null on ARM7).
    pub itcm: *mut u8,
    /// Pointer to `arm9.region_code_cycles` (null on ARM7).
    pub rcc_ptr: *mut i32,
    /// Pointer to 64 KB ARM7 private WRAM (`bus.arm7_wram`).
    pub arm7_wram: *mut u8,
    /// Pointer to 32 KB Shared WRAM (`bus.shared_wram`).
    pub shared_wram: *mut u8,
    /// Pointer to `[u64; 64]` bitmask of 1 KB Main RAM pages containing compiled code.
    pub has_code_main: *const u64,
    /// Pointer to `bus.cpu_event_mask[cpu_id]`.
    pub event_mask: *const u8,
    /// Pointer to static `HelperTable` for this CPU.
    pub helpers: *const HelperTable,
    /// Pointer to this CPU's direct-mapped L1 block table (`arm9_l1` or `arm7_l1`) for tail-call chaining.
    pub l1: *const L1Entry,
    /// Pointer to ARM9 16 KB FastMem read LUT (`arm9_rd_lut`, null on ARM7).
    pub rd_lut: *const FastMemPage,
    /// Pointer to ARM9 16 KB FastMem write LUT (`arm9_wr_lut`, null on ARM7).
    pub wr_lut: *const FastMemPage,
    /// Bitmask of 1 KB ARM7 WRAM pages containing compiled code.
    pub has_code_wram7: u64,
    /// Current CPU timestamp (ARM9: 67 MHz ticks, ARM7: 33 MHz ticks).
    pub ts: u64,
    /// Current slice target timestamp.
    pub target: u64,
    /// Bitmask of 1 KB Shared WRAM pages containing compiled code.
    pub has_code_swram: u32,
    /// Non-zero when a slow-path call, self-modifying write, abort, or event requests block exit.
    pub force_exit: u32,
    /// Snapshot of `bus.wram_cnt` when entering ARM9 execution (forces exit on `WRAMCNT` write).
    pub wram_cnt: u8,
}

/// Calls a compiled `CallConv::Tail` block chain through the C-to-Tail `trampoline`.
#[inline(always)]
pub(crate) fn invoke_block(trampoline: TrampolineFn, func: BlockPtr, ctx: &mut JitCtx) {
    // SAFETY: `trampoline` bridges the platform C ABI to `CallConv::Tail`, `func` was compiled by
    // `DsemuJit` for this CPU's `JitCtx` layout, and all pointers inside `ctx` remain valid.
    unsafe { trampoline(ctx as *mut JitCtx, func) };
}

pub(crate) static ARM9_HELPERS: HelperTable = HelperTable {
    read8: arm9_read8_helper,
    read16: arm9_read16_helper,
    read32: arm9_read32_helper,
    write8: arm9_write8_helper,
    write16: arm9_write16_helper,
    write32: arm9_write32_helper,
    jump_to: arm9_jump_to_helper,
    interp_arm: arm9_interp_arm_helper,
    interp_thumb: arm9_interp_thumb_helper,
    smc_mark: smc_mark_helper,
};

pub(crate) static ARM7_HELPERS: HelperTable = HelperTable {
    read8: arm7_read8_helper,
    read16: arm7_read16_helper,
    read32: arm7_read32_helper,
    write8: arm7_write8_helper,
    write16: arm7_write16_helper,
    write32: arm7_write32_helper,
    jump_to: arm7_jump_to_helper,
    interp_arm: arm7_interp_arm_helper,
    interp_thumb: arm7_interp_thumb_helper,
    smc_mark: smc_mark_helper,
};

/// Cold self-modifying-code notification: `region == 1` => Main RAM, `2` => Shared WRAM, `4` => ARM7 WRAM.
extern "C" fn smc_mark_helper(ctx_ptr: *mut JitCtx, addr: u32, region: u32) {
    // SAFETY: Called from compiled block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let bus = &mut *ctx.bus;
        if region == 1 {
            let page = ((addr & dsemu_core::bus::MAIN_RAM_MASK) >> 10) as usize;
            let wi = page >> 6;
            bus.code_dirty_main[wi] |= 1u64 << (page & 63);
            bus.code_dirty_main_summary |= 1u64 << wi;
            bus.code_dirty_regions |= 1;
        } else if region == 2 {
            // `addr` is already the physical offset within Shared WRAM (`0..32768`).
            let page = ((addr as usize) & (dsemu_core::bus::SHARED_WRAM_SIZE - 1)) >> 10;
            bus.code_dirty_swram |= 1u32 << page;
            bus.code_dirty_regions |= 2;
        } else {
            let page = ((addr as usize) & (dsemu_core::bus::ARM7_WRAM_SIZE - 1)) >> 10;
            bus.code_dirty_wram7 |= 1u64 << page;
            bus.code_dirty_regions |= 4;
        }
        ctx.force_exit = 1;
    }
}

#[inline(always)]
unsafe fn finish_arm9_helper(ctx: &mut JitCtx, arm9: &mut Arm9, bus: &mut Bus, saved_r15: u32) {
    let ts = ctx.ts.wrapping_add(arm9.state.cycles as i64 as u64);
    arm9.state.cycles = 0;
    ctx.ts = ts;
    bus.cpu_timestamp[0] = ts;
    ctx.target = bus.cpu_target[0];
    let ev = bus.cpu_event_mask[0];
    let active_ev = ((ev & 1) != 0 && (arm9.state.cpsr & 0x80) == 0)
        || (ev & !1) != 0
        || arm9.state.halted != 0;
    if arm9.state.r[15] != saved_r15 {
        // Data abort changed PC and processor mode: exit immediately without clobbering `rd`/`r15`.
        ctx.force_exit = 2;
    } else if active_ev
        || bus.code_dirty_regions != 0
        || arm9.itcm_dirty != 0
        || bus.wram_cnt != ctx.wram_cnt
    {
        // Event, halt, WRAMCNT change, or self-modifying write: finish current instruction then exit.
        ctx.force_exit = 1;
    }
}

#[inline(always)]
unsafe fn finish_arm7_helper(ctx: &mut JitCtx, arm7: &mut Arm7, bus: &mut Bus, saved_r15: u32) {
    let ts = ctx.ts.wrapping_add(arm7.state.cycles as i64 as u64);
    arm7.state.cycles = 0;
    ctx.ts = ts;
    bus.cpu_timestamp[1] = ts;
    ctx.target = bus.cpu_target[1];
    let ev = bus.cpu_event_mask[1];
    let active_ev = ((ev & 1) != 0 && (arm7.state.cpsr & 0x80) == 0)
        || (ev & !1) != 0
        || arm7.state.halted != 0;
    if arm7.state.r[15] != saved_r15 {
        ctx.force_exit = 2;
    } else if active_ev || bus.code_dirty_regions != 0 {
        ctx.force_exit = 1;
    }
}

extern "C" fn arm9_read8_helper(ctx_ptr: *mut JitCtx, addr: u32, code_cycles: i32) -> u32 {
    // SAFETY: Called from compiled ARM9 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm9 = &mut *(ctx.cpu.cast::<Arm9>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[0] = ctx.ts;
        let saved_r15 = arm9.state.r[15];
        arm9.state.code_cycles = code_cycles;
        let val = arm9.data_read8(bus, addr);
        arm9.add_cycles_cdi(bus);
        finish_arm9_helper(ctx, arm9, bus, saved_r15);
        val
    }
}

extern "C" fn arm9_read16_helper(ctx_ptr: *mut JitCtx, addr: u32, code_cycles: i32) -> u32 {
    // SAFETY: Called from compiled ARM9 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm9 = &mut *(ctx.cpu.cast::<Arm9>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[0] = ctx.ts;
        let saved_r15 = arm9.state.r[15];
        arm9.state.code_cycles = code_cycles;
        let val = arm9.data_read16(bus, addr);
        arm9.add_cycles_cdi(bus);
        finish_arm9_helper(ctx, arm9, bus, saved_r15);
        val
    }
}

extern "C" fn arm9_read32_helper(ctx_ptr: *mut JitCtx, addr: u32, code_cycles: i32) -> u32 {
    // SAFETY: Called from compiled ARM9 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm9 = &mut *(ctx.cpu.cast::<Arm9>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[0] = ctx.ts;
        let saved_r15 = arm9.state.r[15];
        arm9.state.code_cycles = code_cycles;
        let val = arm9.data_read32(bus, addr);
        arm9.add_cycles_cdi(bus);
        finish_arm9_helper(ctx, arm9, bus, saved_r15);
        val
    }
}

extern "C" fn arm9_write8_helper(ctx_ptr: *mut JitCtx, addr: u32, val: u32, code_cycles: i32) {
    // SAFETY: Called from compiled ARM9 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm9 = &mut *(ctx.cpu.cast::<Arm9>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[0] = ctx.ts;
        let saved_r15 = arm9.state.r[15];
        arm9.state.code_cycles = code_cycles;
        arm9.data_write8(bus, addr, val as u8);
        arm9.add_cycles_cd(bus);
        finish_arm9_helper(ctx, arm9, bus, saved_r15);
    }
}

extern "C" fn arm9_write16_helper(ctx_ptr: *mut JitCtx, addr: u32, val: u32, code_cycles: i32) {
    // SAFETY: Called from compiled ARM9 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm9 = &mut *(ctx.cpu.cast::<Arm9>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[0] = ctx.ts;
        let saved_r15 = arm9.state.r[15];
        arm9.state.code_cycles = code_cycles;
        arm9.data_write16(bus, addr, val as u16);
        arm9.add_cycles_cd(bus);
        finish_arm9_helper(ctx, arm9, bus, saved_r15);
    }
}

extern "C" fn arm9_write32_helper(ctx_ptr: *mut JitCtx, addr: u32, val: u32, code_cycles: i32) {
    // SAFETY: Called from compiled ARM9 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm9 = &mut *(ctx.cpu.cast::<Arm9>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[0] = ctx.ts;
        let saved_r15 = arm9.state.r[15];
        arm9.state.code_cycles = code_cycles;
        arm9.data_write32(bus, addr, val);
        arm9.add_cycles_cd(bus);
        finish_arm9_helper(ctx, arm9, bus, saved_r15);
    }
}

extern "C" fn arm9_jump_to_helper(ctx_ptr: *mut JitCtx, addr: u32, restore_cpsr: u32) {
    // SAFETY: Called from compiled ARM9 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm9 = &mut *(ctx.cpu.cast::<Arm9>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[0] = ctx.ts;
        arm9.jump_to(bus, addr, restore_cpsr != 0);
        let ts = ctx.ts.wrapping_add(arm9.state.cycles as i64 as u64);
        arm9.state.cycles = 0;
        ctx.ts = ts;
        bus.cpu_timestamp[0] = ts;
        ctx.target = bus.cpu_target[0];
        let ev = bus.cpu_event_mask[0];
        if ((ev & 1) != 0 && (arm9.state.cpsr & 0x80) == 0)
            || (ev & !1) != 0
            || arm9.state.halted != 0
        {
            ctx.force_exit = 1;
        }
    }
}

extern "C" fn arm9_interp_arm_helper(ctx_ptr: *mut JitCtx, instr: u32, pf: u32, code_cycles: i32) {
    // SAFETY: Called from compiled ARM9 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm9 = &mut *(ctx.cpu.cast::<Arm9>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[0] = ctx.ts;
        arm9.state.r[15] = pf;
        let prev_cp15 = arm9.cp15_epoch;
        arm9.state.cur_instr = instr;
        arm9.state.code_cycles = code_cycles;
        if (instr & 0xF000_0000) == 0xE000_0000 || arm9.state.check_condition(instr >> 28) {
            let icode = ((instr >> 4) & 0xF) | ((instr >> 16) & 0xFF0);
            decode::exec_arm(arm9, bus, icode);
        } else if (instr & 0xFE00_0000) == 0xFA00_0000 {
            branch::a_blx_imm(arm9, bus);
        } else {
            arm9.state.cycles += code_cycles;
        }
        let ts = ctx.ts.wrapping_add(arm9.state.cycles as i64 as u64);
        arm9.state.cycles = 0;
        ctx.ts = ts;
        bus.cpu_timestamp[0] = ts;
        ctx.target = bus.cpu_target[0];
        let ev = bus.cpu_event_mask[0];
        let active_ev = ((ev & 1) != 0 && (arm9.state.cpsr & 0x80) == 0)
            || (ev & !1) != 0
            || arm9.state.halted != 0;
        if active_ev
            || arm9.state.r[15] != pf
            || arm9.state.thumb
            || bus.code_dirty_regions != 0
            || arm9.itcm_dirty != 0
            || arm9.cp15_epoch != prev_cp15
        {
            ctx.force_exit = 1;
        }
    }
}

extern "C" fn arm9_interp_thumb_helper(
    ctx_ptr: *mut JitCtx,
    instr: u32,
    pf: u32,
    code_cycles: i32,
) {
    // SAFETY: Called from compiled ARM9 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm9 = &mut *(ctx.cpu.cast::<Arm9>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[0] = ctx.ts;
        arm9.state.r[15] = pf;
        arm9.state.cur_instr = instr;
        arm9.state.code_cycles = code_cycles;
        decode::exec_thumb(arm9, bus, (instr >> 6) & 0x3FF);
        let ts = ctx.ts.wrapping_add(arm9.state.cycles as i64 as u64);
        arm9.state.cycles = 0;
        ctx.ts = ts;
        bus.cpu_timestamp[0] = ts;
        ctx.target = bus.cpu_target[0];
        let ev = bus.cpu_event_mask[0];
        let active_ev = ((ev & 1) != 0 && (arm9.state.cpsr & 0x80) == 0)
            || (ev & !1) != 0
            || arm9.state.halted != 0;
        if active_ev
            || arm9.state.r[15] != pf
            || !arm9.state.thumb
            || bus.code_dirty_regions != 0
            || arm9.itcm_dirty != 0
        {
            ctx.force_exit = 1;
        }
    }
}

extern "C" fn arm7_read8_helper(ctx_ptr: *mut JitCtx, addr: u32, _code_cycles: i32) -> u32 {
    // SAFETY: Called from compiled ARM7 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm7 = &mut *(ctx.cpu.cast::<Arm7>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[1] = ctx.ts;
        let saved_r15 = arm7.state.r[15];
        let val = arm7.data_read8(bus, addr);
        arm7.add_cycles_cdi(bus);
        finish_arm7_helper(ctx, arm7, bus, saved_r15);
        val
    }
}

extern "C" fn arm7_read16_helper(ctx_ptr: *mut JitCtx, addr: u32, _code_cycles: i32) -> u32 {
    // SAFETY: Called from compiled ARM7 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm7 = &mut *(ctx.cpu.cast::<Arm7>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[1] = ctx.ts;
        let saved_r15 = arm7.state.r[15];
        let val = arm7.data_read16(bus, addr);
        arm7.add_cycles_cdi(bus);
        finish_arm7_helper(ctx, arm7, bus, saved_r15);
        val
    }
}

extern "C" fn arm7_read32_helper(ctx_ptr: *mut JitCtx, addr: u32, _code_cycles: i32) -> u32 {
    // SAFETY: Called from compiled ARM7 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm7 = &mut *(ctx.cpu.cast::<Arm7>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[1] = ctx.ts;
        let saved_r15 = arm7.state.r[15];
        let val = arm7.data_read32(bus, addr);
        arm7.add_cycles_cdi(bus);
        finish_arm7_helper(ctx, arm7, bus, saved_r15);
        val
    }
}

extern "C" fn arm7_write8_helper(ctx_ptr: *mut JitCtx, addr: u32, val: u32, _code_cycles: i32) {
    // SAFETY: Called from compiled ARM7 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm7 = &mut *(ctx.cpu.cast::<Arm7>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[1] = ctx.ts;
        let saved_r15 = arm7.state.r[15];
        arm7.data_write8(bus, addr, val as u8);
        arm7.add_cycles_cd(bus);
        finish_arm7_helper(ctx, arm7, bus, saved_r15);
    }
}

extern "C" fn arm7_write16_helper(ctx_ptr: *mut JitCtx, addr: u32, val: u32, _code_cycles: i32) {
    // SAFETY: Called from compiled ARM7 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm7 = &mut *(ctx.cpu.cast::<Arm7>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[1] = ctx.ts;
        let saved_r15 = arm7.state.r[15];
        arm7.data_write16(bus, addr, val as u16);
        arm7.add_cycles_cd(bus);
        finish_arm7_helper(ctx, arm7, bus, saved_r15);
    }
}

extern "C" fn arm7_write32_helper(ctx_ptr: *mut JitCtx, addr: u32, val: u32, _code_cycles: i32) {
    // SAFETY: Called from compiled ARM7 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm7 = &mut *(ctx.cpu.cast::<Arm7>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[1] = ctx.ts;
        let saved_r15 = arm7.state.r[15];
        arm7.data_write32(bus, addr, val);
        arm7.add_cycles_cd(bus);
        finish_arm7_helper(ctx, arm7, bus, saved_r15);
    }
}

extern "C" fn arm7_jump_to_helper(ctx_ptr: *mut JitCtx, addr: u32, restore_cpsr: u32) {
    // SAFETY: Called from compiled ARM7 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm7 = &mut *(ctx.cpu.cast::<Arm7>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[1] = ctx.ts;
        arm7.jump_to(bus, addr, restore_cpsr != 0);
        let ts = ctx.ts.wrapping_add(arm7.state.cycles as i64 as u64);
        arm7.state.cycles = 0;
        ctx.ts = ts;
        bus.cpu_timestamp[1] = ts;
        ctx.target = bus.cpu_target[1];
        let ev = bus.cpu_event_mask[1];
        if ((ev & 1) != 0 && (arm7.state.cpsr & 0x80) == 0)
            || (ev & !1) != 0
            || arm7.state.halted != 0
        {
            ctx.force_exit = 1;
        }
    }
}

extern "C" fn arm7_interp_arm_helper(ctx_ptr: *mut JitCtx, instr: u32, pf: u32, _code_cycles: i32) {
    // SAFETY: Called from compiled ARM7 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm7 = &mut *(ctx.cpu.cast::<Arm7>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[1] = ctx.ts;
        arm7.state.r[15] = pf;
        arm7.state.cur_instr = instr;
        if (instr & 0xF000_0000) == 0xE000_0000 || arm7.state.check_condition(instr >> 28) {
            let icode = ((instr >> 4) & 0xF) | ((instr >> 16) & 0xFF0);
            decode::exec_arm(arm7, bus, icode);
        } else {
            arm7.state.cycles += i32::from(arm7.code_timings[3]);
        }
        let ts = ctx.ts.wrapping_add(arm7.state.cycles as i64 as u64);
        arm7.state.cycles = 0;
        ctx.ts = ts;
        bus.cpu_timestamp[1] = ts;
        ctx.target = bus.cpu_target[1];
        let ev = bus.cpu_event_mask[1];
        let active_ev = ((ev & 1) != 0 && (arm7.state.cpsr & 0x80) == 0)
            || (ev & !1) != 0
            || arm7.state.halted != 0;
        if active_ev || arm7.state.r[15] != pf || arm7.state.thumb || bus.code_dirty_regions != 0 {
            ctx.force_exit = 1;
        }
    }
}

extern "C" fn arm7_interp_thumb_helper(
    ctx_ptr: *mut JitCtx,
    instr: u32,
    pf: u32,
    _code_cycles: i32,
) {
    // SAFETY: Called from compiled ARM7 block with valid `JitCtx` pointers.
    unsafe {
        let ctx = &mut *ctx_ptr;
        let arm7 = &mut *(ctx.cpu.cast::<Arm7>());
        let bus = &mut *ctx.bus;
        bus.cpu_timestamp[1] = ctx.ts;
        arm7.state.r[15] = pf;
        arm7.state.cur_instr = instr;
        decode::exec_thumb(arm7, bus, (instr >> 6) & 0x3FF);
        let ts = ctx.ts.wrapping_add(arm7.state.cycles as i64 as u64);
        arm7.state.cycles = 0;
        ctx.ts = ts;
        bus.cpu_timestamp[1] = ts;
        ctx.target = bus.cpu_target[1];
        let ev = bus.cpu_event_mask[1];
        let active_ev = ((ev & 1) != 0 && (arm7.state.cpsr & 0x80) == 0)
            || (ev & !1) != 0
            || arm7.state.halted != 0;
        if active_ev || arm7.state.r[15] != pf || !arm7.state.thumb || bus.code_dirty_regions != 0 {
            ctx.force_exit = 1;
        }
    }
}

/// Steps one ARM9 instruction via the interpreter (used when executing outside JIT-cached regions).
#[inline]
pub(crate) fn step_arm9_interp(arm9: &mut Arm9, bus: &mut Bus, ts: &mut u64) {
    if arm9.state.thumb {
        let cur_pc = arm9.state.r[15].wrapping_sub(2);
        let pf = cur_pc.wrapping_add(4);
        arm9.state.r[15] = pf;
        let instr = if cur_pc < arm9.itcm_size {
            let off = (cur_pc as usize) & (dsemu_core::arm::arm9::ITCM_PHYSICAL_SIZE - 2);
            u32::from(u16::from_le_bytes([arm9.itcm[off], arm9.itcm[off + 1]]))
        } else {
            u32::from(bus.arm9_read16(cur_pc))
        };
        arm9.state.cur_instr = instr;
        arm9.state.code_cycles = if (pf & 0x2) != 0 {
            0
        } else if pf < arm9.itcm_size {
            1
        } else if arm9.region_code_cycles == 0xFF {
            1 + (i32::from((pf & 0x1F) == 0) << 1)
        } else {
            arm9.region_code_cycles
        };
        decode::exec_thumb(arm9, bus, (instr >> 6) & 0x3FF);
    } else {
        let cur_pc = arm9.state.r[15].wrapping_sub(4);
        let pf = cur_pc.wrapping_add(8);
        arm9.state.r[15] = pf;
        let instr = if cur_pc < arm9.itcm_size {
            let off = (cur_pc as usize) & (dsemu_core::arm::arm9::ITCM_PHYSICAL_SIZE - 4);
            u32::from_le_bytes([
                arm9.itcm[off],
                arm9.itcm[off + 1],
                arm9.itcm[off + 2],
                arm9.itcm[off + 3],
            ])
        } else {
            bus.arm9_read32(cur_pc)
        };
        arm9.state.cur_instr = instr;
        let seq_c = if pf < arm9.itcm_size {
            1
        } else if arm9.region_code_cycles == 0xFF {
            1 + (i32::from((pf & 0x1F) == 0) << 1)
        } else {
            arm9.region_code_cycles
        };
        arm9.state.code_cycles = seq_c;
        if (instr & 0xF000_0000) == 0xE000_0000 || arm9.state.check_condition(instr >> 28) {
            let icode = ((instr >> 4) & 0xF) | ((instr >> 16) & 0xFF0);
            decode::exec_arm(arm9, bus, icode);
        } else if (instr & 0xFE00_0000) == 0xFA00_0000 {
            branch::a_blx_imm(arm9, bus);
        } else {
            arm9.state.cycles += seq_c;
        }
    }
    *ts = ts.wrapping_add(arm9.state.cycles as i64 as u64);
    bus.cpu_timestamp[0] = *ts;
    arm9.state.cycles = 0;
}

/// Steps one ARM7 instruction via the interpreter (used when executing outside JIT-cached regions).
#[inline]
pub(crate) fn step_arm7_interp(arm7: &mut Arm7, bus: &mut Bus, ts: &mut u64) {
    if arm7.state.thumb {
        let cur_pc = arm7.state.r[15].wrapping_sub(2);
        let pf = cur_pc.wrapping_add(4);
        arm7.state.r[15] = pf;
        let instr = u32::from(bus.arm7_code_read16(cur_pc));
        arm7.state.cur_instr = instr;
        decode::exec_thumb(arm7, bus, (instr >> 6) & 0x3FF);
    } else {
        let cur_pc = arm7.state.r[15].wrapping_sub(4);
        let pf = cur_pc.wrapping_add(8);
        arm7.state.r[15] = pf;
        let instr = bus.arm7_code_read32(cur_pc);
        arm7.state.cur_instr = instr;
        if (instr & 0xF000_0000) == 0xE000_0000 || arm7.state.check_condition(instr >> 28) {
            let icode = ((instr >> 4) & 0xF) | ((instr >> 16) & 0xFF0);
            decode::exec_arm(arm7, bus, icode);
        } else {
            arm7.state.cycles += i32::from(arm7.code_timings[3]);
        }
    }
    *ts = ts.wrapping_add(arm7.state.cycles as i64 as u64);
    bus.cpu_timestamp[1] = *ts;
    arm7.state.cycles = 0;
}
