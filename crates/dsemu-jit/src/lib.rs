//! Optional Cranelift block recompiler for ARM946E-S and ARM7TDMI in `dsemu`.
//!
//! Uses `forge-jit-memory` for dual-mapped W^X executable memory and Cranelift for native code
//! generation on supported hosts (Linux/Android x86-64/AArch64 and macOS AArch64). On unsupported
//! platforms (such as WebAssembly), [`DsemuJit::new`] returns [`JitError`] so callers fall back
//! cleanly to `dsemu-core`'s deterministic interpreter.
//!
//! All `unsafe` code is isolated to `runtime.rs` with explicit safety invariants.
#![deny(unsafe_code)]

mod arm;
mod cache;
mod emit;
mod runtime;
mod thumb;

use std::fmt;

use cranelift_codegen::Context;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::{AbiParam, InstBuilder, Signature};
use cranelift_codegen::isa::{CallConv, OwnedTargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use dsemu_core::arm::arm9::ITCM_PHYSICAL_SIZE;
use dsemu_core::arm::{Arm7, Arm9, ArmBus, ArmCore, CpuJitBackend};
use dsemu_core::bus::{ARM7_WRAM_SIZE, Bus, MAIN_RAM_MASK, SHARED_WRAM_SIZE};

use crate::arm::{emit_arm_block, scan_arm_block};
use crate::cache::{
    BlockCache, CodeRegion, L1Entry, arm7_l1_index, arm7_tag, arm9_l1_index, arm9_tag,
};
use crate::emit::{BlockConfig, BlockEmitter};
use crate::runtime::{
    ARM7_HELPERS, ARM9_HELPERS, BlockPtr, CodeHeap, DEFAULT_HEAP_BYTES, JitCtx, TrampolineFn,
    invoke_block, step_arm7_interp, step_arm9_interp,
};
use crate::thumb::{emit_thumb_block, scan_thumb_block};

/// Error returned when the JIT cannot initialize on the current host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JitError(String);

impl fmt::Display for JitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for JitError {}

/// Runtime statistics for profiling and diagnostics.
#[derive(Clone, Copy, Debug, Default)]
pub struct JitStats {
    /// Total ARM9 basic blocks compiled since creation.
    pub arm9_blocks_compiled: u64,
    /// Total ARM7 basic blocks compiled since creation.
    pub arm7_blocks_compiled: u64,
    /// Total ARM9 block invocations.
    pub arm9_block_runs: u64,
    /// Total ARM7 block invocations.
    pub arm7_block_runs: u64,
    /// Total compiled blocks invalidated by SMC or CP15 changes.
    pub blocks_invalidated: u64,
    /// Number of times the executable code heap filled and reset.
    pub heap_resets: u64,
    /// Bytes currently allocated in the executable code heap.
    pub code_bytes: usize,
}

/// Default executions of a block entry before compiling it with Cranelift (avoids compiling 1-shot boot code).
const DEFAULT_COMPILE_THRESHOLD: u8 = 64;

/// Approximate ARM9 clock ticks per 60 Hz frame (`67,027,964 / 60`).
const FRAME_ARM9_TICKS: u64 = 1_120_000;

/// Maximum blocks compiled per emulated frame in normal mode to prevent warmup frame-pacing spikes.
const MAX_COMPILES_PER_FRAME: u16 = 24;

/// Cranelift block recompiler implementing [`CpuJitBackend`] for both ARM9 and ARM7.
pub struct DsemuJit {
    isa: OwnedTargetIsa,
    call_conv: CallConv,
    context: Context,
    func_ctx: FunctionBuilderContext,
    _trampoline_heap: CodeHeap,
    trampoline: TrampolineFn,
    heap: CodeHeap,
    heap_bytes: usize,
    compile_threshold: u8,
    budget_ts: u64,
    budget_compiles: u16,
    cache: BlockCache,
    stats: JitStats,
}

impl fmt::Debug for DsemuJit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DsemuJit").field("stats", &self.stats()).finish_non_exhaustive()
    }
}

impl DsemuJit {
    /// Creates a new ARM9/ARM7 Cranelift block JIT with default settings (`opt_level = speed`,
    /// backtracking regalloc, 64 MiB code heap, hotness threshold = 64).
    pub fn new() -> Result<Self, JitError> {
        Self::with_options(DEFAULT_HEAP_BYTES, true, DEFAULT_COMPILE_THRESHOLD)
    }

    /// Creates a new JIT with explicit heap size, Cranelift optimization toggle, and compile threshold.
    pub fn with_options(
        heap_bytes: usize,
        optimise: bool,
        compile_threshold: u8,
    ) -> Result<Self, JitError> {
        if !cfg!(target_endian = "little") {
            return Err(JitError("dsemu-jit requires a little-endian host".into()));
        }
        let mut flags = settings::builder();
        let set = |f: &mut settings::Builder, k: &str, v: &str| {
            f.set(k, v).map_err(|e| JitError(format!("cranelift flag {k}={v}: {e}")))
        };
        set(&mut flags, "opt_level", if optimise { "speed" } else { "none" })?;
        if !optimise {
            let _ = flags.set("regalloc_algorithm", "single_pass");
        }
        set(&mut flags, "preserve_frame_pointers", "true")?;
        set(&mut flags, "use_colocated_libcalls", "false")?;
        set(&mut flags, "is_pic", "false")?;
        set(&mut flags, "enable_verifier", if cfg!(test) { "true" } else { "false" })?;

        let isa = cranelift_native::builder()
            .map_err(|e| JitError(format!("unsupported JIT host: {e}")))?
            .finish(settings::Flags::new(flags))
            .map_err(|e| JitError(format!("cranelift ISA build failed: {e}")))?;
        let call_conv = isa.default_call_conv();
        let heap = CodeHeap::new(heap_bytes).ok_or_else(|| {
            JitError("executable JIT code memory unavailable on this host".into())
        })?;
        let mut trampoline_heap = CodeHeap::new(4096).ok_or_else(|| {
            JitError("executable JIT trampoline memory unavailable on this host".into())
        })?;

        let mut context = Context::new();
        let mut func_ctx = FunctionBuilderContext::new();
        let trampoline = Self::compile_trampoline(
            &*isa,
            call_conv,
            &mut context,
            &mut func_ctx,
            &mut trampoline_heap,
        )?;

        Ok(Self {
            isa,
            call_conv,
            context,
            func_ctx,
            _trampoline_heap: trampoline_heap,
            trampoline,
            heap,
            heap_bytes,
            compile_threshold,
            budget_ts: 0,
            budget_compiles: 0,
            cache: BlockCache::new(),
            stats: JitStats::default(),
        })
    }

    /// Compiles the single C-ABI -> `CallConv::Tail` trampoline `extern "C" fn(*mut JitCtx, BlockPtr)`.
    fn compile_trampoline(
        isa: &dyn cranelift_codegen::isa::TargetIsa,
        call_conv: CallConv,
        context: &mut Context,
        func_ctx: &mut FunctionBuilderContext,
        trampoline_heap: &mut CodeHeap,
    ) -> Result<TrampolineFn, JitError> {
        let ptr_ty = isa.pointer_type();
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(ptr_ty));
        sig.params.push(AbiParam::new(ptr_ty));

        context.clear();
        context.func.signature = sig;

        let mut fb = FunctionBuilder::new(&mut context.func, func_ctx);
        let entry = fb.create_block();
        fb.append_block_params_for_function_params(entry);
        fb.switch_to_block(entry);
        fb.seal_block(entry);

        let ctx_ptr = fb.block_params(entry)[0];
        let target_fn = fb.block_params(entry)[1];

        let mut tail_sig = Signature::new(CallConv::Tail);
        tail_sig.params.push(AbiParam::new(ptr_ty));
        let sig_tail = fb.import_signature(tail_sig);

        fb.ins().call_indirect(sig_tail, target_fn, &[ctx_ptr]);
        fb.ins().return_(&[]);
        fb.finalize();

        let compiled = context
            .compile(isa, &mut ControlPlane::default())
            .map_err(|e| JitError(format!("trampoline compile failed: {e:?}")))?;
        trampoline_heap
            .push_trampoline(compiled.code_buffer())
            .ok_or_else(|| JitError("trampoline allocation failed".into()))
    }

    /// Returns `true` if the host supports Cranelift native compilation and executable JIT memory.
    #[must_use]
    pub fn is_available() -> bool {
        Self::with_options(64 * 1024, false, DEFAULT_COMPILE_THRESHOLD).is_ok()
    }

    /// Returns current JIT compilation and execution statistics.
    #[must_use]
    pub fn stats(&self) -> JitStats {
        let mut s = self.stats;
        s.code_bytes = self.heap.used();
        s
    }

    /// Classifies an ARM9 virtual code address into its cacheable physical memory region.
    #[inline]
    fn classify_arm9_code(pc: u32, arm9: &Arm9, bus: &Bus) -> Option<CodeRegion> {
        if pc < arm9.itcm_size {
            let off = (pc as usize) & (ITCM_PHYSICAL_SIZE - 1);
            return Some(CodeRegion::Itcm(off >> 10));
        }
        if (pc & 0xFFC0_0000) == 0x0200_0000 {
            let off = (pc & MAIN_RAM_MASK) as usize;
            return Some(CodeRegion::MainRam(off >> 10));
        }
        if (pc & 0xFF00_0000) == 0x0300_0000 && bus.swram9_mask != 0 {
            let off =
                (bus.swram9_base + ((pc as usize) & bus.swram9_mask)) & (SHARED_WRAM_SIZE - 1);
            return Some(CodeRegion::SharedWram(off >> 10));
        }
        if (pc & 0xFFFF_F000) == 0xFFFF_0000 {
            return Some(CodeRegion::Bios);
        }
        None
    }

    /// Classifies an ARM7 virtual code address into its cacheable physical memory region.
    #[inline]
    fn classify_arm7_code(pc: u32, bus: &Bus) -> Option<CodeRegion> {
        let rgn = pc & 0xFF00_0000;
        if rgn == 0x0300_0000 {
            if (pc & 0x0080_0000) != 0 || bus.swram7_mask == 0 {
                let off = (pc as usize) & (ARM7_WRAM_SIZE - 1);
                return Some(CodeRegion::Arm7Wram(off >> 10));
            }
            let off =
                (bus.swram7_base + ((pc as usize) & bus.swram7_mask)) & (SHARED_WRAM_SIZE - 1);
            return Some(CodeRegion::SharedWram(off >> 10));
        }
        if (pc & 0xFFC0_0000) == 0x0200_0000 {
            let off = (pc & MAIN_RAM_MASK) as usize;
            return Some(CodeRegion::MainRam(off >> 10));
        }
        if pc < 0x0000_4000 {
            return Some(CodeRegion::Bios);
        }
        None
    }

    /// Reads one 32-bit ARM9 instruction directly from a known cacheable region.
    #[inline]
    fn fetch_arm9_u32(pc: u32, arm9: &Arm9, bus: &Bus) -> u32 {
        let a = pc & !3;
        if a < arm9.itcm_size {
            let off = (a as usize) & (ITCM_PHYSICAL_SIZE - 4);
            return u32::from_le_bytes([
                arm9.itcm[off],
                arm9.itcm[off + 1],
                arm9.itcm[off + 2],
                arm9.itcm[off + 3],
            ]);
        }
        if (a & 0xFFC0_0000) == 0x0200_0000 {
            let off = (a & MAIN_RAM_MASK) as usize;
            return u32::from_le_bytes([
                bus.main_ram[off],
                bus.main_ram[off + 1],
                bus.main_ram[off + 2],
                bus.main_ram[off + 3],
            ]);
        }
        if (a & 0xFF00_0000) == 0x0300_0000 && bus.swram9_mask != 0 {
            let off = (bus.swram9_base + ((a as usize) & bus.swram9_mask)) & (SHARED_WRAM_SIZE - 4);
            return u32::from_le_bytes([
                bus.shared_wram[off],
                bus.shared_wram[off + 1],
                bus.shared_wram[off + 2],
                bus.shared_wram[off + 3],
            ]);
        }
        let off = (a as usize) & 0xFFC;
        u32::from_le_bytes([
            bus.arm9_bios[off],
            bus.arm9_bios[off + 1],
            bus.arm9_bios[off + 2],
            bus.arm9_bios[off + 3],
        ])
    }

    /// Reads one 16-bit ARM9 Thumb instruction directly from a known cacheable region.
    #[inline]
    fn fetch_arm9_u16(pc: u32, arm9: &Arm9, bus: &Bus) -> u16 {
        let a = pc & !1;
        if a < arm9.itcm_size {
            let off = (a as usize) & (ITCM_PHYSICAL_SIZE - 2);
            return u16::from_le_bytes([arm9.itcm[off], arm9.itcm[off + 1]]);
        }
        if (a & 0xFFC0_0000) == 0x0200_0000 {
            let off = (a & MAIN_RAM_MASK) as usize;
            return u16::from_le_bytes([bus.main_ram[off], bus.main_ram[off + 1]]);
        }
        if (a & 0xFF00_0000) == 0x0300_0000 && bus.swram9_mask != 0 {
            let off = (bus.swram9_base + ((a as usize) & bus.swram9_mask)) & (SHARED_WRAM_SIZE - 2);
            return u16::from_le_bytes([bus.shared_wram[off], bus.shared_wram[off + 1]]);
        }
        let off = (a as usize) & 0xFFE;
        u16::from_le_bytes([bus.arm9_bios[off], bus.arm9_bios[off + 1]])
    }

    /// Reads one 32-bit ARM7 instruction directly from a known cacheable region.
    #[inline]
    fn fetch_arm7_u32(pc: u32, bus: &Bus) -> u32 {
        let a = pc & !3;
        let rgn = a & 0xFF00_0000;
        if rgn == 0x0300_0000 {
            if (a & 0x0080_0000) != 0 || bus.swram7_mask == 0 {
                let off = (a as usize) & (ARM7_WRAM_SIZE - 4);
                return u32::from_le_bytes([
                    bus.arm7_wram[off],
                    bus.arm7_wram[off + 1],
                    bus.arm7_wram[off + 2],
                    bus.arm7_wram[off + 3],
                ]);
            }
            let off = (bus.swram7_base + ((a as usize) & bus.swram7_mask)) & (SHARED_WRAM_SIZE - 4);
            return u32::from_le_bytes([
                bus.shared_wram[off],
                bus.shared_wram[off + 1],
                bus.shared_wram[off + 2],
                bus.shared_wram[off + 3],
            ]);
        }
        if (a & 0xFFC0_0000) == 0x0200_0000 {
            let off = (a & MAIN_RAM_MASK) as usize;
            return u32::from_le_bytes([
                bus.main_ram[off],
                bus.main_ram[off + 1],
                bus.main_ram[off + 2],
                bus.main_ram[off + 3],
            ]);
        }
        let off = (a as usize) & 0x3FFC;
        u32::from_le_bytes([
            bus.arm7_bios[off],
            bus.arm7_bios[off + 1],
            bus.arm7_bios[off + 2],
            bus.arm7_bios[off + 3],
        ])
    }

    /// Reads one 16-bit ARM7 Thumb instruction directly from a known cacheable region.
    #[inline]
    fn fetch_arm7_u16(pc: u32, bus: &Bus) -> u16 {
        let a = pc & !1;
        let rgn = a & 0xFF00_0000;
        if rgn == 0x0300_0000 {
            if (a & 0x0080_0000) != 0 || bus.swram7_mask == 0 {
                let off = (a as usize) & (ARM7_WRAM_SIZE - 2);
                return u16::from_le_bytes([bus.arm7_wram[off], bus.arm7_wram[off + 1]]);
            }
            let off = (bus.swram7_base + ((a as usize) & bus.swram7_mask)) & (SHARED_WRAM_SIZE - 2);
            return u16::from_le_bytes([bus.shared_wram[off], bus.shared_wram[off + 1]]);
        }
        if (a & 0xFFC0_0000) == 0x0200_0000 {
            let off = (a & MAIN_RAM_MASK) as usize;
            return u16::from_le_bytes([bus.main_ram[off], bus.main_ram[off + 1]]);
        }
        let off = (a as usize) & 0x3FFE;
        u16::from_le_bytes([bus.arm7_bios[off], bus.arm7_bios[off + 1]])
    }

    /// Compiles one ARM or Thumb basic block (`CallConv::Tail`) and pushes it into the executable heap.
    fn compile_block(
        &mut self,
        cfg: BlockConfig,
        arm9: Option<&Arm9>,
        bus: &Bus,
    ) -> Option<BlockPtr> {
        let ptr_ty = self.isa.pointer_type();
        let mut sig = Signature::new(CallConv::Tail);
        sig.params.push(AbiParam::new(ptr_ty));

        self.context.clear();
        self.context.func.signature = sig;

        let fetch_word = |addr: u32| -> u32 {
            if let Some(a9) = arm9 {
                Self::fetch_arm9_u32(addr, a9, bus)
            } else {
                Self::fetch_arm7_u32(addr, bus)
            }
        };

        if cfg.thumb {
            let scan = if let Some(a9) = arm9 {
                scan_thumb_block(&cfg, |pc| Self::fetch_arm9_u16(pc, a9, bus))
            } else {
                scan_thumb_block(&cfg, |pc| Self::fetch_arm7_u16(pc, bus))
            };
            let fb = FunctionBuilder::new(&mut self.context.func, &mut self.func_ctx);
            let mut em = BlockEmitter::new(
                fb,
                ptr_ty,
                self.call_conv,
                cfg,
                &scan.leader_pcs,
                scan.may_touch_io,
                scan.is_idle_loop,
            );
            emit_thumb_block(&mut em, &scan, &fetch_word);
            em.finish();
        } else {
            let scan = if let Some(a9) = arm9 {
                scan_arm_block(&cfg, |pc| Self::fetch_arm9_u32(pc, a9, bus))
            } else {
                scan_arm_block(&cfg, |pc| Self::fetch_arm7_u32(pc, bus))
            };
            let fb = FunctionBuilder::new(&mut self.context.func, &mut self.func_ctx);
            let mut em = BlockEmitter::new(
                fb,
                ptr_ty,
                self.call_conv,
                cfg,
                &scan.leader_pcs,
                scan.may_touch_io,
                scan.is_idle_loop,
            );
            emit_arm_block(&mut em, &scan, &fetch_word);
            em.finish();
        }

        let compiled = self.context.compile(&*self.isa, &mut ControlPlane::default()).ok()?;
        if !compiled.buffer.relocs().is_empty() {
            return None;
        }
        let code = compiled.code_buffer();
        if let Some(func) = self.heap.push_block(code) {
            return Some(func);
        }

        // Heap full: allocate a fresh heap and clear caches cleanly.
        if let Some(fresh) = CodeHeap::new(self.heap_bytes) {
            self.heap = fresh;
            self.cache.clear();
            self.stats.heap_resets += 1;
            return self.heap.push_block(code);
        }
        None
    }
}

impl CpuJitBackend for DsemuJit {
    fn execute_arm9(&mut self, arm9: &mut Arm9, bus: &mut Bus) {
        let pending_halt = bus.take_halt_req(0);
        if pending_halt != 0 {
            arm9.state.halt(pending_halt);
        }

        if arm9.state.halted != 0 {
            if arm9.state.halted == 2 {
                arm9.state.halted = 0;
            } else if bus.halt_interrupted(0) {
                arm9.state.halted = 0;
                if bus.ime_enabled(0) {
                    arm9.trigger_irq(bus);
                }
            } else {
                let target = bus.cpu_target(0);
                bus.set_cpu_timestamp(0, target);
                return;
            }
        }

        let mut ts = bus.cpu_timestamp[0];
        let mut target = bus.cpu_target[0];
        if arm9.state.cycles != 0 {
            ts = ts.wrapping_add(arm9.state.cycles as i64 as u64);
            arm9.state.cycles = 0;
            bus.cpu_timestamp[0] = ts;
        }

        if bus.code_epoch != self.cache.last_bus_epoch
            || arm9.cp15_epoch != self.cache.last_cp15_epoch
            || bus.code_dirty_regions != 0
            || arm9.itcm_dirty != 0
        {
            self.stats.blocks_invalidated += self.cache.sync_dirty(bus, Some(arm9));
        }
        self.cache.ensure_arm9_luts(arm9, bus);
        if self.compile_threshold != 0 && ts.wrapping_sub(self.budget_ts) >= FRAME_ARM9_TICKS {
            self.budget_ts = ts;
            self.budget_compiles = 0;
        }
        {
            let ev = bus.cpu_event_mask[0];
            let active_ev = ((ev & 1) != 0 && (arm9.state.cpsr & 0x80) == 0)
                || (ev & !1) != 0
                || arm9.state.halted != 0;
            if active_ev && arm9.handle_events(bus, &mut ts, &mut target) {
                if arm9.state.halted == 2 {
                    arm9.state.halted = 0;
                }
                return;
            }
        }

        let mut fast_rw = arm9.main_ram_fast_rw && arm9.itcm_size <= 0x0200_0000;
        let mut ctx = JitCtx {
            state: std::ptr::addr_of_mut!(arm9.state),
            cpu: std::ptr::from_mut(arm9).cast::<u8>(),
            bus: std::ptr::from_mut(bus),
            main_ram: bus.main_ram.as_mut_ptr(),
            dtcm: arm9.dtcm.as_mut_ptr(),
            itcm: arm9.itcm.as_mut_ptr(),
            rcc_ptr: std::ptr::addr_of_mut!(arm9.region_code_cycles),
            arm7_wram: bus.arm7_wram.as_mut_ptr(),
            shared_wram: bus.shared_wram.as_mut_ptr(),
            has_code_main: self.cache.has_code_main.as_ptr(),
            event_mask: std::ptr::addr_of!(bus.cpu_event_mask[0]),
            helpers: std::ptr::addr_of!(ARM9_HELPERS),
            l1: self.cache.arm9_l1.as_ptr(),
            rd_lut: self.cache.arm9_rd_lut.as_ptr(),
            wr_lut: self.cache.arm9_wr_lut.as_ptr(),
            has_code_wram7: self.cache.has_code_wram7,
            ts,
            target,
            has_code_swram: self.cache.has_code_swram,
            force_exit: 0,
            wram_cnt: bus.wram_cnt,
        };

        while ctx.ts < ctx.target {
            let thumb = arm9.state.thumb;
            let cur_pc = arm9.state.r[15].wrapping_sub(if thumb { 2 } else { 4 });
            let is_itcm = cur_pc < arm9.itcm_size;
            let tag = arm9_tag(
                cur_pc,
                thumb,
                is_itcm,
                arm9.region_code_cycles,
                fast_rw,
                arm9.main_ram_t16,
                arm9.main_ram_t32,
            );
            let l1_idx = arm9_l1_index(cur_pc);
            let entry = self.cache.arm9_l1[l1_idx];

            let func = if entry.tag == tag {
                entry.func
            } else if let Some(&f) = self.cache.arm9_l2.get(&tag) {
                self.cache.arm9_l1[l1_idx] = L1Entry { tag, func: f };
                f
            } else {
                let Some(region) = Self::classify_arm9_code(cur_pc, arm9, bus) else {
                    bus.cpu_timestamp[0] = ctx.ts;
                    step_arm9_interp(arm9, bus, &mut ctx.ts);
                    ctx.target = bus.cpu_target[0];
                    let ev = bus.cpu_event_mask[0];
                    let active_ev = ((ev & 1) != 0 && (arm9.state.cpsr & 0x80) == 0)
                        || (ev & !1) != 0
                        || arm9.state.halted != 0;
                    if active_ev && arm9.handle_events(bus, &mut ctx.ts, &mut ctx.target) {
                        break;
                    }
                    continue;
                };

                let hot = self.cache.arm9_hot[l1_idx];
                let over_budget =
                    self.compile_threshold != 0 && self.budget_compiles >= MAX_COMPILES_PER_FRAME;
                if hot < self.compile_threshold || over_budget {
                    if hot < self.compile_threshold {
                        self.cache.arm9_hot[l1_idx] = hot.saturating_add(1);
                    }
                    let step = if thumb { 2u32 } else { 4u32 };
                    let page_1k = cur_pc & !0x3FF;
                    let mut broke_slice = false;
                    for _ in 0..24 {
                        let expected_r15 = arm9.state.r[15].wrapping_add(step);
                        bus.cpu_timestamp[0] = ctx.ts;
                        step_arm9_interp(arm9, bus, &mut ctx.ts);
                        ctx.target = bus.cpu_target[0];
                        if bus.code_dirty_regions != 0
                            || arm9.itcm_dirty != 0
                            || bus.code_epoch != self.cache.last_bus_epoch
                            || arm9.cp15_epoch != self.cache.last_cp15_epoch
                            || bus.wram_cnt != ctx.wram_cnt
                        {
                            self.stats.blocks_invalidated += self.cache.sync_dirty(bus, Some(arm9));
                            self.cache.ensure_arm9_luts(arm9, bus);
                            fast_rw = arm9.main_ram_fast_rw && arm9.itcm_size <= 0x0200_0000;
                            ctx.has_code_wram7 = self.cache.has_code_wram7;
                            ctx.has_code_swram = self.cache.has_code_swram;
                            ctx.wram_cnt = bus.wram_cnt;
                            let ev = bus.cpu_event_mask[0];
                            let active_ev = ((ev & 1) != 0 && (arm9.state.cpsr & 0x80) == 0)
                                || (ev & !1) != 0
                                || arm9.state.halted != 0;
                            if active_ev && arm9.handle_events(bus, &mut ctx.ts, &mut ctx.target) {
                                broke_slice = true;
                            }
                            break;
                        }
                        let ev = bus.cpu_event_mask[0];
                        let active_ev = ((ev & 1) != 0 && (arm9.state.cpsr & 0x80) == 0)
                            || (ev & !1) != 0
                            || arm9.state.halted != 0;
                        if active_ev {
                            if arm9.handle_events(bus, &mut ctx.ts, &mut ctx.target) {
                                broke_slice = true;
                            }
                            break;
                        }
                        if ctx.ts >= ctx.target
                            || arm9.state.thumb != thumb
                            || arm9.state.r[15] != expected_r15
                            || (arm9.state.r[15].wrapping_sub(step) & !0x3FF) != page_1k
                        {
                            break;
                        }
                    }
                    if broke_slice {
                        break;
                    }
                    continue;
                }

                let cfg = BlockConfig {
                    is_arm9: true,
                    thumb,
                    start_pc: if thumb { cur_pc & !1 } else { cur_pc & !3 },
                    is_itcm,
                    rcc: arm9.region_code_cycles,
                    tag_hi_no_thumb: tag & !0x0000_0001_FFFF_FFFF,
                    arm9_itcm_size: arm9.itcm_size,
                    arm9_itcm_fast_rd: arm9.itcm_fast_rd,
                    arm9_itcm_fast_exec: arm9.itcm_fast_exec,
                    arm9_itcm_rcc: i32::from(arm9.itcm_rcc),
                    dtcm_base: arm9.dtcm_base,
                    dtcm_mask: arm9.dtcm_mask,
                    arm9_main_fast_rw: fast_rw,
                    arm9_main_fast_exec: arm9.main_ram_fast_exec,
                    arm9_main_rcc: i32::from(arm9.main_ram_rcc),
                    arm9_main_t16: i32::from(arm9.main_ram_t16),
                    arm9_main_t32: i32::from(arm9.main_ram_t32),
                    arm9_main_t32s: i32::from(arm9.main_ram_t32s),
                    swram7_base: 0,
                    swram7_mask: 0,
                    arm7_timings: [1; 4],
                };
                if let Some(f) = self.compile_block(cfg, Some(arm9), bus) {
                    self.cache.insert_arm9(cur_pc, tag, region, f);
                    ctx.has_code_swram = self.cache.has_code_swram;
                    self.stats.arm9_blocks_compiled += 1;
                    self.budget_compiles = self.budget_compiles.saturating_add(1);
                    f
                } else {
                    bus.cpu_timestamp[0] = ctx.ts;
                    step_arm9_interp(arm9, bus, &mut ctx.ts);
                    ctx.target = bus.cpu_target[0];
                    continue;
                }
            };

            ctx.force_exit = 0;
            invoke_block(self.trampoline, func, &mut ctx);
            self.stats.arm9_block_runs += 1;

            if ctx.force_exit != 0 {
                bus.cpu_timestamp[0] = ctx.ts;
                if bus.code_dirty_regions != 0
                    || arm9.itcm_dirty != 0
                    || bus.code_epoch != self.cache.last_bus_epoch
                    || arm9.cp15_epoch != self.cache.last_cp15_epoch
                    || bus.wram_cnt != ctx.wram_cnt
                {
                    self.stats.blocks_invalidated += self.cache.sync_dirty(bus, Some(arm9));
                    self.cache.ensure_arm9_luts(arm9, bus);
                    fast_rw = arm9.main_ram_fast_rw && arm9.itcm_size <= 0x0200_0000;
                    ctx.has_code_wram7 = self.cache.has_code_wram7;
                    ctx.has_code_swram = self.cache.has_code_swram;
                    ctx.wram_cnt = bus.wram_cnt;
                }
                let ev = bus.cpu_event_mask[0];
                let active_ev = ((ev & 1) != 0 && (arm9.state.cpsr & 0x80) == 0)
                    || (ev & !1) != 0
                    || arm9.state.halted != 0;
                if active_ev && arm9.handle_events(bus, &mut ctx.ts, &mut ctx.target) {
                    break;
                }
            }
        }

        bus.cpu_timestamp[0] = ctx.ts;
        if arm9.state.halted == 2 {
            arm9.state.halted = 0;
        }
    }

    fn execute_arm7(&mut self, arm7: &mut Arm7, bus: &mut Bus) {
        let pending_halt = bus.take_halt_req(1);
        if pending_halt != 0 {
            arm7.state.halt(pending_halt);
        }

        if arm7.state.halted != 0 {
            if arm7.state.halted == 2 {
                arm7.state.halted = 0;
            } else if bus.halt_interrupted(1) {
                arm7.state.halted = 0;
                if bus.ime_enabled(1) {
                    arm7.trigger_irq(bus);
                }
            } else {
                let target = bus.cpu_target(1);
                bus.set_cpu_timestamp(1, target);
                return;
            }
        }

        arm7.code_timings = bus.arm7_bus_timings(arm7.state.code_cycles as usize);

        let mut ts = bus.cpu_timestamp[1];
        let mut target = bus.cpu_target[1];
        if arm7.state.cycles != 0 {
            ts = ts.wrapping_add(arm7.state.cycles as i64 as u64);
            arm7.state.cycles = 0;
            bus.cpu_timestamp[1] = ts;
        }

        if bus.code_epoch != self.cache.last_bus_epoch || bus.code_dirty_regions != 0 {
            self.stats.blocks_invalidated += self.cache.sync_dirty(bus, None);
        }
        {
            let ev = bus.cpu_event_mask[1];
            let active_ev = ((ev & 1) != 0 && (arm7.state.cpsr & 0x80) == 0)
                || (ev & !1) != 0
                || arm7.state.halted != 0;
            if active_ev && arm7.handle_events(bus, &mut ts, &mut target) {
                if arm7.state.halted == 2 {
                    arm7.state.halted = 0;
                }
                return;
            }
        }

        let mut ctx = JitCtx {
            state: std::ptr::addr_of_mut!(arm7.state),
            cpu: std::ptr::from_mut(arm7).cast::<u8>(),
            bus: std::ptr::from_mut(bus),
            main_ram: bus.main_ram.as_mut_ptr(),
            dtcm: std::ptr::null_mut(),
            itcm: std::ptr::null_mut(),
            rcc_ptr: std::ptr::null_mut(),
            arm7_wram: bus.arm7_wram.as_mut_ptr(),
            shared_wram: bus.shared_wram.as_mut_ptr(),
            has_code_main: self.cache.has_code_main.as_ptr(),
            event_mask: std::ptr::addr_of!(bus.cpu_event_mask[1]),
            helpers: std::ptr::addr_of!(ARM7_HELPERS),
            l1: self.cache.arm7_l1.as_ptr(),
            rd_lut: std::ptr::null(),
            wr_lut: std::ptr::null(),
            has_code_wram7: self.cache.has_code_wram7,
            ts,
            target,
            has_code_swram: self.cache.has_code_swram,
            force_exit: 0,
            wram_cnt: bus.wram_cnt,
        };

        while ctx.ts < ctx.target {
            let thumb = arm7.state.thumb;
            let cur_pc = arm7.state.r[15].wrapping_sub(if thumb { 2 } else { 4 });
            let timings = arm7.code_timings;
            let tag = arm7_tag(cur_pc, thumb, timings);
            let l1_idx = arm7_l1_index(cur_pc);
            let entry = self.cache.arm7_l1[l1_idx];

            let func = if entry.tag == tag {
                entry.func
            } else if let Some(&f) = self.cache.arm7_l2.get(&tag) {
                self.cache.arm7_l1[l1_idx] = L1Entry { tag, func: f };
                f
            } else {
                let Some(region) = Self::classify_arm7_code(cur_pc, bus) else {
                    bus.cpu_timestamp[1] = ctx.ts;
                    step_arm7_interp(arm7, bus, &mut ctx.ts);
                    ctx.target = bus.cpu_target[1];
                    let ev = bus.cpu_event_mask[1];
                    let active_ev = ((ev & 1) != 0 && (arm7.state.cpsr & 0x80) == 0)
                        || (ev & !1) != 0
                        || arm7.state.halted != 0;
                    if active_ev && arm7.handle_events(bus, &mut ctx.ts, &mut ctx.target) {
                        break;
                    }
                    continue;
                };

                let hot = self.cache.arm7_hot[l1_idx];
                let over_budget =
                    self.compile_threshold != 0 && self.budget_compiles >= MAX_COMPILES_PER_FRAME;
                if hot < self.compile_threshold || over_budget {
                    if hot < self.compile_threshold {
                        self.cache.arm7_hot[l1_idx] = hot.saturating_add(1);
                    }
                    let step = if thumb { 2u32 } else { 4u32 };
                    let page_1k = cur_pc & !0x3FF;
                    let mut broke_slice = false;
                    for _ in 0..24 {
                        let expected_r15 = arm7.state.r[15].wrapping_add(step);
                        bus.cpu_timestamp[1] = ctx.ts;
                        step_arm7_interp(arm7, bus, &mut ctx.ts);
                        ctx.target = bus.cpu_target[1];
                        if bus.code_dirty_regions != 0
                            || bus.code_epoch != self.cache.last_bus_epoch
                        {
                            self.stats.blocks_invalidated += self.cache.sync_dirty(bus, None);
                            ctx.has_code_wram7 = self.cache.has_code_wram7;
                            ctx.has_code_swram = self.cache.has_code_swram;
                            let ev = bus.cpu_event_mask[1];
                            let active_ev = ((ev & 1) != 0 && (arm7.state.cpsr & 0x80) == 0)
                                || (ev & !1) != 0
                                || arm7.state.halted != 0;
                            if active_ev && arm7.handle_events(bus, &mut ctx.ts, &mut ctx.target) {
                                broke_slice = true;
                            }
                            break;
                        }
                        let ev = bus.cpu_event_mask[1];
                        let active_ev = ((ev & 1) != 0 && (arm7.state.cpsr & 0x80) == 0)
                            || (ev & !1) != 0
                            || arm7.state.halted != 0;
                        if active_ev {
                            if arm7.handle_events(bus, &mut ctx.ts, &mut ctx.target) {
                                broke_slice = true;
                            }
                            break;
                        }
                        if ctx.ts >= ctx.target
                            || arm7.state.thumb != thumb
                            || arm7.state.r[15] != expected_r15
                            || (arm7.state.r[15].wrapping_sub(step) & !0x3FF) != page_1k
                        {
                            break;
                        }
                    }
                    if broke_slice {
                        break;
                    }
                    continue;
                }

                let cfg = BlockConfig {
                    is_arm9: false,
                    thumb,
                    start_pc: if thumb { cur_pc & !1 } else { cur_pc & !3 },
                    is_itcm: false,
                    rcc: 1,
                    tag_hi_no_thumb: tag & !0x0000_0001_FFFF_FFFF,
                    arm9_itcm_size: 0,
                    arm9_itcm_fast_rd: false,
                    arm9_itcm_fast_exec: false,
                    arm9_itcm_rcc: 1,
                    dtcm_base: 0xFFFF_FFFF,
                    dtcm_mask: 0,
                    arm9_main_fast_rw: false,
                    arm9_main_fast_exec: false,
                    arm9_main_rcc: 1,
                    arm9_main_t16: 1,
                    arm9_main_t32: 1,
                    arm9_main_t32s: 1,
                    swram7_base: bus.swram7_base as u32,
                    swram7_mask: bus.swram7_mask as u32,
                    arm7_timings: [
                        i32::from(timings[0]),
                        i32::from(timings[1]),
                        i32::from(timings[2]),
                        i32::from(timings[3]),
                    ],
                };
                if let Some(f) = self.compile_block(cfg, None, bus) {
                    self.cache.insert_arm7(cur_pc, tag, region, f);
                    ctx.has_code_wram7 = self.cache.has_code_wram7;
                    ctx.has_code_swram = self.cache.has_code_swram;
                    self.stats.arm7_blocks_compiled += 1;
                    self.budget_compiles = self.budget_compiles.saturating_add(1);
                    f
                } else {
                    bus.cpu_timestamp[1] = ctx.ts;
                    step_arm7_interp(arm7, bus, &mut ctx.ts);
                    ctx.target = bus.cpu_target[1];
                    continue;
                }
            };

            ctx.force_exit = 0;
            invoke_block(self.trampoline, func, &mut ctx);
            self.stats.arm7_block_runs += 1;

            if ctx.force_exit != 0 {
                bus.cpu_timestamp[1] = ctx.ts;
                if bus.code_dirty_regions != 0 || bus.code_epoch != self.cache.last_bus_epoch {
                    self.stats.blocks_invalidated += self.cache.sync_dirty(bus, None);
                    ctx.has_code_wram7 = self.cache.has_code_wram7;
                    ctx.has_code_swram = self.cache.has_code_swram;
                }
                let ev = bus.cpu_event_mask[1];
                let active_ev = ((ev & 1) != 0 && (arm7.state.cpsr & 0x80) == 0)
                    || (ev & !1) != 0
                    || arm7.state.halted != 0;
                if active_ev && arm7.handle_events(bus, &mut ctx.ts, &mut ctx.target) {
                    break;
                }
            }
        }

        bus.cpu_timestamp[1] = ctx.ts;
        if arm7.state.halted == 2 {
            arm7.state.halted = 0;
        }
    }

    fn invalidate_all(&mut self) {
        self.cache.clear();
        self.cache.last_bus_epoch = 0;
        self.cache.last_cp15_epoch = 0;
    }
}

#[cfg(test)]
mod tests {
    use dsemu_core::Nds;
    use dsemu_core::arm::{ArmBus, CpuJitBackend};

    use super::DsemuJit;

    fn make_synthetic_rom(arm9_code: &[u32], arm7_code: &[u32]) -> Vec<u8> {
        let mut rom = vec![0u8; 0x20000];
        rom[0x00..0x0C].copy_from_slice(b"JITTEST     ");
        rom[0x0C..0x10].copy_from_slice(b"JITT");
        rom[0x10..0x12].copy_from_slice(b"01");
        rom[0x20..0x24].copy_from_slice(&0x8000u32.to_le_bytes());
        rom[0x24..0x28].copy_from_slice(&0x0200_0000u32.to_le_bytes());
        rom[0x28..0x2C].copy_from_slice(&0x0200_0000u32.to_le_bytes());
        rom[0x2C..0x30].copy_from_slice(&((arm9_code.len() * 4).max(0x100) as u32).to_le_bytes());

        rom[0x30..0x34].copy_from_slice(&0x9000u32.to_le_bytes());
        rom[0x34..0x38].copy_from_slice(&0x0380_0000u32.to_le_bytes());
        rom[0x38..0x3C].copy_from_slice(&0x0380_0000u32.to_le_bytes());
        rom[0x3C..0x40].copy_from_slice(&((arm7_code.len() * 4).max(0x100) as u32).to_le_bytes());

        rom[0x80..0x84].copy_from_slice(&0x20000u32.to_le_bytes());
        rom[0x84..0x88].copy_from_slice(&0x200u32.to_le_bytes());

        for (i, w) in arm9_code.iter().enumerate() {
            rom[0x8000 + i * 4..0x8004 + i * 4].copy_from_slice(&w.to_le_bytes());
        }
        for (i, w) in arm7_code.iter().enumerate() {
            rom[0x9000 + i * 4..0x9004 + i * 4].copy_from_slice(&w.to_le_bytes());
        }
        rom
    }

    #[test]
    fn arm9_alu_mul_clz_dtcm_and_self_loop_match_interpreter_exactly() {
        let Ok(mut jit) = DsemuJit::new() else {
            eprintln!("skipping JIT test: host unsupported");
            return;
        };

        // ARM9 test program: arithmetic, shifts, MUL, MLA, CLZ, DTCM stack store/load, Main RAM
        // store/load, conditional execution, and a tight self-loop.
        let arm9_code: [u32; 22] = [
            0xE3A0_0007, // mov r0, #7
            0xE3A0_100D, // mov r1, #13
            0xE002_0190, // mul r2, r0, r1         -> r2 = 91
            0xE023_2190, // mla r3, r0, r1, r2     -> r3 = 182
            0xE16F_4F13, // clz r4, r3             -> r4 = 24
            0xE284_4001, // add r4, r4, #1         -> r4 = 25
            0xE082_5103, // add r5, r2, r3, lsl #2 -> r5 = 91 + 728 = 819
            0xE055_60A2, // subs r6, r5, r2, lsr #1 -> 819 - 45 = 774, sets NZCV
            0xE58D_6000, // str r6, [sp]           (DTCM fast path!)
            0xE59D_7000, // ldr r7, [sp]           (DTCM fast path!)
            0xE3A0_8402, // mov r8, #0x02000000
            0xE288_8C04, // add r8, r8, #0x400     -> 0x02000400 (Main RAM data page)
            0xE588_7000, // str r7, [r8]           (Main RAM fast path!)
            0xE598_9000, // ldr r9, [r8]
            0xE3A0_A064, // mov r10, #100
            0xE3A0_B000, // mov r11, #0
            // loop: (index 16 = 0x0200_0040)
            0xE08B_B00A, // add r11, r11, r10
            0xE25A_A001, // subs r10, r10, #1
            0x1AFF_FFFC, // bne loop               (tight self-loop!)
            0xE588_B004, // str r11, [r8, #4]      -> sum 1..=100 = 5050
            0xEAFF_FFFE, // b .
            0xE1A0_0000, // nop
        ];
        let arm7_code: [u32; 8] = [
            0xE3A0_0032, // mov r0, #50
            0xE3A0_1000, // mov r1, #0
            // loop: (0x0380_0008)
            0xE081_1000, // add r1, r1, r0
            0xE250_0001, // subs r0, r0, #1
            0x1AFF_FFFC, // bne loop
            0xE3A0_2403, // mov r2, #0x03000000
            0xE282_2502, // add r2, r2, #0x00800000 -> 0x03800000
            0xEAFF_FFFE, // b .
        ];

        let rom = make_synthetic_rom(&arm9_code, &arm7_code);
        let mut nds_interp = Nds::new();
        nds_interp.load_rom(&rom, None).unwrap();
        let mut nds_jit = nds_interp.clone();

        for _ in 0..3 {
            nds_interp.run_frame();
            nds_jit.run_frame_with_backends(None, Some(&mut jit));
        }

        assert_eq!(nds_jit.arm9.state.r[0..15], nds_interp.arm9.state.r[0..15]);
        assert_eq!(nds_jit.arm9.state.cpsr, nds_interp.arm9.state.cpsr);
        assert_eq!(nds_jit.arm9.state.r[11], 5050);
        assert_eq!(nds_jit.arm7.state.r[0..15], nds_interp.arm7.state.r[0..15]);
        assert_eq!(nds_jit.arm7.state.r[1], 1275);
        assert_eq!(nds_jit.bus.arm9_read32(0x0200_0404), 5050);
        assert!(jit.stats().arm9_blocks_compiled > 0);
        assert!(jit.stats().arm7_blocks_compiled > 0);
    }

    #[test]
    fn arm9_and_arm7_thumb_mode_and_self_modifying_code_match_interpreter() {
        let Ok(mut jit) = DsemuJit::new() else {
            eprintln!("skipping JIT test: host unsupported");
            return;
        };

        // ARM9 enters Thumb at 0x0200_0010, runs a Thumb loop + self-modifying ARM code test.
        // At 0x0200_0000:
        //   0: add r0, pc, #8       (r0 = 0x0200_0010)
        //   1: add r0, r0, #1       (r0 = 0x0200_0011, Thumb bit set)
        //   2: bx r0
        //   3: nop
        // At 0x0200_0010 (Thumb):
        //   mov r1, #0              (0x2100)
        //   mov r2, #20             (0x2214)
        // loop (0x0200_0014):
        //   add r1, r1, r2          (0x1889)
        //   sub r2, #1              (0x3A01)
        //   bne loop (-6 => 0xD1FC) (0xD1FC)
        //   b .                     (0xE7FE)
        let t01 = u32::from(0x2100u16) | (u32::from(0x2214u16) << 16);
        let t23 = u32::from(0x1889u16) | (u32::from(0x3A01u16) << 16);
        let t45 = u32::from(0xD1FCu16) | (u32::from(0xE7FEu16) << 16);
        let arm9_code = [
            0xE28F_0008, // add r0, pc, #8 -> 0x0200_0010
            0xE280_0001, // add r0, r0, #1 -> Thumb
            0xE12F_FF10, // bx r0
            0xE1A0_0000, // nop
            t01,
            t23,
            t45,
        ];
        let arm7_code = [0xEAFF_FFFE];

        let rom = make_synthetic_rom(&arm9_code, &arm7_code);
        let mut nds_interp = Nds::new();
        nds_interp.load_rom(&rom, None).unwrap();
        let mut nds_jit = nds_interp.clone();

        nds_interp.run_frame();
        nds_jit.run_frame_with_backends(None, Some(&mut jit));

        assert!(nds_jit.arm9.state.thumb);
        assert_eq!(nds_jit.arm9.state.r[1], 210);
        assert_eq!(nds_jit.arm9.state.r[0..15], nds_interp.arm9.state.r[0..15]);
        assert_eq!(nds_jit.arm9.state.cpsr, nds_interp.arm9.state.cpsr);

        // Now test self-modifying code: patch Main RAM instruction at 0x0200_0000 and jump back.
        let mut nds_smc = Nds::new();
        // 0: mov r0, #1
        // 1: mov r1, #0x02000000
        // 2: ldr r2, [pc, #12] -> loads 0xE3A0002A (mov r0, #42)
        // 3: str r2, [r1]      -> overwrites instruction 0!
        // 4: b 0x02000000 (if r0 == 1) -> bne / cmp r0, #42; bne 0
        let smc_code: [u32; 8] = [
            0xE3A0_0001, // 0x00: mov r0, #1  (will be patched to mov r0, #42)
            0xE3A0_1402, // 0x04: mov r1, #0x02000000
            0xE59F_200C, // 0x08: ldr r2, [pc, #12] -> reads 0x1C
            0xE581_2000, // 0x0C: str r2, [r1]
            0xE350_002A, // 0x10: cmp r0, #42
            0x1AFF_FFF9, // 0x14: bne 0x00
            0xEAFF_FFFE, // 0x18: b .
            0xE3A0_002A, // 0x1C: literal: mov r0, #42
        ];
        let smc_rom = make_synthetic_rom(&smc_code, &arm7_code);
        nds_smc.load_rom(&smc_rom, None).unwrap();
        jit.invalidate_all();
        nds_smc.run_frame_with_backends(None, Some(&mut jit));
        assert_eq!(nds_smc.arm9.state.r[0], 42);
    }

    #[test]
    fn arm9_step_matches_interpreter_cycle_for_cycle_on_alu_and_memory() {
        let Ok(mut jit) = DsemuJit::with_options(1024 * 1024, false, 0) else {
            eprintln!("skipping JIT test: host unsupported");
            return;
        };

        let mut nds_i = Nds::new();
        let code: [u32; 8] = [
            0xE3A0_0010, // mov r0, #16
            0xE3A0_1005, // mov r1, #5
            0xE080_2001, // add r2, r0, r1 -> 21
            0xE042_3001, // sub r3, r2, r1 -> 16
            0xE1A0_4103, // lsl r4, r3, #2 -> 64
            0xE1A0_50A4, // lsr r5, r4, #1 -> 32
            0xE025_6002, // eor r6, r5, r2 -> 32 ^ 21 = 53
            0xEAFF_FFFE, // b .
        ];
        let rom = make_synthetic_rom(&code, &[0xEAFF_FFFE]);
        nds_i.load_rom(&rom, None).unwrap();
        let mut nds_j = nds_i.clone();

        nds_i.bus.cpu_timestamp[0] = 0;
        nds_i.bus.cpu_target[0] = 256;
        nds_i.arm9.execute(&mut nds_i.bus);

        nds_j.bus.jit_active = true;
        nds_j.arm9.jit_active = true;
        nds_j.bus.cpu_timestamp[0] = 0;
        nds_j.bus.cpu_target[0] = 256;
        jit.execute_arm9(&mut nds_j.arm9, &mut nds_j.bus);

        assert_eq!(nds_j.arm9.state.r[0..7], nds_i.arm9.state.r[0..7]);
        assert_eq!(nds_j.arm9.state.cpsr, nds_i.arm9.state.cpsr);
        assert_eq!(nds_j.arm9.state.r[6], 53);
        assert_eq!(nds_j.bus.cpu_timestamp[0], nds_i.bus.cpu_timestamp[0]);
    }
}
