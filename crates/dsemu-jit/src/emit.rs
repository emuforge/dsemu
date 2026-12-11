//! Ultra-lean Cranelift IR emission helpers shared by the ARM and Thumb translators.
//!
//! Uses a straight-line intra-block register cache backed by `ArmState` in L1 cache (with only
//! `ts_var` as a cross-block SSA variable), a single shared cold SMC exit block per function,
//! and hoisted memory pointers so compiled superblocks stay tiny and L1 I-cache friendly.

use std::collections::HashMap;
use std::mem::offset_of;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    AbiParam, Block, InstBuilder, MemFlags, SigRef, Signature, Value, types,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, Variable};
use dsemu_core::arm::ArmState;

use crate::cache::{
    ARM7_L1_MASK, ARM9_L1_MASK, FASTMEM_PAGES, FastMemPage, L1Entry, arm7_l1_index, arm9_l1_index,
};
use crate::runtime::{HelperTable, JitCtx};

/// Static properties of the superblock / local CFG being compiled.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BlockConfig {
    pub is_arm9: bool,
    pub thumb: bool,
    pub start_pc: u32,
    pub is_itcm: bool,
    pub rcc: i32,
    /// Upper 32 bits of the L1 tag with bit 32 (`thumb`) cleared, for inline tail-call chaining.
    pub tag_hi_no_thumb: u64,
    pub arm9_itcm_size: u32,
    pub arm9_itcm_fast_rd: bool,
    pub arm9_itcm_fast_exec: bool,
    pub arm9_itcm_rcc: i32,
    pub dtcm_base: u32,
    pub dtcm_mask: u32,
    pub arm9_main_fast_rw: bool,
    pub arm9_main_fast_exec: bool,
    pub arm9_main_rcc: i32,
    pub arm9_main_t16: i32,
    pub arm9_main_t32: i32,
    pub arm9_main_t32s: i32,
    pub swram7_base: u32,
    pub swram7_mask: u32,
    pub arm7_timings: [i32; 4],
}

impl BlockConfig {
    /// Returns the `R[15]` prefetch value while executing the instruction at `pc`.
    #[inline]
    pub(crate) const fn pf(&self, pc: u32) -> u32 {
        pc.wrapping_add(if self.thumb { 4 } else { 8 })
    }

    /// Computes ARM9 `state.code_cycles` for the instruction at `pc` (prefetch at `pf`).
    #[inline]
    pub(crate) const fn arm9_code_cycles(&self, pc: u32) -> i32 {
        let pf = self.pf(pc);
        if self.thumb && (pf & 2) != 0 {
            return 0;
        }
        if self.is_itcm {
            1
        } else if self.rcc == 0xFF {
            if (pf & 0x1F) == 0 { 3 } else { 1 }
        } else {
            self.rcc
        }
    }

    /// Computes the sequential code-only cycle cost (`add_cycles_c`) for instruction at `pc`.
    #[inline]
    pub(crate) const fn seq_cycles(&self, pc: u32) -> i32 {
        if self.is_arm9 {
            self.arm9_code_cycles(pc)
        } else if self.thumb {
            self.arm7_timings[1]
        } else {
            self.arm7_timings[3]
        }
    }

    /// Computes `add_cycles_ci(num_i)` for instruction at `pc`.
    #[inline]
    pub(crate) const fn ci_cycles(&self, pc: u32, num_i: i32) -> i32 {
        if self.is_arm9 {
            self.arm9_code_cycles(pc) + num_i
        } else {
            let idx = if self.thumb { 0 } else { 2 };
            self.arm7_timings[idx] + num_i
        }
    }

    /// Computes exact ARM9 load/store total cycles for data access costing `num_d`.
    #[inline]
    pub(crate) const fn arm9_mem_cycles(&self, pc: u32, num_d: i32) -> i32 {
        let num_c = self.arm9_code_cycles(pc);
        let a = num_c + num_d - 6;
        let b = if num_c > num_d { num_c } else { num_d };
        if a > b { a } else { b }
    }

    /// Computes exact ARM7 load/store total cycles (`is_load` => `cdi`, `!is_load` => `cd`).
    #[inline]
    pub(crate) const fn arm7_mem_cycles(
        &self,
        is_load: bool,
        data_rgn_top: u32,
        num_d: i32,
    ) -> i32 {
        let idx = if self.thumb { 0 } else { 2 };
        let mut num_c = self.arm7_timings[idx];
        let mut d = num_d;
        let code_rgn = self.start_pc >> 24;
        if data_rgn_top == 0x02 {
            if code_rgn == 0x02 {
                num_c + d
            } else {
                if is_load {
                    num_c += 1;
                }
                let a = num_c + d - 3;
                let b = if num_c > d { num_c } else { d };
                if a > b { a } else { b }
            }
        } else if code_rgn == 0x02 {
            if is_load {
                d += 1;
            }
            let a = num_c + d - 3;
            let b = if num_c > d { num_c } else { d };
            if a > b { a } else { b }
        } else if is_load {
            num_c + d + 1
        } else {
            num_c + d
        }
    }

    /// Computes exact inline branch cycles when staying within the same 4 KB (ARM9) / 32 KB (ARM7) page.
    #[inline]
    pub(crate) fn same_page_branch_cycles(&self, target_pc: u32, target_thumb: bool) -> i32 {
        if self.is_arm9 {
            let branch_c = || -> i32 {
                if self.is_itcm {
                    1
                } else if self.rcc == 0xFF {
                    3
                } else {
                    self.rcc
                }
            };
            let seq_c = |addr: u32| -> i32 {
                if self.is_itcm {
                    1
                } else if self.rcc == 0xFF {
                    if (addr & 0x1F) == 0 { 3 } else { 1 }
                } else {
                    self.rcc
                }
            };
            if target_thumb {
                let addr = target_pc & !1;
                if (addr & 2) != 0 { branch_c() + seq_c(addr.wrapping_add(2)) } else { branch_c() }
            } else {
                let addr = target_pc & !3;
                branch_c() + seq_c(addr.wrapping_add(4))
            }
        } else if target_thumb {
            self.arm7_timings[0] + self.arm7_timings[1]
        } else {
            self.arm7_timings[2] + self.arm7_timings[3]
        }
    }

    /// Returns true if a direct branch to `target_pc` stays within the same timing/PU page.
    #[inline]
    pub(crate) const fn is_same_page(&self, target_pc: u32) -> bool {
        if self.is_arm9 {
            (target_pc >> 12) == (self.start_pc >> 12)
        } else {
            (target_pc >> 15) == (self.start_pc >> 15)
        }
    }

    /// Returns true if a compile-time address falls inside ARM9 DTCM.
    #[inline]
    pub(crate) const fn is_const_dtcm(&self, addr: u32) -> bool {
        self.dtcm_mask != 0 && (addr & self.dtcm_mask) == self.dtcm_base
    }

    /// Computes exact ARM9 Main RAM direct-branch cycles for `target_pc` / `target_thumb`.
    #[inline]
    pub(crate) const fn arm9_main_branch_cycles(&self, target_pc: u32, target_thumb: bool) -> i32 {
        let rcc = self.arm9_main_rcc;
        let c0 = if rcc == 0xFF { 3 } else { rcc };
        if target_thumb {
            let addr = target_pc & !1;
            if (addr & 2) != 0 {
                let next = addr.wrapping_add(2);
                let c1 = if rcc == 0xFF { if (next & 0x1F) == 0 { 3 } else { 1 } } else { rcc };
                c0 + c1
            } else {
                c0
            }
        } else {
            let addr = target_pc & !3;
            let next = addr.wrapping_add(4);
            let c1 = if rcc == 0xFF { if (next & 0x1F) == 0 { 3 } else { 1 } } else { rcc };
            c0 + c1
        }
    }

    /// Computes the upper L1 tag bits (with bit 32 `thumb` cleared) for an ARM9 target in
    /// ITCM (`target_is_itcm = true`, `target_rcc = arm9_itcm_rcc`) or Main RAM (`false`, `arm9_main_rcc`).
    #[inline]
    pub(crate) fn arm9_target_tag_hi(&self, target_is_itcm: bool, target_rcc: i32) -> u64 {
        let base = self.tag_hi_no_thumb & !(1u64 << 33) & !(0xFFu64 << 34);
        base | (u64::from(target_is_itcm) << 33) | (u64::from((target_rcc & 0xFF) as u32) << 34)
    }
}

/// Memory access width for inline fast-path loads and stores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemWidth {
    U8,
    S8,
    U16,
    S16,
    U32,
}

/// Cranelift IR emitter for a local multi-block CFG (superblock) inside one 1 KB page.
pub(crate) struct BlockEmitter<'a, 'b> {
    pub cfg: BlockConfig,
    pub fb: FunctionBuilder<'a>,
    pub ptr_ty: types::Type,
    pub ctx_ptr: Value,
    pub state_ptr: Value,

    /// Intra-CFG branch target blocks (`pc -> Cranelift Block`), sealed at `finish()`.
    pub leaders: HashMap<u32, Block>,
    /// Shared cold SMC exit block `(addr: I32, pf: I32, rgn: I32)`, created lazily on first store.
    smc_exit_blk: Option<Block>,
    /// Whether any instruction in the unit may touch I/O or helpers.
    pub touched_io: bool,
    /// True when the single-block loop is a proven pure read-only idle loop eligible for cycle-exact fast-forward.
    pub is_idle_loop: bool,
    /// Initial `ts` loaded at function entry (used by idle-loop fast-forward to measure exact iteration cycles).
    entry_ts: Value,
    /// Set to `1` inside slow-path I/O reads so idle-loop skipping only triggers on pure RAM/DTCM/WRAM loops.
    slow_io_var: Option<Variable>,

    // Straight-line intra-block register cache (flushed at sub-block boundaries and slow paths).
    cached_r: [Option<Value>; 15],
    cached_dirty: u16,
    cached_cpsr: Option<Value>,
    cached_cpsr_dirty: bool,

    /// Accumulated cycles since last `ts_var` update (folded into one `iadd_imm` per sub-block/call).
    pending_cycles: i32,
    /// Single cross-block SSA variable for CPU timestamp.
    pub ts_var: Variable,

    // Cached Cranelift helper signatures.
    sig_read: SigRef,
    sig_write: SigRef,
    sig_jump: SigRef,
    sig_interp: SigRef,
    /// `CallConv::Tail` signature `fn(*mut JitCtx)` for zero-overhead block-to-block tail chaining.
    sig_tail: SigRef,
    _phantom: std::marker::PhantomData<&'b ()>,
}

impl<'a, 'b> BlockEmitter<'a, 'b> {
    /// Initializes the entry block with minimal live state (`ctx_ptr`, `state_ptr`, `ts_var`),
    /// creates leader blocks for all intra-CFG targets, and jumps to `leaders[&cfg.start_pc]`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        mut fb: FunctionBuilder<'a>,
        ptr_ty: types::Type,
        call_conv: CallConv,
        cfg: BlockConfig,
        leader_pcs: &[u32],
        may_touch_io: bool,
        is_idle_loop: bool,
    ) -> Self {
        let entry = fb.create_block();
        fb.append_block_params_for_function_params(entry);
        fb.switch_to_block(entry);
        fb.seal_block(entry);

        let ctx_ptr = fb.block_params(entry)[0];
        let state_ptr =
            fb.ins().load(ptr_ty, MemFlags::trusted(), ctx_ptr, offset_of!(JitCtx, state) as i32);

        let ts_var = fb.declare_var(types::I64);
        let init_ts =
            fb.ins().load(types::I64, MemFlags::trusted(), ctx_ptr, offset_of!(JitCtx, ts) as i32);
        fb.def_var(ts_var, init_ts);

        let slow_io_var = if is_idle_loop {
            let v = fb.declare_var(types::I8);
            let zero = fb.ins().iconst(types::I8, 0);
            fb.def_var(v, zero);
            Some(v)
        } else {
            None
        };

        // Import helper signatures once.
        let mut s_read = Signature::new(call_conv);
        s_read.params.extend([
            AbiParam::new(ptr_ty),
            AbiParam::new(types::I32),
            AbiParam::new(types::I32),
        ]);
        s_read.returns.push(AbiParam::new(types::I32));
        let sig_read = fb.import_signature(s_read);

        let mut s_write = Signature::new(call_conv);
        s_write.params.extend([
            AbiParam::new(ptr_ty),
            AbiParam::new(types::I32),
            AbiParam::new(types::I32),
            AbiParam::new(types::I32),
        ]);
        let sig_write = fb.import_signature(s_write);

        let mut s_jump = Signature::new(call_conv);
        s_jump.params.extend([
            AbiParam::new(ptr_ty),
            AbiParam::new(types::I32),
            AbiParam::new(types::I32),
        ]);
        let sig_jump = fb.import_signature(s_jump);

        let mut s_interp = Signature::new(call_conv);
        s_interp.params.extend([
            AbiParam::new(ptr_ty),
            AbiParam::new(types::I32),
            AbiParam::new(types::I32),
            AbiParam::new(types::I32),
        ]);
        let sig_interp = fb.import_signature(s_interp);

        let mut s_tail = Signature::new(CallConv::Tail);
        s_tail.params.push(AbiParam::new(ptr_ty));
        let sig_tail = fb.import_signature(s_tail);

        let mut leaders = HashMap::with_capacity(leader_pcs.len().max(1));
        for &lpc in leader_pcs {
            let blk = fb.create_block();
            leaders.insert(lpc, blk);
        }
        let start_blk = *leaders.entry(cfg.start_pc).or_insert_with(|| fb.create_block());
        fb.ins().jump(start_blk, &[]);
        fb.switch_to_block(start_blk);

        Self {
            cfg,
            fb,
            ptr_ty,
            ctx_ptr,
            state_ptr,
            leaders,
            smc_exit_blk: None,
            touched_io: may_touch_io,
            is_idle_loop,
            entry_ts: init_ts,
            slow_io_var,
            cached_r: [None; 15],
            cached_dirty: 0,
            cached_cpsr: None,
            cached_cpsr_dirty: false,
            pending_cycles: 0,
            ts_var,
            sig_read,
            sig_write,
            sig_jump,
            sig_interp,
            sig_tail,
            _phantom: std::marker::PhantomData,
        }
    }

    #[inline]
    fn load_ctx_ptr_field(&mut self, offset: usize) -> Value {
        self.fb.ins().load(self.ptr_ty, MemFlags::trusted(), self.ctx_ptr, offset as i32)
    }

    /// Switches to a new CFG leader block with a clean intra-block register cache.
    pub(crate) fn begin_leader_block(&mut self, blk: Block) {
        self.fb.switch_to_block(blk);
        self.clear_cache();
        self.pending_cycles = 0;
    }

    /// Clears the intra-block register cache (without writing back).
    #[inline]
    pub(crate) fn clear_cache(&mut self) {
        self.cached_r = [None; 15];
        self.cached_dirty = 0;
        self.cached_cpsr = None;
        self.cached_cpsr_dirty = false;
    }

    /// Writes any dirty cached registers and pending cycles to `ArmState` / `ts_var`, keeping cached values readable.
    pub(crate) fn flush_dirty_regs(&mut self) {
        let mut mask = self.cached_dirty;
        self.cached_dirty = 0;
        while mask != 0 {
            let reg = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if let Some(v) = self.cached_r[reg] {
                let off = offset_of!(ArmState, r) as i32 + (reg as i32) * 4;
                self.fb.ins().store(MemFlags::trusted(), v, self.state_ptr, off);
            }
        }
        if self.cached_cpsr_dirty {
            self.cached_cpsr_dirty = false;
            if let Some(cpsr) = self.cached_cpsr {
                self.fb.ins().store(
                    MemFlags::trusted(),
                    cpsr,
                    self.state_ptr,
                    offset_of!(ArmState, cpsr) as i32,
                );
            }
        }
    }

    /// Emits stores for dirty cached registers without clearing `cached_dirty` (for cold side exits).
    fn emit_dirty_stores_non_destructive(&mut self) {
        let mut mask = self.cached_dirty;
        while mask != 0 {
            let reg = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if let Some(v) = self.cached_r[reg] {
                let off = offset_of!(ArmState, r) as i32 + (reg as i32) * 4;
                self.fb.ins().store(MemFlags::trusted(), v, self.state_ptr, off);
            }
        }
        if self.cached_cpsr_dirty
            && let Some(cpsr) = self.cached_cpsr
        {
            self.fb.ins().store(
                MemFlags::trusted(),
                cpsr,
                self.state_ptr,
                offset_of!(ArmState, cpsr) as i32,
            );
        }
    }

    /// Folds `pending_cycles` into `ts_var` and resets `pending_cycles` to 0.
    #[inline]
    pub(crate) fn flush_cycles_to_var(&mut self) {
        if self.pending_cycles != 0 {
            let ts = self.fb.use_var(self.ts_var);
            let next = self.fb.ins().iadd_imm(ts, i64::from(self.pending_cycles));
            self.fb.def_var(self.ts_var, next);
            self.pending_cycles = 0;
        }
    }

    /// Flushes dirty regs + pending cycles to `ArmState` and `JitCtx::ts`.
    pub(crate) fn flush_all_to_mem(&mut self) {
        self.flush_dirty_regs();
        self.flush_cycles_to_var();
        let ts = self.fb.use_var(self.ts_var);
        self.fb.ins().store(MemFlags::trusted(), ts, self.ctx_ptr, offset_of!(JitCtx, ts) as i32);
    }

    /// Reads register `reg` (`0..=15`) while executing at `pc`.
    #[inline]
    pub(crate) fn get_r(&mut self, reg: usize, pc: u32) -> Value {
        if reg == 15 {
            return self.fb.ins().iconst(types::I32, i64::from(self.cfg.pf(pc)));
        }
        if let Some(v) = self.cached_r[reg] {
            return v;
        }
        let off = offset_of!(ArmState, r) as i32 + (reg as i32) * 4;
        let v = self.fb.ins().load(types::I32, MemFlags::trusted(), self.state_ptr, off);
        self.cached_r[reg] = Some(v);
        v
    }

    /// Writes register `reg` (`0..15`).
    #[inline]
    pub(crate) fn set_r(&mut self, reg: usize, val: Value) {
        debug_assert!(reg < 15);
        self.cached_r[reg] = Some(val);
        self.cached_dirty |= 1 << reg;
    }

    /// Reads `CPSR`.
    #[inline]
    pub(crate) fn get_cpsr(&mut self) -> Value {
        if let Some(v) = self.cached_cpsr {
            return v;
        }
        let v = self.fb.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.state_ptr,
            offset_of!(ArmState, cpsr) as i32,
        );
        self.cached_cpsr = Some(v);
        v
    }

    /// Writes `CPSR`.
    #[inline]
    pub(crate) fn set_cpsr(&mut self, val: Value) {
        self.cached_cpsr = Some(val);
        self.cached_cpsr_dirty = true;
    }

    /// Accumulates constant instruction cycles (folded into a single add before branches/calls).
    #[inline]
    pub(crate) fn add_cycles(&mut self, cycles: i32) {
        self.pending_cycles += cycles;
    }

    /// Stores `r[15] = val` directly to `ArmState`.
    #[inline]
    pub(crate) fn store_r15_const(&mut self, val: u32) {
        let v = self.fb.ins().iconst(types::I32, i64::from(val));
        let off = offset_of!(ArmState, r) as i32 + 15 * 4;
        self.fb.ins().store(MemFlags::trusted(), v, self.state_ptr, off);
    }

    /// Flushes state, stores `r[15] = next_r15`, and returns from the block (without chaining).
    pub(crate) fn exit_with_r15(&mut self, next_r15: u32) {
        self.flush_all_to_mem();
        self.store_r15_const(next_r15);
        self.fb.ins().return_(&[]);
        self.clear_cache();
    }

    /// Flushes state and tail-calls the next compiled block at `(next_pc, target_thumb)` directly
    /// via L1 lookup when `ts < ctx.target` and the L1 tag matches; otherwise stores `r[15]` and returns.
    pub(crate) fn exit_chain_const(&mut self, next_pc: u32, target_thumb: bool) {
        self.exit_chain_const_with_tag(next_pc, target_thumb, self.cfg.tag_hi_no_thumb);
    }

    /// Same as [`Self::exit_chain_const`] with an explicit target `tag_hi_no_thumb` (used for
    /// cross-region Main RAM <-> ITCM tail-call chaining).
    pub(crate) fn exit_chain_const_with_tag(
        &mut self,
        next_pc: u32,
        target_thumb: bool,
        tag_hi_no_thumb: u64,
    ) {
        self.flush_all_to_mem();
        let aligned_pc = if target_thumb { next_pc & !1 } else { next_pc & !3 };
        let next_r15 = aligned_pc.wrapping_add(if target_thumb { 2 } else { 4 });

        let ts = self.fb.use_var(self.ts_var);
        let target_ts = self.fb.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, target) as i32,
        );
        let cont = self.fb.ins().icmp(IntCC::UnsignedLessThan, ts, target_ts);
        let check_l1 = self.fb.create_block();
        let ret_blk = self.fb.create_block();
        self.fb.ins().brif(cont, check_l1, &[], ret_blk, &[]);
        self.fb.seal_block(check_l1);

        self.fb.switch_to_block(check_l1);
        let idx =
            if self.cfg.is_arm9 { arm9_l1_index(aligned_pc) } else { arm7_l1_index(aligned_pc) };
        let entry_sz = std::mem::size_of::<L1Entry>();
        let byte_off = (idx * entry_sz) as i32;
        let l1_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, l1));
        let entry_tag = self.fb.ins().load(
            types::I64,
            MemFlags::trusted(),
            l1_ptr,
            byte_off + offset_of!(L1Entry, tag) as i32,
        );
        let expected_tag =
            u64::from(aligned_pc) | (u64::from(target_thumb) << 32) | tag_hi_no_thumb;
        let tag_ok = self.fb.ins().icmp_imm(IntCC::Equal, entry_tag, expected_tag as i64);
        let tail_blk = self.fb.create_block();
        self.fb.ins().brif(tag_ok, tail_blk, &[], ret_blk, &[]);
        self.fb.seal_block(tail_blk);

        self.fb.switch_to_block(tail_blk);
        let next_fn = self.fb.ins().load(
            self.ptr_ty,
            MemFlags::trusted(),
            l1_ptr,
            byte_off + offset_of!(L1Entry, func) as i32,
        );
        self.fb.ins().return_call_indirect(self.sig_tail, next_fn, &[self.ctx_ptr]);

        self.fb.seal_block(ret_blk);
        self.fb.switch_to_block(ret_blk);
        self.store_r15_const(next_r15);
        self.fb.ins().return_(&[]);
        self.clear_cache();
    }

    /// Emits dynamic L1 tail-call chaining for `BX`/`POP {pc}` (`ts` already stored in `ctx`).
    fn emit_dyn_tail_chain_with_tag(
        &mut self,
        next_pc: Value,
        is_t: Value,
        r15: Value,
        nts: Value,
        tag_hi_no_thumb: u64,
    ) {
        let target_ts = self.fb.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, target) as i32,
        );
        let cont = self.fb.ins().icmp(IntCC::UnsignedLessThan, nts, target_ts);
        let check_l1 = self.fb.create_block();
        let ret_blk = self.fb.create_block();
        self.fb.ins().brif(cont, check_l1, &[], ret_blk, &[]);
        self.fb.seal_block(check_l1);

        self.fb.switch_to_block(check_l1);
        let (l1_mask, fold_shift) =
            if self.cfg.is_arm9 { (ARM9_L1_MASK, 17i64) } else { (ARM7_L1_MASK, 16i64) };
        let s1 = self.fb.ins().ushr_imm(next_pc, 1);
        let s2 = self.fb.ins().ushr_imm(next_pc, fold_shift);
        let folded = self.fb.ins().bxor(s1, s2);
        let idx32 = self.fb.ins().band_imm(folded, l1_mask as i64);
        let idx_p = if self.ptr_ty == types::I64 {
            self.fb.ins().uextend(types::I64, idx32)
        } else {
            idx32
        };
        let shift_sz = std::mem::size_of::<L1Entry>().trailing_zeros() as i64;
        let byte_off = self.fb.ins().ishl_imm(idx_p, shift_sz);
        let l1_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, l1));
        let slot_ptr = self.fb.ins().iadd(l1_ptr, byte_off);
        let entry_tag = self.fb.ins().load(
            types::I64,
            MemFlags::trusted(),
            slot_ptr,
            offset_of!(L1Entry, tag) as i32,
        );
        let pc64 = self.fb.ins().uextend(types::I64, next_pc);
        let t64 = self.fb.ins().uextend(types::I64, is_t);
        let t_hi = self.fb.ins().ishl_imm(t64, 32);
        let hi_const = self.fb.ins().iconst(types::I64, tag_hi_no_thumb as i64);
        let tag_a = self.fb.ins().bor(pc64, t_hi);
        let expected_tag = self.fb.ins().bor(tag_a, hi_const);
        let tag_ok = self.fb.ins().icmp(IntCC::Equal, entry_tag, expected_tag);
        let tail_blk = self.fb.create_block();
        self.fb.ins().brif(tag_ok, tail_blk, &[], ret_blk, &[]);
        self.fb.seal_block(tail_blk);

        self.fb.switch_to_block(tail_blk);
        let next_fn = self.fb.ins().load(
            self.ptr_ty,
            MemFlags::trusted(),
            slot_ptr,
            offset_of!(L1Entry, func) as i32,
        );
        self.fb.ins().return_call_indirect(self.sig_tail, next_fn, &[self.ctx_ptr]);

        self.fb.seal_block(ret_blk);
        self.fb.switch_to_block(ret_blk);
        let r15_off = offset_of!(ArmState, r) as i32 + 15 * 4;
        self.fb.ins().store(MemFlags::trusted(), r15, self.state_ptr, r15_off);
        self.fb.ins().return_(&[]);
    }

    /// Emits dynamic L1 tail-call chaining for an intra-region `BX`/`POP {pc}` (`ts` already stored in `ctx`).
    fn emit_dyn_tail_chain(&mut self, next_pc: Value, is_t: Value, r15: Value, nts: Value) {
        self.emit_dyn_tail_chain_with_tag(next_pc, is_t, r15, nts, self.cfg.tag_hi_no_thumb);
    }

    /// Emits a direct branch from `from_pc` to `target_pc` (with `target_thumb`),
    /// jumping directly inside the CFG when `target_pc` is a local leader.
    pub(crate) fn emit_direct_branch(&mut self, from_pc: u32, target_pc: u32, target_thumb: bool) {
        if target_thumb == self.cfg.thumb
            && let Some(&dst_blk) = self.leaders.get(&target_pc)
        {
            let cyc = self.cfg.same_page_branch_cycles(target_pc, target_thumb);
            self.add_cycles(cyc);
            self.flush_dirty_regs();
            self.flush_cycles_to_var();
            self.clear_cache();

            if target_pc <= from_pc {
                let ts = self.fb.use_var(self.ts_var);
                let target = self.fb.ins().load(
                    types::I64,
                    MemFlags::trusted(),
                    self.ctx_ptr,
                    offset_of!(JitCtx, target) as i32,
                );
                let cont = self.fb.ins().icmp(IntCC::UnsignedLessThan, ts, target);
                let exit_blk = self.fb.create_block();

                // Cycle-exact idle-loop skipping (melonDS ARMJIT design): if this single-block
                // read-only spin loop took a back-edge to `start_pc` without touching slow I/O,
                // advance `ts` straight to `target` rounded up to an exact iteration multiple.
                let next_target_blk = if self.is_idle_loop && target_pc == self.cfg.start_pc {
                    self.fb.create_block()
                } else {
                    dst_blk
                };

                if self.touched_io {
                    let check_ev = self.fb.create_block();
                    self.fb.ins().brif(cont, check_ev, &[], exit_blk, &[]);
                    self.fb.seal_block(check_ev);
                    self.fb.switch_to_block(check_ev);
                    let ev_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, event_mask));
                    let ev = self.fb.ins().load(types::I8, MemFlags::trusted(), ev_ptr, 0);
                    let ev32 = self.fb.ins().uextend(types::I32, ev);
                    let cpsr = self.fb.ins().load(
                        types::I32,
                        MemFlags::trusted(),
                        self.state_ptr,
                        offset_of!(ArmState, cpsr) as i32,
                    );
                    // Mask bit 0 (IRQ pending) when CPSR.I (bit 7) is set so masked IRQs never
                    // force spurious per-iteration block exits.
                    let irq_dis = self.fb.ins().ushr_imm(cpsr, 7);
                    let irq_bit = self.fb.ins().band_imm(irq_dis, 1);
                    let not_irq = self.fb.ins().bnot(irq_bit);
                    let eff_ev = self.fb.ins().band(ev32, not_irq);
                    let no_ev = self.fb.ins().icmp_imm(IntCC::Equal, eff_ev, 0);
                    self.fb.ins().brif(no_ev, next_target_blk, &[], exit_blk, &[]);
                } else {
                    self.fb.ins().brif(cont, next_target_blk, &[], exit_blk, &[]);
                }

                if self.is_idle_loop && target_pc == self.cfg.start_pc {
                    self.fb.seal_block(next_target_blk);
                    self.fb.switch_to_block(next_target_blk);
                    let slow_io = self.fb.use_var(self.slow_io_var.unwrap());
                    let is_pure = self.fb.ins().icmp_imm(IntCC::Equal, slow_io, 0);
                    let skip_blk = self.fb.create_block();
                    self.fb.ins().brif(is_pure, skip_blk, &[], dst_blk, &[]);
                    self.fb.seal_block(skip_blk);

                    self.fb.switch_to_block(skip_blk);
                    let iter_cyc = self.fb.ins().isub(ts, self.entry_ts);
                    let rem = self.fb.ins().isub(target, ts);
                    let rem_m1 = self.fb.ins().iadd_imm(rem, -1);
                    let q = self.fb.ins().udiv(rem_m1, iter_cyc);
                    let iters = self.fb.ins().iadd_imm(q, 1);
                    let delta = self.fb.ins().imul(iters, iter_cyc);
                    let skipped_ts = self.fb.ins().iadd(ts, delta);
                    self.fb.ins().store(
                        MemFlags::trusted(),
                        skipped_ts,
                        self.ctx_ptr,
                        offset_of!(JitCtx, ts) as i32,
                    );
                    let r15 = target_pc.wrapping_add(if target_thumb { 2 } else { 4 });
                    self.store_r15_const(r15);
                    self.fb.ins().return_(&[]);
                }

                self.fb.seal_block(exit_blk);
                self.fb.switch_to_block(exit_blk);
                let r15 = target_pc.wrapping_add(if target_thumb { 2 } else { 4 });
                self.exit_with_r15(r15);
            } else {
                self.fb.ins().jump(dst_blk, &[]);
            }
            return;
        }

        self.emit_direct_exit_branch(target_pc, target_thumb);
    }

    /// Emits a direct branch/call (`B` or `BL`) exit to `target_pc` / `target_thumb`, inlining
    /// same-page, ARM9 Main RAM / ITCM (including Main RAM <-> ITCM), and ARM7 WRAM/Shared WRAM transitions.
    pub(crate) fn emit_direct_exit_branch(&mut self, target_pc: u32, target_thumb: bool) {
        let to_arm9_itcm =
            self.cfg.is_arm9 && self.cfg.arm9_itcm_fast_exec && target_pc < self.cfg.arm9_itcm_size;
        let to_arm9_main = self.cfg.is_arm9
            && !to_arm9_itcm
            && self.cfg.arm9_main_fast_exec
            && self.cfg.arm9_itcm_size <= 0x0200_0000
            && (target_pc & 0xFFC0_0000) == 0x0200_0000;
        let same_region_arm7_wram = !self.cfg.is_arm9
            && (self.cfg.start_pc & 0xFF00_0000) == 0x0300_0000
            && (target_pc & 0xFF00_0000) == 0x0300_0000;

        if self.cfg.is_same_page(target_pc) || to_arm9_itcm || to_arm9_main || same_region_arm7_wram
        {
            let (cyc, target_tag_hi, new_rcc) = if same_region_arm7_wram {
                (2, self.cfg.tag_hi_no_thumb, None)
            } else if to_arm9_itcm {
                let c = if target_thumb && (target_pc & 2) == 0 { 1 } else { 2 };
                let rcc = self.cfg.arm9_itcm_rcc;
                let upd = if rcc != self.cfg.rcc { Some(rcc) } else { None };
                (c, self.cfg.arm9_target_tag_hi(true, rcc), upd)
            } else if to_arm9_main {
                let c = self.cfg.arm9_main_branch_cycles(target_pc, target_thumb);
                let rcc = self.cfg.arm9_main_rcc;
                let upd = if rcc != self.cfg.rcc { Some(rcc) } else { None };
                (c, self.cfg.arm9_target_tag_hi(false, rcc), upd)
            } else {
                (
                    self.cfg.same_page_branch_cycles(target_pc, target_thumb),
                    self.cfg.tag_hi_no_thumb,
                    None,
                )
            };
            self.add_cycles(cyc);
            if let Some(rcc) = new_rcc {
                let rcc_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, rcc_ptr));
                let rcc_v = self.fb.ins().iconst(types::I32, i64::from(rcc));
                self.fb.ins().store(MemFlags::trusted(), rcc_v, rcc_ptr, 0);
            }
            if target_thumb != self.cfg.thumb {
                let cpsr = self.get_cpsr();
                let next_cpsr = if target_thumb {
                    self.fb.ins().bor_imm(cpsr, 0x20)
                } else {
                    self.fb.ins().band_imm(cpsr, !0x20i64)
                };
                self.set_cpsr(next_cpsr);
                let tb = self.fb.ins().iconst(types::I8, i64::from(u8::from(target_thumb)));
                self.fb.ins().store(
                    MemFlags::trusted(),
                    tb,
                    self.state_ptr,
                    offset_of!(ArmState, thumb) as i32,
                );
            }
            self.exit_chain_const_with_tag(target_pc, target_thumb, target_tag_hi);
        } else {
            let addr = if target_thumb { (target_pc & !1) | 1 } else { target_pc & !3 };
            let target_val = self.fb.ins().iconst(types::I32, i64::from(addr));
            self.emit_jump_to_helper(target_val, false);
        }
    }

    /// Calls `helpers.jump_to(ctx, target_addr, restore_cpsr)` and returns from the block,
    /// with an inline fast path for intra-region ARM9 Main RAM and ARM7 WRAM/Shared WRAM returns.
    pub(crate) fn emit_jump_to_helper(&mut self, target_addr: Value, restore_cpsr: bool) {
        if !restore_cpsr && !self.cfg.is_arm9 && (self.cfg.start_pc & 0xFF00_0000) == 0x0300_0000 {
            // ARM7 fast-path BX / POP {pc} staying inside 0x03xx_xxxx (WRAM7 + Shared WRAM).
            let hi = self.fb.ins().band_imm(target_addr, 0xFF00_0000u32 as i64);
            let is_wram = self.fb.ins().icmp_imm(IntCC::Equal, hi, 0x0300_0000);
            let fast_blk = self.fb.create_block();
            let slow_blk = self.fb.create_block();
            self.fb.ins().brif(is_wram, fast_blk, &[], slow_blk, &[]);
            self.fb.seal_block(fast_blk);
            self.fb.seal_block(slow_blk);

            let saved_cpsr = self.cached_cpsr;
            let saved_cpsr_dirty = self.cached_cpsr_dirty;
            let saved_pending = self.pending_cycles;
            self.fb.switch_to_block(fast_blk);
            let is_t = self.fb.ins().band_imm(target_addr, 1);
            let t_flag = self.fb.ins().icmp_imm(IntCC::NotEqual, is_t, 0);
            let tb = self.fb.ins().ireduce(types::I8, is_t);
            self.fb.ins().store(
                MemFlags::trusted(),
                tb,
                self.state_ptr,
                offset_of!(ArmState, thumb) as i32,
            );
            let cpsr = self.get_cpsr();
            let cpsr_cl = self.fb.ins().band_imm(cpsr, !0x20i64);
            let t_bit = self.fb.ins().ishl_imm(is_t, 5);
            let next_cpsr = self.fb.ins().bor(cpsr_cl, t_bit);
            self.set_cpsr(next_cpsr);
            let t_addr = self.fb.ins().band_imm(target_addr, !1i64);
            let t_r15 = self.fb.ins().iadd_imm(t_addr, 2);
            let a_addr = self.fb.ins().band_imm(target_addr, !3i64);
            let a_r15 = self.fb.ins().iadd_imm(a_addr, 4);
            let next_pc = self.fb.ins().select(t_flag, t_addr, a_addr);
            let r15 = self.fb.ins().select(t_flag, t_r15, a_r15);
            self.add_cycles(2);
            self.emit_dirty_stores_non_destructive();
            let ts = self.fb.use_var(self.ts_var);
            let nts = self.fb.ins().iadd_imm(ts, i64::from(self.pending_cycles));
            self.fb.ins().store(
                MemFlags::trusted(),
                nts,
                self.ctx_ptr,
                offset_of!(JitCtx, ts) as i32,
            );
            self.emit_dyn_tail_chain(next_pc, is_t, r15, nts);

            self.cached_cpsr = saved_cpsr;
            self.cached_cpsr_dirty = saved_cpsr_dirty;
            self.pending_cycles = saved_pending;
            self.fb.switch_to_block(slow_blk);
            self.flush_all_to_mem();
            let helpers = self.load_ctx_ptr_field(offset_of!(JitCtx, helpers));
            let fptr = self.fb.ins().load(
                self.ptr_ty,
                MemFlags::trusted(),
                helpers,
                offset_of!(HelperTable, jump_to) as i32,
            );
            let rc = self.fb.ins().iconst(types::I32, 0);
            self.fb.ins().call_indirect(self.sig_jump, fptr, &[self.ctx_ptr, target_addr, rc]);
            self.fb.ins().return_(&[]);
            self.clear_cache();
            return;
        }

        if !restore_cpsr
            && self.cfg.is_arm9
            && self.cfg.arm9_main_fast_exec
            && self.cfg.arm9_itcm_size <= 0x0200_0000
        {
            // ARM9 fast-path BX / POP {pc} targeting Main RAM (including ITCM -> Main RAM returns).
            let hi = self.fb.ins().band_imm(target_addr, 0xFFC0_0000u32 as i64);
            let is_main = self.fb.ins().icmp_imm(IntCC::Equal, hi, 0x0200_0000);
            let main_blk = self.fb.create_block();
            let slow_blk = self.fb.create_block();
            self.fb.ins().brif(is_main, main_blk, &[], slow_blk, &[]);
            self.fb.seal_block(main_blk);

            let saved_cpsr = self.cached_cpsr;
            let saved_cpsr_dirty = self.cached_cpsr_dirty;
            self.fb.switch_to_block(main_blk);
            if self.cfg.rcc != self.cfg.arm9_main_rcc {
                let rcc_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, rcc_ptr));
                let rcc_v = self.fb.ins().iconst(types::I32, i64::from(self.cfg.arm9_main_rcc));
                self.fb.ins().store(MemFlags::trusted(), rcc_v, rcc_ptr, 0);
            }
            let is_t = self.fb.ins().band_imm(target_addr, 1);
            let t_flag = self.fb.ins().icmp_imm(IntCC::NotEqual, is_t, 0);
            let tb = self.fb.ins().ireduce(types::I8, is_t);
            self.fb.ins().store(
                MemFlags::trusted(),
                tb,
                self.state_ptr,
                offset_of!(ArmState, thumb) as i32,
            );
            let cpsr = self.get_cpsr();
            let cpsr_cl = self.fb.ins().band_imm(cpsr, !0x20i64);
            let t_bit = self.fb.ins().ishl_imm(is_t, 5);
            let next_cpsr = self.fb.ins().bor(cpsr_cl, t_bit);
            self.set_cpsr(next_cpsr);

            let t_addr = self.fb.ins().band_imm(target_addr, !1i64);
            let t_r15 = self.fb.ins().iadd_imm(t_addr, 2);
            let a_addr = self.fb.ins().band_imm(target_addr, !3i64);
            let a_r15 = self.fb.ins().iadd_imm(a_addr, 4);
            let next_pc = self.fb.ins().select(t_flag, t_addr, a_addr);
            let r15 = self.fb.ins().select(t_flag, t_r15, a_r15);

            let rcc = self.cfg.arm9_main_rcc;
            let cyc32 = if rcc == 0xFF {
                let line_hit = self.fb.ins().band_imm(r15, 0x1F);
                let is_line = self.fb.ins().icmp_imm(IntCC::Equal, line_hit, 0);
                let c6 = self.fb.ins().iconst(types::I32, 6);
                let c4 = self.fb.ins().iconst(types::I32, 4);
                let c_two = self.fb.ins().select(is_line, c6, c4);
                let bit1 = self.fb.ins().band_imm(target_addr, 2);
                let is_t_even = {
                    let b1_zero = self.fb.ins().icmp_imm(IntCC::Equal, bit1, 0);
                    self.fb.ins().band(t_flag, b1_zero)
                };
                let c3 = self.fb.ins().iconst(types::I32, 3);
                self.fb.ins().select(is_t_even, c3, c_two)
            } else {
                let bit1 = self.fb.ins().band_imm(target_addr, 2);
                let b1_zero = self.fb.ins().icmp_imm(IntCC::Equal, bit1, 0);
                let is_t_even = self.fb.ins().band(t_flag, b1_zero);
                let c_one = self.fb.ins().iconst(types::I32, i64::from(rcc));
                let c_two = self.fb.ins().iconst(types::I32, i64::from(rcc * 2));
                self.fb.ins().select(is_t_even, c_one, c_two)
            };

            self.emit_dirty_stores_non_destructive();
            let cyc64 = self.fb.ins().uextend(types::I64, cyc32);
            let ts = self.fb.use_var(self.ts_var);
            let ts1 = if self.pending_cycles != 0 {
                self.fb.ins().iadd_imm(ts, i64::from(self.pending_cycles))
            } else {
                ts
            };
            let nts = self.fb.ins().iadd(ts1, cyc64);
            self.fb.ins().store(
                MemFlags::trusted(),
                nts,
                self.ctx_ptr,
                offset_of!(JitCtx, ts) as i32,
            );
            let main_tag_hi = self.cfg.arm9_target_tag_hi(false, self.cfg.arm9_main_rcc);
            self.emit_dyn_tail_chain_with_tag(next_pc, is_t, r15, nts, main_tag_hi);

            self.cached_cpsr = saved_cpsr;
            self.cached_cpsr_dirty = saved_cpsr_dirty;
            self.fb.seal_block(slow_blk);
            self.fb.switch_to_block(slow_blk);
            self.flush_all_to_mem();
            let helpers = self.load_ctx_ptr_field(offset_of!(JitCtx, helpers));
            let fptr = self.fb.ins().load(
                self.ptr_ty,
                MemFlags::trusted(),
                helpers,
                offset_of!(HelperTable, jump_to) as i32,
            );
            let rc = self.fb.ins().iconst(types::I32, 0);
            self.fb.ins().call_indirect(self.sig_jump, fptr, &[self.ctx_ptr, target_addr, rc]);
            self.fb.ins().return_(&[]);
            self.clear_cache();
            return;
        }

        self.flush_all_to_mem();
        let helpers = self.load_ctx_ptr_field(offset_of!(JitCtx, helpers));
        let fptr = self.fb.ins().load(
            self.ptr_ty,
            MemFlags::trusted(),
            helpers,
            offset_of!(HelperTable, jump_to) as i32,
        );
        let rc = self.fb.ins().iconst(types::I32, i64::from(u32::from(restore_cpsr)));
        self.fb.ins().call_indirect(self.sig_jump, fptr, &[self.ctx_ptr, target_addr, rc]);
        self.fb.ins().return_(&[]);
        self.clear_cache();
    }

    /// Evaluates ARM condition code `cond` (`0..=15`) against `CPSR`, returning a nonzero `I8` if true.
    pub(crate) fn emit_cond(&mut self, cond: u32) -> Value {
        let cpsr = self.get_cpsr();
        match cond & 0xF {
            0 => {
                let z = self.fb.ins().band_imm(cpsr, 0x4000_0000);
                self.fb.ins().icmp_imm(IntCC::NotEqual, z, 0)
            }
            1 => {
                let z = self.fb.ins().band_imm(cpsr, 0x4000_0000);
                self.fb.ins().icmp_imm(IntCC::Equal, z, 0)
            }
            2 => {
                let c = self.fb.ins().band_imm(cpsr, 0x2000_0000);
                self.fb.ins().icmp_imm(IntCC::NotEqual, c, 0)
            }
            3 => {
                let c = self.fb.ins().band_imm(cpsr, 0x2000_0000);
                self.fb.ins().icmp_imm(IntCC::Equal, c, 0)
            }
            4 => self.fb.ins().icmp_imm(IntCC::SignedLessThan, cpsr, 0),
            5 => self.fb.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, cpsr, 0),
            6 => {
                let v = self.fb.ins().band_imm(cpsr, 0x1000_0000);
                self.fb.ins().icmp_imm(IntCC::NotEqual, v, 0)
            }
            7 => {
                let v = self.fb.ins().band_imm(cpsr, 0x1000_0000);
                self.fb.ins().icmp_imm(IntCC::Equal, v, 0)
            }
            8 => {
                let cz = self.fb.ins().band_imm(cpsr, 0x6000_0000);
                self.fb.ins().icmp_imm(IntCC::Equal, cz, 0x2000_0000)
            }
            9 => {
                let cz = self.fb.ins().band_imm(cpsr, 0x6000_0000);
                self.fb.ins().icmp_imm(IntCC::NotEqual, cz, 0x2000_0000)
            }
            10 => {
                let v_at_31 = self.fb.ins().ishl_imm(cpsr, 3);
                let x = self.fb.ins().bxor(cpsr, v_at_31);
                self.fb.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, x, 0)
            }
            11 => {
                let v_at_31 = self.fb.ins().ishl_imm(cpsr, 3);
                let x = self.fb.ins().bxor(cpsr, v_at_31);
                self.fb.ins().icmp_imm(IntCC::SignedLessThan, x, 0)
            }
            12 => {
                let z0 = {
                    let z = self.fb.ins().band_imm(cpsr, 0x4000_0000);
                    self.fb.ins().icmp_imm(IntCC::Equal, z, 0)
                };
                let v_at_31 = self.fb.ins().ishl_imm(cpsr, 3);
                let x = self.fb.ins().bxor(cpsr, v_at_31);
                let ge = self.fb.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, x, 0);
                self.fb.ins().band(z0, ge)
            }
            13 => {
                let z1 = {
                    let z = self.fb.ins().band_imm(cpsr, 0x4000_0000);
                    self.fb.ins().icmp_imm(IntCC::NotEqual, z, 0)
                };
                let v_at_31 = self.fb.ins().ishl_imm(cpsr, 3);
                let x = self.fb.ins().bxor(cpsr, v_at_31);
                let lt = self.fb.ins().icmp_imm(IntCC::SignedLessThan, x, 0);
                self.fb.ins().bor(z1, lt)
            }
            14 => self.fb.ins().iconst(types::I8, 1),
            _ => self.fb.ins().iconst(types::I8, 0),
        }
    }

    /// Updates `N` and `Z` bits in `CPSR` from `res`.
    pub(crate) fn set_nz(&mut self, res: Value) {
        let cpsr = self.get_cpsr();
        let cleared = self.fb.ins().band_imm(cpsr, 0x3FFF_FFFF);
        let n_bit = self.fb.ins().band_imm(res, 0x8000_0000u32 as i64);
        let is_z = self.fb.ins().icmp_imm(IntCC::Equal, res, 0);
        let is_z32 = self.fb.ins().uextend(types::I32, is_z);
        let z_bit = self.fb.ins().ishl_imm(is_z32, 30);
        let nz = self.fb.ins().bor(n_bit, z_bit);
        let next = self.fb.ins().bor(cleared, nz);
        self.set_cpsr(next);
    }

    /// Updates `N`, `Z`, and `C` bits in `CPSR` (`carry_bit` is `I32` with value `0` or `1`).
    pub(crate) fn set_nzc(&mut self, res: Value, carry_bit: Value) {
        let cpsr = self.get_cpsr();
        let cleared = self.fb.ins().band_imm(cpsr, 0x1FFF_FFFF);
        let n_bit = self.fb.ins().band_imm(res, 0x8000_0000u32 as i64);
        let is_z = self.fb.ins().icmp_imm(IntCC::Equal, res, 0);
        let is_z32 = self.fb.ins().uextend(types::I32, is_z);
        let z_bit = self.fb.ins().ishl_imm(is_z32, 30);
        let c_bit = self.fb.ins().ishl_imm(carry_bit, 29);
        let nz = self.fb.ins().bor(n_bit, z_bit);
        let nzc = self.fb.ins().bor(nz, c_bit);
        let next = self.fb.ins().bor(cleared, nzc);
        self.set_cpsr(next);
    }

    /// Updates `N`, `Z`, `C`, and `V` bits in `CPSR` (`c_bool`, `v_bool` are `I8` booleans `0`/`1`).
    pub(crate) fn set_nzcv(&mut self, res: Value, c_bool: Value, v_bool: Value) {
        let cpsr = self.get_cpsr();
        let cleared = self.fb.ins().band_imm(cpsr, 0x0FFF_FFFF);
        let n_bit = self.fb.ins().band_imm(res, 0x8000_0000u32 as i64);
        let is_z = self.fb.ins().icmp_imm(IntCC::Equal, res, 0);
        let z32 = self.fb.ins().uextend(types::I32, is_z);
        let z_bit = self.fb.ins().ishl_imm(z32, 30);
        let c32 = self.fb.ins().uextend(types::I32, c_bool);
        let c_bit = self.fb.ins().ishl_imm(c32, 29);
        let v32 = self.fb.ins().uextend(types::I32, v_bool);
        let v_bit = self.fb.ins().ishl_imm(v32, 28);
        let t1 = self.fb.ins().bor(n_bit, z_bit);
        let t2 = self.fb.ins().bor(c_bit, v_bit);
        let flags = self.fb.ins().bor(t1, t2);
        let next = self.fb.ins().bor(cleared, flags);
        self.set_cpsr(next);
    }

    /// Computes `a + b` and sets only the live subset of `N(8)|Z(4)|C(2)|V(1)` flags.
    pub(crate) fn emit_add_live(&mut self, a: Value, b: Value, live_flags: u8) -> Value {
        let res = self.fb.ins().iadd(a, b);
        if (live_flags & 0x03) != 0 {
            let c = self.fb.ins().icmp(IntCC::UnsignedLessThan, res, a);
            let ab = self.fb.ins().bxor(a, b);
            let not_ab = self.fb.ins().bnot(ab);
            let ar = self.fb.ins().bxor(a, res);
            let ov = self.fb.ins().band(not_ab, ar);
            let v = self.fb.ins().icmp_imm(IntCC::SignedLessThan, ov, 0);
            self.set_nzcv(res, c, v);
        } else if (live_flags & 0x0C) != 0 {
            self.set_nz(res);
        }
        res
    }

    /// Computes `a - b` and sets only the live subset of `N(8)|Z(4)|C(2)|V(1)` flags.
    pub(crate) fn emit_sub_live(&mut self, a: Value, b: Value, live_flags: u8) -> Value {
        let res = self.fb.ins().isub(a, b);
        if (live_flags & 0x03) != 0 {
            let c = self.fb.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, a, b);
            let ab = self.fb.ins().bxor(a, b);
            let ar = self.fb.ins().bxor(a, res);
            let ov = self.fb.ins().band(ab, ar);
            let v = self.fb.ins().icmp_imm(IntCC::SignedLessThan, ov, 0);
            self.set_nzcv(res, c, v);
        } else if (live_flags & 0x0C) != 0 {
            self.set_nz(res);
        }
        res
    }

    /// Computes `a + b + C` and sets `N, Z, C, V` if `set_flags`.
    pub(crate) fn emit_adc(&mut self, a: Value, b: Value, set_flags: bool) -> Value {
        let cpsr = self.get_cpsr();
        let carry_u32 = {
            let s = self.fb.ins().ushr_imm(cpsr, 29);
            self.fb.ins().band_imm(s, 1)
        };
        let a64 = self.fb.ins().uextend(types::I64, a);
        let b64 = self.fb.ins().uextend(types::I64, b);
        let c64 = self.fb.ins().uextend(types::I64, carry_u32);
        let sum0 = self.fb.ins().iadd(a64, b64);
        let sum = self.fb.ins().iadd(sum0, c64);
        let res = self.fb.ins().ireduce(types::I32, sum);
        if set_flags {
            let hi = self.fb.ins().ushr_imm(sum, 32);
            let c = self.fb.ins().icmp_imm(IntCC::NotEqual, hi, 0);
            let ab = self.fb.ins().bxor(a, b);
            let not_ab = self.fb.ins().bnot(ab);
            let ar = self.fb.ins().bxor(a, res);
            let ov = self.fb.ins().band(not_ab, ar);
            let v = self.fb.ins().icmp_imm(IntCC::SignedLessThan, ov, 0);
            self.set_nzcv(res, c, v);
        }
        res
    }

    /// Computes `a - b - !C` and sets `N, Z, C, V` if `set_flags`.
    pub(crate) fn emit_sbc(&mut self, a: Value, b: Value, set_flags: bool) -> Value {
        let cpsr = self.get_cpsr();
        let carry_u32 = {
            let s = self.fb.ins().ushr_imm(cpsr, 29);
            self.fb.ins().band_imm(s, 1)
        };
        let borrow_u32 = self.fb.ins().bxor_imm(carry_u32, 1);
        let a64 = self.fb.ins().uextend(types::I64, a);
        let b64 = self.fb.ins().uextend(types::I64, b);
        let br64 = self.fb.ins().uextend(types::I64, borrow_u32);
        let diff0 = self.fb.ins().isub(a64, b64);
        let diff = self.fb.ins().isub(diff0, br64);
        let res = self.fb.ins().ireduce(types::I32, diff);
        if set_flags {
            let c = self.fb.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, diff, 0);
            let ab = self.fb.ins().bxor(a, b);
            let ar = self.fb.ins().bxor(a, res);
            let ov = self.fb.ins().band(ab, ar);
            let v = self.fb.ins().icmp_imm(IntCC::SignedLessThan, ov, 0);
            self.set_nzcv(res, c, v);
        }
        res
    }

    /// Gets or creates the single shared cold SMC exit block `(addr: I32, pf: I32, rgn: I32)`.
    fn get_smc_exit_blk(&mut self) -> Block {
        if let Some(b) = self.smc_exit_blk {
            return b;
        }
        let blk = self.fb.create_block();
        self.fb.append_block_param(blk, types::I32); // addr
        self.fb.append_block_param(blk, types::I32); // pf
        self.fb.append_block_param(blk, types::I32); // rgn (1=main, 4=wram7)
        self.smc_exit_blk = Some(blk);
        blk
    }

    /// Attempts a branchless compile-time constant-folded or direct load for PC-relative literal pools.
    ///
    /// Returns `Some(val)` when `const_addr` is guaranteed to lie in the same SMC-protected 1 KB
    /// code page (folded to a single `iconst` using `same_page_word`) or in a direct RAM region
    /// (Main RAM, ARM7 WRAM, or Shared WRAM) without overlapping DTCM.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_emit_const_addr_load(
        &mut self,
        pc: u32,
        const_addr: u32,
        width: MemWidth,
        rotate_unaligned_u32: bool,
        rd: Option<usize>,
        same_page_word: Option<u32>,
    ) -> Option<Value> {
        // Never constant-fold or bypass DTCM if `const_addr` overlaps ARM9 DTCM.
        if self.cfg.is_arm9 && self.cfg.is_const_dtcm(const_addr) {
            return None;
        }

        let same_1k = (const_addr & !0x3FF) == (self.cfg.start_pc & !0x3FF);

        // Compute exact data cycle cost and verify region safety.
        let (cyc, direct_mem): (i32, Option<(usize, usize)>) = if self.cfg.is_arm9 {
            if const_addr < self.cfg.arm9_itcm_size {
                if same_1k && same_page_word.is_some() {
                    (self.cfg.arm9_mem_cycles(pc, 1), None)
                } else if self.cfg.arm9_itcm_fast_rd {
                    let off = (const_addr & 0x7FFF) as usize;
                    (self.cfg.arm9_mem_cycles(pc, 1), Some((offset_of!(JitCtx, itcm), off)))
                } else {
                    return None;
                }
            } else if (const_addr & 0xFFC0_0000) == 0x0200_0000
                && self.cfg.arm9_main_fast_rw
                && self.cfg.arm9_itcm_size <= 0x0200_0000
            {
                let d = match width {
                    MemWidth::U32 => self.cfg.arm9_main_t32,
                    _ => self.cfg.arm9_main_t16,
                };
                let off = (const_addr & 0x003F_FFFF) as usize;
                (self.cfg.arm9_mem_cycles(pc, d), Some((offset_of!(JitCtx, main_ram), off)))
            } else {
                return None;
            }
        } else if (const_addr & 0xFF00_0000) == 0x0300_0000 {
            let cyc = self.cfg.arm7_mem_cycles(true, 0x03, 1);
            if (const_addr & 0x0080_0000) != 0 || self.cfg.swram7_mask == 0 {
                let off = (const_addr & 0xFFFF) as usize;
                (cyc, Some((offset_of!(JitCtx, arm7_wram), off)))
            } else {
                let off = (self.cfg.swram7_base.wrapping_add(const_addr & self.cfg.swram7_mask)
                    & 0x7FFF) as usize;
                (cyc, Some((offset_of!(JitCtx, shared_wram), off)))
            }
        } else if (const_addr & 0xFFC0_0000) == 0x0200_0000 {
            let d = if width == MemWidth::U32 { 9 } else { 8 };
            let off = (const_addr & 0x003F_FFFF) as usize;
            (self.cfg.arm7_mem_cycles(true, 0x02, d), Some((offset_of!(JitCtx, main_ram), off)))
        } else {
            return None;
        };

        let val = if same_1k && let Some(word) = same_page_word {
            // Same 1 KB code page is SMC-protected: constant-fold the exact value at compile time!
            let shift = (const_addr & 3) * 8;
            let folded: u32 = match width {
                MemWidth::U8 => (word >> shift) & 0xFF,
                MemWidth::S8 => (((word >> shift) as u8) as i8) as i32 as u32,
                MemWidth::U16 => (word >> ((const_addr & 2) * 8)) & 0xFFFF,
                MemWidth::S16 => (((word >> ((const_addr & 2) * 8)) as u16) as i16) as i32 as u32,
                MemWidth::U32 => {
                    if rotate_unaligned_u32 {
                        word.rotate_right(shift)
                    } else {
                        word
                    }
                }
            };
            self.fb.ins().iconst(types::I32, i64::from(folded))
        } else if let Some((ctx_field_off, byte_off)) = direct_mem {
            let base = self.load_ctx_ptr_field(ctx_field_off);
            let align_mask: usize = match width {
                MemWidth::U8 | MemWidth::S8 => !0,
                MemWidth::U16 | MemWidth::S16 => !1,
                MemWidth::U32 => !3,
            };
            let aligned_off = (byte_off & align_mask) as i32;
            let load_ty = match width {
                MemWidth::U8 | MemWidth::S8 => types::I8,
                MemWidth::U16 | MemWidth::S16 => types::I16,
                MemWidth::U32 => types::I32,
            };
            let raw = self.fb.ins().load(load_ty, MemFlags::trusted(), base, aligned_off);
            match width {
                MemWidth::U8 | MemWidth::U16 => self.fb.ins().uextend(types::I32, raw),
                MemWidth::S8 | MemWidth::S16 => self.fb.ins().sextend(types::I32, raw),
                MemWidth::U32 => {
                    let sh = (const_addr & 3) * 8;
                    if rotate_unaligned_u32 && sh != 0 {
                        self.fb.ins().rotr_imm(raw, i64::from(sh))
                    } else {
                        raw
                    }
                }
            }
        } else {
            return None;
        };

        self.add_cycles(cyc);
        if let Some(d) = rd {
            self.set_r(d, val);
        }
        Some(val)
    }

    /// Emits a load (`U8`/`S8`/`U16`/`S16`/`U32`) with inline DTCM / Main RAM / ARM7 WRAM / Shared WRAM fast paths.
    ///
    /// When `sp_hint` is true (SP-relative access), emits only the 1-branch DTCM/WRAM7 fast path
    /// to keep IR compact.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn emit_load_into(
        &mut self,
        pc: u32,
        addr: Value,
        width: MemWidth,
        rotate_unaligned_u32: bool,
        writeback: Option<(usize, Value)>,
        rd: Option<usize>,
        sp_hint: bool,
    ) -> Value {
        self.flush_cycles_to_var();
        let merge = self.fb.create_block();
        self.fb.append_block_param(merge, types::I32);
        let slow_blk = self.fb.create_block();

        let (align_mask, load_ty) = match width {
            MemWidth::U8 | MemWidth::S8 => (0xFFFF_FFFFu32, types::I8),
            MemWidth::U16 | MemWidth::S16 => (0xFFFF_FFFEu32, types::I16),
            MemWidth::U32 => (0xFFFF_FFFCu32, types::I32),
        };

        let emit_raw_load = |fb: &mut FunctionBuilder<'_>,
                             ptr_ty: types::Type,
                             base: Value,
                             off_val: Value|
         -> Value {
            let off =
                if ptr_ty == types::I64 { fb.ins().uextend(types::I64, off_val) } else { off_val };
            let ptr = fb.ins().iadd(base, off);
            let raw = fb.ins().load(load_ty, MemFlags::trusted(), ptr, 0);
            match width {
                MemWidth::U8 | MemWidth::U16 => fb.ins().uextend(types::I32, raw),
                MemWidth::S8 | MemWidth::S16 => fb.ins().sextend(types::I32, raw),
                MemWidth::U32 => {
                    if rotate_unaligned_u32 {
                        let lo = fb.ins().band_imm(addr, 3);
                        let sh = fb.ins().ishl_imm(lo, 3);
                        fb.ins().rotr(raw, sh)
                    } else {
                        raw
                    }
                }
            }
        };

        if self.cfg.is_arm9 {
            let has_dtcm = self.cfg.dtcm_mask != 0;
            if sp_hint && has_dtcm {
                let masked = self.fb.ins().band_imm(addr, i64::from(self.cfg.dtcm_mask));
                let is_dtcm =
                    self.fb.ins().icmp_imm(IntCC::Equal, masked, i64::from(self.cfg.dtcm_base));
                let dtcm_blk = self.fb.create_block();
                self.fb.ins().brif(is_dtcm, dtcm_blk, &[], slow_blk, &[]);
                self.fb.seal_block(dtcm_blk);

                self.fb.switch_to_block(dtcm_blk);
                let dtcm_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, dtcm));
                let off32 = self.fb.ins().band_imm(addr, i64::from(0x3FFF & align_mask));
                let val_dtcm = emit_raw_load(&mut self.fb, self.ptr_ty, dtcm_ptr, off32);
                let ts = self.fb.use_var(self.ts_var);
                let nts = self.fb.ins().iadd_imm(ts, i64::from(self.cfg.arm9_mem_cycles(pc, 1)));
                self.fb.def_var(self.ts_var, nts);
                self.fb.ins().jump(merge, &[val_dtcm.into()]);
            } else {
                // Single-lookup 16 KB FastMem read LUT covering Main RAM, DTCM, ITCM, and Shared WRAM.
                let lut_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, rd_lut));
                let raw_page = self.fb.ins().ushr_imm(addr, 14);
                let sentinel = self.fb.ins().iconst(types::I32, FASTMEM_PAGES as i64);
                let page_idx = self.fb.ins().umin(raw_page, sentinel);
                let idx_p = if self.ptr_ty == types::I64 {
                    self.fb.ins().uextend(types::I64, page_idx)
                } else {
                    page_idx
                };
                let entry_off = self.fb.ins().ishl_imm(idx_p, 4);
                let entry_ptr = self.fb.ins().iadd(lut_ptr, entry_off);
                let base = self.fb.ins().load(self.ptr_ty, MemFlags::trusted(), entry_ptr, 0);
                let is_fast = self.fb.ins().icmp_imm(IntCC::NotEqual, base, 0);
                let fast_blk = self.fb.create_block();
                self.fb.ins().brif(is_fast, fast_blk, &[], slow_blk, &[]);
                self.fb.seal_block(fast_blk);

                self.fb.switch_to_block(fast_blk);
                let off32 = self.fb.ins().band_imm(addr, i64::from(0x3FFF & align_mask));
                let val_fast = emit_raw_load(&mut self.fb, self.ptr_ty, base, off32);
                let cyc_off = match width {
                    MemWidth::U32 => offset_of!(FastMemPage, cyc32) as i32,
                    _ => offset_of!(FastMemPage, cyc16) as i32,
                };
                let d16 = self.fb.ins().load(types::I16, MemFlags::trusted(), entry_ptr, cyc_off);
                let d_i32 = self.fb.ins().uextend(types::I32, d16);
                let num_c = self.cfg.arm9_code_cycles(pc);
                let cyc_i32 = if num_c <= 1 {
                    d_i32
                } else if num_c <= 6 {
                    let nc = self.fb.ins().iconst(types::I32, i64::from(num_c));
                    self.fb.ins().umax(d_i32, nc)
                } else {
                    let nc = self.fb.ins().iconst(types::I32, i64::from(num_c));
                    let m1 = self.fb.ins().umax(d_i32, nc);
                    let a = self.fb.ins().iadd_imm(d_i32, i64::from(num_c - 6));
                    self.fb.ins().umax(m1, a)
                };
                let cyc64 = self.fb.ins().uextend(types::I64, cyc_i32);
                let ts = self.fb.use_var(self.ts_var);
                let nts = self.fb.ins().iadd(ts, cyc64);
                self.fb.def_var(self.ts_var, nts);
                self.fb.ins().jump(merge, &[val_fast.into()]);
            }
        } else {
            // ARM7: check 0x03xx_xxxx (WRAM7 + Shared WRAM), then Main RAM (unless `sp_hint`).
            let hi3 = self.fb.ins().band_imm(addr, 0xFF00_0000u32 as i64);
            let is_03 = self.fb.ins().icmp_imm(IntCC::Equal, hi3, 0x0300_0000);
            let rgn03_blk = self.fb.create_block();
            let after_03 = if sp_hint { slow_blk } else { self.fb.create_block() };
            self.fb.ins().brif(is_03, rgn03_blk, &[], after_03, &[]);
            self.fb.seal_block(rgn03_blk);

            self.fb.switch_to_block(rgn03_blk);
            let cyc03 = self.cfg.arm7_mem_cycles(true, 0x03, 1);
            if self.cfg.swram7_mask == 0 {
                let wram_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, arm7_wram));
                let off32 = self.fb.ins().band_imm(addr, i64::from(0xFFFF & align_mask));
                let val_wram = emit_raw_load(&mut self.fb, self.ptr_ty, wram_ptr, off32);
                let ts = self.fb.use_var(self.ts_var);
                let nts = self.fb.ins().iadd_imm(ts, i64::from(cyc03));
                self.fb.def_var(self.ts_var, nts);
                self.fb.ins().jump(merge, &[val_wram.into()]);
            } else {
                let bit23 = self.fb.ins().band_imm(addr, 0x0080_0000);
                let is_priv = self.fb.ins().icmp_imm(IntCC::NotEqual, bit23, 0);
                let priv_blk = self.fb.create_block();
                let swram_blk = self.fb.create_block();
                self.fb.ins().brif(is_priv, priv_blk, &[], swram_blk, &[]);
                self.fb.seal_block(priv_blk);
                self.fb.seal_block(swram_blk);

                self.fb.switch_to_block(priv_blk);
                let wram_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, arm7_wram));
                let off32 = self.fb.ins().band_imm(addr, i64::from(0xFFFF & align_mask));
                let val_wram = emit_raw_load(&mut self.fb, self.ptr_ty, wram_ptr, off32);
                let ts = self.fb.use_var(self.ts_var);
                let nts = self.fb.ins().iadd_imm(ts, i64::from(cyc03));
                self.fb.def_var(self.ts_var, nts);
                self.fb.ins().jump(merge, &[val_wram.into()]);

                self.fb.switch_to_block(swram_blk);
                let swram_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, shared_wram));
                let masked = self.fb.ins().band_imm(addr, i64::from(self.cfg.swram7_mask));
                let added = if self.cfg.swram7_base != 0 {
                    self.fb.ins().iadd_imm(masked, i64::from(self.cfg.swram7_base))
                } else {
                    masked
                };
                let off32 = self.fb.ins().band_imm(added, i64::from(0x7FFF & align_mask));
                let val_sw = emit_raw_load(&mut self.fb, self.ptr_ty, swram_ptr, off32);
                let ts = self.fb.use_var(self.ts_var);
                let nts = self.fb.ins().iadd_imm(ts, i64::from(cyc03));
                self.fb.def_var(self.ts_var, nts);
                self.fb.ins().jump(merge, &[val_sw.into()]);
            }

            if !sp_hint {
                self.fb.seal_block(after_03);
                self.fb.switch_to_block(after_03);
                let is_main = self.fb.ins().icmp_imm(IntCC::Equal, hi3, 0x0200_0000);
                let main_blk = self.fb.create_block();
                self.fb.ins().brif(is_main, main_blk, &[], slow_blk, &[]);
                self.fb.seal_block(main_blk);

                self.fb.switch_to_block(main_blk);
                let main_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, main_ram));
                let off32 = self.fb.ins().band_imm(addr, i64::from(0x003F_FFFF & align_mask));
                let val_main = emit_raw_load(&mut self.fb, self.ptr_ty, main_ptr, off32);
                let d_cyc = if width == MemWidth::U32 { 9 } else { 8 };
                let ts = self.fb.use_var(self.ts_var);
                let nts = self
                    .fb
                    .ins()
                    .iadd_imm(ts, i64::from(self.cfg.arm7_mem_cycles(true, 0x02, d_cyc)));
                self.fb.def_var(self.ts_var, nts);
                self.fb.ins().jump(merge, &[val_main.into()]);
            }
        }

        // Compact slow path: flush only dirty regs in current mini-run + ts, call helper.
        self.fb.seal_block(slow_blk);
        self.fb.switch_to_block(slow_blk);
        self.touched_io = true;
        if let Some(sio) = self.slow_io_var {
            let one = self.fb.ins().iconst(types::I8, 1);
            self.fb.def_var(sio, one);
        }
        self.emit_dirty_stores_non_destructive();
        let ts_in = self.fb.use_var(self.ts_var);
        self.fb.ins().store(
            MemFlags::trusted(),
            ts_in,
            self.ctx_ptr,
            offset_of!(JitCtx, ts) as i32,
        );
        self.store_r15_const(self.cfg.pf(pc));
        let h_off = match width {
            MemWidth::U8 | MemWidth::S8 => offset_of!(HelperTable, read8),
            MemWidth::U16 | MemWidth::S16 => offset_of!(HelperTable, read16),
            MemWidth::U32 => offset_of!(HelperTable, read32),
        };
        let helpers = self.load_ctx_ptr_field(offset_of!(JitCtx, helpers));
        let fptr = self.fb.ins().load(self.ptr_ty, MemFlags::trusted(), helpers, h_off as i32);
        let cc = self.fb.ins().iconst(types::I32, i64::from(self.cfg.arm9_code_cycles(pc)));
        let call = self.fb.ins().call_indirect(self.sig_read, fptr, &[self.ctx_ptr, addr, cc]);
        let raw_slow = self.fb.inst_results(call)[0];
        let new_ts = self.fb.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, ts) as i32,
        );
        self.fb.def_var(self.ts_var, new_ts);

        let val_slow = match width {
            MemWidth::U8 => raw_slow,
            MemWidth::S8 => {
                let b = self.fb.ins().ireduce(types::I8, raw_slow);
                self.fb.ins().sextend(types::I32, b)
            }
            MemWidth::U16 => raw_slow,
            MemWidth::S16 => {
                let h = self.fb.ins().ireduce(types::I16, raw_slow);
                self.fb.ins().sextend(types::I32, h)
            }
            MemWidth::U32 => {
                if rotate_unaligned_u32 {
                    let lo = self.fb.ins().band_imm(addr, 3);
                    let sh = self.fb.ins().ishl_imm(lo, 3);
                    self.fb.ins().rotr(raw_slow, sh)
                } else {
                    raw_slow
                }
            }
        };

        let fexit = self.fb.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, force_exit) as i32,
        );
        let need_exit = self.fb.ins().icmp_imm(IntCC::NotEqual, fexit, 0);
        let exit_blk = self.fb.create_block();
        self.fb.ins().brif(need_exit, exit_blk, &[], merge, &[val_slow.into()]);
        self.fb.seal_block(exit_blk);

        self.fb.switch_to_block(exit_blk);
        // If `force_exit == 1` (event/halt, not data_abort=2), store writeback and `rd` before exiting.
        let is_ev = self.fb.ins().icmp_imm(IntCC::Equal, fexit, 1);
        let store_ev_blk = self.fb.create_block();
        let ret_blk = self.fb.create_block();
        self.fb.ins().brif(is_ev, store_ev_blk, &[], ret_blk, &[]);
        self.fb.seal_block(store_ev_blk);
        self.fb.seal_block(ret_blk);

        self.fb.switch_to_block(store_ev_blk);
        if let Some((rn, wb_val)) = writeback {
            let off = offset_of!(ArmState, r) as i32 + (rn as i32) * 4;
            self.fb.ins().store(MemFlags::trusted(), wb_val, self.state_ptr, off);
        }
        if let Some(d) = rd {
            let off = offset_of!(ArmState, r) as i32 + (d as i32) * 4;
            self.fb.ins().store(MemFlags::trusted(), val_slow, self.state_ptr, off);
            self.store_r15_const(self.cfg.pf(pc));
            self.fb.ins().jump(ret_blk, &[]);
        } else {
            self.fb.ins().jump(merge, &[val_slow.into()]);
        }

        self.fb.switch_to_block(ret_blk);
        self.fb.ins().return_(&[]);

        self.fb.seal_block(merge);
        self.fb.switch_to_block(merge);
        let loaded = self.fb.block_params(merge)[0];
        if let Some((rn, wb_val)) = writeback {
            self.set_r(rn, wb_val);
        }
        if let Some(d) = rd {
            self.set_r(d, loaded);
        }
        loaded
    }

    /// Emits a store (`U8`/`U16`/`U32`) with inline DTCM / Main RAM / ARM7 WRAM fast paths
    /// and a shared cold SMC exit block.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn emit_store(
        &mut self,
        pc: u32,
        addr: Value,
        val: Value,
        width: MemWidth,
        post_writeback: Option<(usize, Value)>,
        sp_hint: bool,
    ) {
        self.flush_cycles_to_var();
        let merge = self.fb.create_block();
        let slow_blk = self.fb.create_block();

        let (align_mask, store_val) = match width {
            MemWidth::U8 | MemWidth::S8 => (0xFFFF_FFFFu32, self.fb.ins().ireduce(types::I8, val)),
            MemWidth::U16 | MemWidth::S16 => {
                (0xFFFF_FFFEu32, self.fb.ins().ireduce(types::I16, val))
            }
            MemWidth::U32 => (0xFFFF_FFFCu32, val),
        };

        let emit_raw_store = |fb: &mut FunctionBuilder<'_>,
                              ptr_ty: types::Type,
                              base: Value,
                              off_val: Value| {
            let off =
                if ptr_ty == types::I64 { fb.ins().uextend(types::I64, off_val) } else { off_val };
            let ptr = fb.ins().iadd(base, off);
            fb.ins().store(MemFlags::trusted(), store_val, ptr, 0);
        };

        if self.cfg.is_arm9 {
            let has_dtcm = self.cfg.dtcm_mask != 0;
            if sp_hint && has_dtcm {
                let masked = self.fb.ins().band_imm(addr, i64::from(self.cfg.dtcm_mask));
                let is_dtcm =
                    self.fb.ins().icmp_imm(IntCC::Equal, masked, i64::from(self.cfg.dtcm_base));
                let dtcm_blk = self.fb.create_block();
                self.fb.ins().brif(is_dtcm, dtcm_blk, &[], slow_blk, &[]);
                self.fb.seal_block(dtcm_blk);

                self.fb.switch_to_block(dtcm_blk);
                let dtcm_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, dtcm));
                let off32 = self.fb.ins().band_imm(addr, i64::from(0x3FFF & align_mask));
                emit_raw_store(&mut self.fb, self.ptr_ty, dtcm_ptr, off32);
                let ts = self.fb.use_var(self.ts_var);
                let nts = self.fb.ins().iadd_imm(ts, i64::from(self.cfg.arm9_mem_cycles(pc, 1)));
                self.fb.def_var(self.ts_var, nts);
                self.fb.ins().jump(merge, &[]);
            } else {
                // Single-lookup 16 KB FastMem write LUT (non-code Main RAM, DTCM, non-code Shared WRAM).
                // Code-bearing 16 KB pages have null pointers so SMC writes go straight to `slow_blk`.
                let lut_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, wr_lut));
                let raw_page = self.fb.ins().ushr_imm(addr, 14);
                let sentinel = self.fb.ins().iconst(types::I32, FASTMEM_PAGES as i64);
                let page_idx = self.fb.ins().umin(raw_page, sentinel);
                let idx_p = if self.ptr_ty == types::I64 {
                    self.fb.ins().uextend(types::I64, page_idx)
                } else {
                    page_idx
                };
                let entry_off = self.fb.ins().ishl_imm(idx_p, 4);
                let entry_ptr = self.fb.ins().iadd(lut_ptr, entry_off);
                let base = self.fb.ins().load(self.ptr_ty, MemFlags::trusted(), entry_ptr, 0);
                let is_fast = self.fb.ins().icmp_imm(IntCC::NotEqual, base, 0);
                let fast_blk = self.fb.create_block();
                self.fb.ins().brif(is_fast, fast_blk, &[], slow_blk, &[]);
                self.fb.seal_block(fast_blk);

                self.fb.switch_to_block(fast_blk);
                let off32 = self.fb.ins().band_imm(addr, i64::from(0x3FFF & align_mask));
                emit_raw_store(&mut self.fb, self.ptr_ty, base, off32);
                let cyc_off = match width {
                    MemWidth::U32 => offset_of!(FastMemPage, cyc32) as i32,
                    _ => offset_of!(FastMemPage, cyc16) as i32,
                };
                let d16 = self.fb.ins().load(types::I16, MemFlags::trusted(), entry_ptr, cyc_off);
                let d_i32 = self.fb.ins().uextend(types::I32, d16);
                let num_c = self.cfg.arm9_code_cycles(pc);
                let cyc_i32 = if num_c <= 1 {
                    d_i32
                } else if num_c <= 6 {
                    let nc = self.fb.ins().iconst(types::I32, i64::from(num_c));
                    self.fb.ins().umax(d_i32, nc)
                } else {
                    let nc = self.fb.ins().iconst(types::I32, i64::from(num_c));
                    let m1 = self.fb.ins().umax(d_i32, nc);
                    let a = self.fb.ins().iadd_imm(d_i32, i64::from(num_c - 6));
                    self.fb.ins().umax(m1, a)
                };
                let cyc64 = self.fb.ins().uextend(types::I64, cyc_i32);
                let ts = self.fb.use_var(self.ts_var);
                let nts = self.fb.ins().iadd(ts, cyc64);
                self.fb.def_var(self.ts_var, nts);
                self.fb.ins().jump(merge, &[]);
            }
        } else {
            let hi3 = self.fb.ins().band_imm(addr, 0xFF00_0000u32 as i64);
            let is_03 = self.fb.ins().icmp_imm(IntCC::Equal, hi3, 0x0300_0000);
            let rgn03_blk = self.fb.create_block();
            let after_03 = if sp_hint { slow_blk } else { self.fb.create_block() };
            self.fb.ins().brif(is_03, rgn03_blk, &[], after_03, &[]);
            self.fb.seal_block(rgn03_blk);

            self.fb.switch_to_block(rgn03_blk);
            let cyc03 = self.cfg.arm7_mem_cycles(false, 0x03, 1);
            if self.cfg.swram7_mask == 0 {
                let wram_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, arm7_wram));
                let off32 = self.fb.ins().band_imm(addr, i64::from(0xFFFF & align_mask));
                emit_raw_store(&mut self.fb, self.ptr_ty, wram_ptr, off32);
                let ts = self.fb.use_var(self.ts_var);
                let nts = self.fb.ins().iadd_imm(ts, i64::from(cyc03));
                self.fb.def_var(self.ts_var, nts);
                self.emit_wram7_smc_branch(pc, addr, post_writeback, merge);
            } else {
                let bit23 = self.fb.ins().band_imm(addr, 0x0080_0000);
                let is_priv = self.fb.ins().icmp_imm(IntCC::NotEqual, bit23, 0);
                let priv_blk = self.fb.create_block();
                let swram_blk = self.fb.create_block();
                self.fb.ins().brif(is_priv, priv_blk, &[], swram_blk, &[]);
                self.fb.seal_block(priv_blk);
                self.fb.seal_block(swram_blk);

                self.fb.switch_to_block(priv_blk);
                let wram_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, arm7_wram));
                let off32 = self.fb.ins().band_imm(addr, i64::from(0xFFFF & align_mask));
                emit_raw_store(&mut self.fb, self.ptr_ty, wram_ptr, off32);
                let ts = self.fb.use_var(self.ts_var);
                let nts = self.fb.ins().iadd_imm(ts, i64::from(cyc03));
                self.fb.def_var(self.ts_var, nts);
                self.emit_wram7_smc_branch(pc, addr, post_writeback, merge);

                self.fb.switch_to_block(swram_blk);
                let swram_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, shared_wram));
                let masked = self.fb.ins().band_imm(addr, i64::from(self.cfg.swram7_mask));
                let added = if self.cfg.swram7_base != 0 {
                    self.fb.ins().iadd_imm(masked, i64::from(self.cfg.swram7_base))
                } else {
                    masked
                };
                let off32 = self.fb.ins().band_imm(added, i64::from(0x7FFF & align_mask));
                emit_raw_store(&mut self.fb, self.ptr_ty, swram_ptr, off32);
                let ts = self.fb.use_var(self.ts_var);
                let nts = self.fb.ins().iadd_imm(ts, i64::from(cyc03));
                self.fb.def_var(self.ts_var, nts);
                self.emit_swram_smc_branch(pc, off32, post_writeback, merge);
            }

            if !sp_hint {
                self.fb.seal_block(after_03);
                self.fb.switch_to_block(after_03);
                let is_main = self.fb.ins().icmp_imm(IntCC::Equal, hi3, 0x0200_0000);
                let main_blk = self.fb.create_block();
                self.fb.ins().brif(is_main, main_blk, &[], slow_blk, &[]);
                self.fb.seal_block(main_blk);

                self.fb.switch_to_block(main_blk);
                let main_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, main_ram));
                let off32 = self.fb.ins().band_imm(addr, i64::from(0x003F_FFFF & align_mask));
                emit_raw_store(&mut self.fb, self.ptr_ty, main_ptr, off32);
                let d_cyc = if width == MemWidth::U32 { 9 } else { 8 };
                let ts = self.fb.use_var(self.ts_var);
                let nts = self
                    .fb
                    .ins()
                    .iadd_imm(ts, i64::from(self.cfg.arm7_mem_cycles(false, 0x02, d_cyc)));
                self.fb.def_var(self.ts_var, nts);
                self.emit_main_ram_smc_branch(pc, addr, post_writeback, merge);
            }
        }

        // Slow path: call Rust helper.
        self.fb.seal_block(slow_blk);
        self.fb.switch_to_block(slow_blk);
        self.touched_io = true;
        self.emit_dirty_stores_non_destructive();
        let ts_in = self.fb.use_var(self.ts_var);
        self.fb.ins().store(
            MemFlags::trusted(),
            ts_in,
            self.ctx_ptr,
            offset_of!(JitCtx, ts) as i32,
        );
        self.store_r15_const(self.cfg.pf(pc));
        let h_off = match width {
            MemWidth::U8 | MemWidth::S8 => offset_of!(HelperTable, write8),
            MemWidth::U16 | MemWidth::S16 => offset_of!(HelperTable, write16),
            MemWidth::U32 => offset_of!(HelperTable, write32),
        };
        let helpers = self.load_ctx_ptr_field(offset_of!(JitCtx, helpers));
        let fptr = self.fb.ins().load(self.ptr_ty, MemFlags::trusted(), helpers, h_off as i32);
        let cc = self.fb.ins().iconst(types::I32, i64::from(self.cfg.arm9_code_cycles(pc)));
        self.fb.ins().call_indirect(self.sig_write, fptr, &[self.ctx_ptr, addr, val, cc]);
        let new_ts = self.fb.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, ts) as i32,
        );
        self.fb.def_var(self.ts_var, new_ts);

        let fexit = self.fb.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, force_exit) as i32,
        );
        let need_exit = self.fb.ins().icmp_imm(IntCC::NotEqual, fexit, 0);
        let ret_blk = self.fb.create_block();
        self.fb.ins().brif(need_exit, ret_blk, &[], merge, &[]);
        self.fb.seal_block(ret_blk);

        self.fb.switch_to_block(ret_blk);
        if let Some((rn, wb_val)) = post_writeback {
            let not_abort = self.fb.ins().icmp_imm(IntCC::Equal, fexit, 1);
            let wb_blk = self.fb.create_block();
            let done_ret = self.fb.create_block();
            self.fb.ins().brif(not_abort, wb_blk, &[], done_ret, &[]);
            self.fb.seal_block(wb_blk);
            self.fb.seal_block(done_ret);
            self.fb.switch_to_block(wb_blk);
            let off = offset_of!(ArmState, r) as i32 + (rn as i32) * 4;
            self.fb.ins().store(MemFlags::trusted(), wb_val, self.state_ptr, off);
            self.fb.ins().jump(done_ret, &[]);
            self.fb.switch_to_block(done_ret);
        }
        self.fb.ins().return_(&[]);

        self.fb.seal_block(merge);
        self.fb.switch_to_block(merge);
        if let Some((rn, wb_val)) = post_writeback {
            self.set_r(rn, wb_val);
        }
    }

    /// Emits an inline unrolled fast-path `LDM`/`STM`/`PUSH`/`POP` burst on DTCM, Main RAM, or ARM7 WRAM.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn emit_ldm_stm_fast(
        &mut self,
        pc: u32,
        instr: u32,
        rn: usize,
        mask: u32,
        is_load: bool,
        is_pre: bool,
        is_up: bool,
        is_wb: bool,
    ) -> bool {
        self.flush_dirty_regs();
        self.flush_cycles_to_var();
        let count = mask.count_ones() as i32;
        let has_pc = is_load && (mask & (1 << 15)) != 0;
        let low_mask = mask & 0x7FFF;
        let bytes = i64::from(count) * 4;
        let sp_only = rn == 13;

        let base = self.get_r(rn, pc);
        let (start_addr, wb_addr) = match (is_up, is_pre) {
            (true, false) => (base, self.fb.ins().iadd_imm(base, bytes)),
            (true, true) => (self.fb.ins().iadd_imm(base, 4), self.fb.ins().iadd_imm(base, bytes)),
            (false, true) => {
                let lo = self.fb.ins().iadd_imm(base, -bytes);
                (lo, lo)
            }
            (false, false) => {
                let lo = self.fb.ins().iadd_imm(base, -bytes);
                (self.fb.ins().iadd_imm(lo, 4), lo)
            }
        };
        let start_aligned = self.fb.ins().band_imm(start_addr, !3i64);
        let end_aligned = self.fb.ins().iadd_imm(start_aligned, i64::from(count - 1) * 4);

        let xor_page = self.fb.ins().bxor(start_aligned, end_aligned);
        let same_4k = self.fb.ins().icmp_imm(IntCC::UnsignedLessThan, xor_page, 0x1000);

        let slow_blk = self.fb.create_block();
        let fast_check = self.fb.create_block();
        let merge = self.fb.create_block();
        if has_pc {
            self.fb.append_block_param(merge, types::I32);
        }

        self.fb.ins().brif(same_4k, fast_check, &[], slow_blk, &[]);
        self.fb.seal_block(fast_check);
        self.fb.switch_to_block(fast_check);

        // Emit burst directly against `ArmState` so we keep IR super compact (no cross-block phis!).
        let emit_burst =
            |em: &mut Self, mem_base: Value, off_mask: u32, cyc: i32| -> Option<Value> {
                let off32 = em.fb.ins().band_imm(start_aligned, i64::from(off_mask & !3u32));
                let off = if em.ptr_ty == types::I64 {
                    em.fb.ins().uextend(types::I64, off32)
                } else {
                    off32
                };
                let ptr = em.fb.ins().iadd(mem_base, off);
                let mut m = low_mask;
                let mut idx = 0i32;
                while m != 0 {
                    let r = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let r_off = offset_of!(ArmState, r) as i32 + (r as i32) * 4;
                    if is_load {
                        let v = em.fb.ins().load(types::I32, MemFlags::trusted(), ptr, idx * 4);
                        em.fb.ins().store(MemFlags::trusted(), v, em.state_ptr, r_off);
                    } else {
                        let v =
                            em.fb.ins().load(types::I32, MemFlags::trusted(), em.state_ptr, r_off);
                        em.fb.ins().store(MemFlags::trusted(), v, ptr, idx * 4);
                    }
                    idx += 1;
                }
                let pc_val = if has_pc {
                    let raw = em.fb.ins().load(types::I32, MemFlags::trusted(), ptr, idx * 4);
                    Some(if em.cfg.is_arm9 {
                        raw
                    } else if em.cfg.thumb {
                        em.fb.ins().bor_imm(raw, 1)
                    } else {
                        em.fb.ins().band_imm(raw, !1i64)
                    })
                } else {
                    None
                };
                if is_wb {
                    let rn_off = offset_of!(ArmState, r) as i32 + (rn as i32) * 4;
                    em.fb.ins().store(MemFlags::trusted(), wb_addr, em.state_ptr, rn_off);
                }
                let ts = em.fb.use_var(em.ts_var);
                let nts = em.fb.ins().iadd_imm(ts, i64::from(cyc));
                em.fb.def_var(em.ts_var, nts);
                pc_val
            };

        if self.cfg.is_arm9 {
            let has_dtcm = self.cfg.dtcm_mask != 0;
            if sp_only || !self.cfg.arm9_main_fast_rw {
                if has_dtcm {
                    let masked =
                        self.fb.ins().band_imm(start_aligned, i64::from(self.cfg.dtcm_mask));
                    let is_dtcm =
                        self.fb.ins().icmp_imm(IntCC::Equal, masked, i64::from(self.cfg.dtcm_base));
                    let dtcm_blk = self.fb.create_block();
                    self.fb.ins().brif(is_dtcm, dtcm_blk, &[], slow_blk, &[]);
                    self.fb.seal_block(dtcm_blk);
                    self.fb.switch_to_block(dtcm_blk);
                    let dtcm_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, dtcm));
                    let cyc = self.cfg.arm9_mem_cycles(pc, count);
                    let pc_v = emit_burst(self, dtcm_ptr, 0x3FFF, cyc);
                    if let Some(pv) = pc_v {
                        self.fb.ins().jump(merge, &[pv.into()]);
                    } else {
                        self.fb.ins().jump(merge, &[]);
                    }
                } else {
                    self.fb.ins().jump(slow_blk, &[]);
                }
            } else {
                let check_main = if has_dtcm {
                    let masked =
                        self.fb.ins().band_imm(start_aligned, i64::from(self.cfg.dtcm_mask));
                    let is_dtcm =
                        self.fb.ins().icmp_imm(IntCC::Equal, masked, i64::from(self.cfg.dtcm_base));
                    let dtcm_blk = self.fb.create_block();
                    let next = self.fb.create_block();
                    self.fb.ins().brif(is_dtcm, dtcm_blk, &[], next, &[]);
                    self.fb.seal_block(dtcm_blk);
                    self.fb.seal_block(next);

                    self.fb.switch_to_block(dtcm_blk);
                    let dtcm_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, dtcm));
                    let cyc = self.cfg.arm9_mem_cycles(pc, count);
                    let pc_v = emit_burst(self, dtcm_ptr, 0x3FFF, cyc);
                    if let Some(pv) = pc_v {
                        self.fb.ins().jump(merge, &[pv.into()]);
                    } else {
                        self.fb.ins().jump(merge, &[]);
                    }
                    Some(next)
                } else {
                    None
                };

                if let Some(cm) = check_main {
                    self.fb.switch_to_block(cm);
                }
                let hi = self.fb.ins().band_imm(start_aligned, 0xFFC0_0000u32 as i64);
                let is_main = self.fb.ins().icmp_imm(IntCC::Equal, hi, 0x0200_0000);
                let main_blk = self.fb.create_block();
                self.fb.ins().brif(is_main, main_blk, &[], slow_blk, &[]);
                self.fb.seal_block(main_blk);

                self.fb.switch_to_block(main_blk);
                let main_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, main_ram));
                let d_cyc = self.cfg.arm9_main_t32 + (count - 1) * self.cfg.arm9_main_t32s;
                let cyc = self.cfg.arm9_mem_cycles(pc, d_cyc);
                let pc_v = emit_burst(self, main_ptr, 0x003F_FFFF, cyc);
                if is_load {
                    if let Some(pv) = pc_v {
                        self.fb.ins().jump(merge, &[pv.into()]);
                    } else {
                        self.fb.ins().jump(merge, &[]);
                    }
                } else {
                    let mid = self.fb.create_block();
                    self.emit_main_ram_smc_branch(pc, start_aligned, None, mid);
                    self.fb.seal_block(mid);
                    self.fb.switch_to_block(mid);
                    self.emit_main_ram_smc_branch(pc, end_aligned, None, merge);
                }
            }
        } else {
            let hi7 = self.fb.ins().band_imm(start_aligned, 0xFF80_0000u32 as i64);
            let is_wram = self.fb.ins().icmp_imm(IntCC::Equal, hi7, 0x0380_0000);
            let wram_blk = self.fb.create_block();
            if sp_only {
                self.fb.ins().brif(is_wram, wram_blk, &[], slow_blk, &[]);
                self.fb.seal_block(wram_blk);
                self.fb.switch_to_block(wram_blk);
                let wram_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, arm7_wram));
                let cyc = self.cfg.arm7_mem_cycles(is_load, 0x03, count);
                let pc_v = emit_burst(self, wram_ptr, 0xFFFF, cyc);
                if is_load {
                    if let Some(pv) = pc_v {
                        self.fb.ins().jump(merge, &[pv.into()]);
                    } else {
                        self.fb.ins().jump(merge, &[]);
                    }
                } else {
                    let mid = self.fb.create_block();
                    self.emit_wram7_smc_branch(pc, start_aligned, None, mid);
                    self.fb.seal_block(mid);
                    self.fb.switch_to_block(mid);
                    self.emit_wram7_smc_branch(pc, end_aligned, None, merge);
                }
            } else {
                let check_main = self.fb.create_block();
                self.fb.ins().brif(is_wram, wram_blk, &[], check_main, &[]);
                self.fb.seal_block(wram_blk);
                self.fb.seal_block(check_main);

                self.fb.switch_to_block(wram_blk);
                let wram_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, arm7_wram));
                let cyc = self.cfg.arm7_mem_cycles(is_load, 0x03, count);
                let pc_v = emit_burst(self, wram_ptr, 0xFFFF, cyc);
                if is_load {
                    if let Some(pv) = pc_v {
                        self.fb.ins().jump(merge, &[pv.into()]);
                    } else {
                        self.fb.ins().jump(merge, &[]);
                    }
                } else {
                    let mid = self.fb.create_block();
                    self.emit_wram7_smc_branch(pc, start_aligned, None, mid);
                    self.fb.seal_block(mid);
                    self.fb.switch_to_block(mid);
                    self.emit_wram7_smc_branch(pc, end_aligned, None, merge);
                }

                self.fb.switch_to_block(check_main);
                let hi_m = self.fb.ins().band_imm(start_aligned, 0xFF00_0000u32 as i64);
                let is_main = self.fb.ins().icmp_imm(IntCC::Equal, hi_m, 0x0200_0000);
                let main_blk = self.fb.create_block();
                self.fb.ins().brif(is_main, main_blk, &[], slow_blk, &[]);
                self.fb.seal_block(main_blk);

                self.fb.switch_to_block(main_blk);
                let main_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, main_ram));
                let d_cyc = 9 + (count - 1) * 2;
                let cyc = self.cfg.arm7_mem_cycles(is_load, 0x02, d_cyc);
                let pc_v = emit_burst(self, main_ptr, 0x003F_FFFF, cyc);
                if is_load {
                    if let Some(pv) = pc_v {
                        self.fb.ins().jump(merge, &[pv.into()]);
                    } else {
                        self.fb.ins().jump(merge, &[]);
                    }
                } else {
                    let mid = self.fb.create_block();
                    self.emit_main_ram_smc_branch(pc, start_aligned, None, mid);
                    self.fb.seal_block(mid);
                    self.fb.switch_to_block(mid);
                    self.emit_main_ram_smc_branch(pc, end_aligned, None, merge);
                }
            }
        }

        self.fb.seal_block(slow_blk);
        self.fb.switch_to_block(slow_blk);
        self.emit_interp_fallback(pc, instr, has_pc);
        if !has_pc {
            self.fb.ins().jump(merge, &[]);
        }

        self.fb.seal_block(merge);
        self.fb.switch_to_block(merge);
        self.clear_cache();
        if has_pc {
            let target_pc = self.fb.block_params(merge)[0];
            self.emit_jump_to_helper(target_pc, false);
            true
        } else {
            false
        }
    }

    /// Tiny inline SMC check for Main RAM stores, branching to the single shared cold `smc_exit_blk`.
    fn emit_main_ram_smc_branch(
        &mut self,
        pc: u32,
        addr: Value,
        post_writeback: Option<(usize, Value)>,
        cont_blk: Block,
    ) {
        let masked = self.fb.ins().band_imm(addr, 0x003F_FFFF);
        let page = self.fb.ins().ushr_imm(masked, 10);
        let word_idx = self.fb.ins().ushr_imm(page, 6);
        let byte_off32 = self.fb.ins().ishl_imm(word_idx, 3);
        let byte_off = if self.ptr_ty == types::I64 {
            self.fb.ins().uextend(types::I64, byte_off32)
        } else {
            byte_off32
        };
        let has_code_main_ptr = self.load_ctx_ptr_field(offset_of!(JitCtx, has_code_main));
        let has_ptr = self.fb.ins().iadd(has_code_main_ptr, byte_off);
        let has_word = self.fb.ins().load(types::I64, MemFlags::trusted(), has_ptr, 0);
        let bit_idx = self.fb.ins().band_imm(page, 63);
        let one = self.fb.ins().iconst(types::I64, 1);
        let bit_mask = self.fb.ins().ishl(one, bit_idx);
        let hit = self.fb.ins().band(has_word, bit_mask);
        let is_smc = self.fb.ins().icmp_imm(IntCC::NotEqual, hit, 0);

        let smc_exit = self.get_smc_exit_blk();
        if self.cached_dirty == 0 && !self.cached_cpsr_dirty && post_writeback.is_none() {
            let pf = self.fb.ins().iconst(types::I32, i64::from(self.cfg.pf(pc)));
            let rgn = self.fb.ins().iconst(types::I32, 1);
            self.fb.ins().brif(
                is_smc,
                smc_exit,
                &[addr.into(), pf.into(), rgn.into()],
                cont_blk,
                &[],
            );
        } else {
            let flush_blk = self.fb.create_block();
            self.fb.ins().brif(is_smc, flush_blk, &[], cont_blk, &[]);
            self.fb.seal_block(flush_blk);
            self.fb.switch_to_block(flush_blk);
            self.emit_dirty_stores_non_destructive();
            if let Some((rn, wb_val)) = post_writeback {
                let off = offset_of!(ArmState, r) as i32 + (rn as i32) * 4;
                self.fb.ins().store(MemFlags::trusted(), wb_val, self.state_ptr, off);
            }
            let pf = self.fb.ins().iconst(types::I32, i64::from(self.cfg.pf(pc)));
            let rgn = self.fb.ins().iconst(types::I32, 1);
            self.fb.ins().jump(smc_exit, &[addr.into(), pf.into(), rgn.into()]);
        }
    }

    /// Tiny inline SMC check for ARM7 WRAM stores, branching to the single shared cold `smc_exit_blk`.
    fn emit_wram7_smc_branch(
        &mut self,
        pc: u32,
        addr: Value,
        post_writeback: Option<(usize, Value)>,
        cont_blk: Block,
    ) {
        let masked = self.fb.ins().band_imm(addr, 0xFFFF);
        let page = self.fb.ins().ushr_imm(masked, 10);
        let has_word = self.fb.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, has_code_wram7) as i32,
        );
        let one = self.fb.ins().iconst(types::I64, 1);
        let bit_mask = self.fb.ins().ishl(one, page);
        let hit = self.fb.ins().band(has_word, bit_mask);
        let is_smc = self.fb.ins().icmp_imm(IntCC::NotEqual, hit, 0);

        let smc_exit = self.get_smc_exit_blk();
        if self.cached_dirty == 0 && !self.cached_cpsr_dirty && post_writeback.is_none() {
            let pf = self.fb.ins().iconst(types::I32, i64::from(self.cfg.pf(pc)));
            let rgn = self.fb.ins().iconst(types::I32, 4);
            self.fb.ins().brif(
                is_smc,
                smc_exit,
                &[addr.into(), pf.into(), rgn.into()],
                cont_blk,
                &[],
            );
        } else {
            let flush_blk = self.fb.create_block();
            self.fb.ins().brif(is_smc, flush_blk, &[], cont_blk, &[]);
            self.fb.seal_block(flush_blk);
            self.fb.switch_to_block(flush_blk);
            self.emit_dirty_stores_non_destructive();
            if let Some((rn, wb_val)) = post_writeback {
                let off = offset_of!(ArmState, r) as i32 + (rn as i32) * 4;
                self.fb.ins().store(MemFlags::trusted(), wb_val, self.state_ptr, off);
            }
            let pf = self.fb.ins().iconst(types::I32, i64::from(self.cfg.pf(pc)));
            let rgn = self.fb.ins().iconst(types::I32, 4);
            self.fb.ins().jump(smc_exit, &[addr.into(), pf.into(), rgn.into()]);
        }
    }

    /// Tiny inline SMC check for Shared WRAM stores (`phys_off` in `0..32768`), branching to `smc_exit_blk`.
    fn emit_swram_smc_branch(
        &mut self,
        pc: u32,
        phys_off: Value,
        post_writeback: Option<(usize, Value)>,
        cont_blk: Block,
    ) {
        let page = self.fb.ins().ushr_imm(phys_off, 10);
        let has_word = self.fb.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, has_code_swram) as i32,
        );
        let one = self.fb.ins().iconst(types::I32, 1);
        let bit_mask = self.fb.ins().ishl(one, page);
        let hit = self.fb.ins().band(has_word, bit_mask);
        let is_smc = self.fb.ins().icmp_imm(IntCC::NotEqual, hit, 0);

        let smc_exit = self.get_smc_exit_blk();
        if self.cached_dirty == 0 && !self.cached_cpsr_dirty && post_writeback.is_none() {
            let pf = self.fb.ins().iconst(types::I32, i64::from(self.cfg.pf(pc)));
            let rgn = self.fb.ins().iconst(types::I32, 2);
            self.fb.ins().brif(
                is_smc,
                smc_exit,
                &[phys_off.into(), pf.into(), rgn.into()],
                cont_blk,
                &[],
            );
        } else {
            let flush_blk = self.fb.create_block();
            self.fb.ins().brif(is_smc, flush_blk, &[], cont_blk, &[]);
            self.fb.seal_block(flush_blk);
            self.fb.switch_to_block(flush_blk);
            self.emit_dirty_stores_non_destructive();
            if let Some((rn, wb_val)) = post_writeback {
                let off = offset_of!(ArmState, r) as i32 + (rn as i32) * 4;
                self.fb.ins().store(MemFlags::trusted(), wb_val, self.state_ptr, off);
            }
            let pf = self.fb.ins().iconst(types::I32, i64::from(self.cfg.pf(pc)));
            let rgn = self.fb.ins().iconst(types::I32, 2);
            self.fb.ins().jump(smc_exit, &[phys_off.into(), pf.into(), rgn.into()]);
        }
    }

    /// Calls `helpers.interp_arm` or `helpers.interp_thumb` for a rare/complex instruction.
    pub(crate) fn emit_interp_fallback(&mut self, pc: u32, instr: u32, terminate: bool) {
        self.touched_io = true;
        self.flush_all_to_mem();
        let h_off = if self.cfg.thumb {
            offset_of!(HelperTable, interp_thumb)
        } else {
            offset_of!(HelperTable, interp_arm)
        };
        let helpers = self.load_ctx_ptr_field(offset_of!(JitCtx, helpers));
        let fptr = self.fb.ins().load(self.ptr_ty, MemFlags::trusted(), helpers, h_off as i32);
        let iv = self.fb.ins().iconst(types::I32, i64::from(instr));
        let pf = self.fb.ins().iconst(types::I32, i64::from(self.cfg.pf(pc)));
        let cc = self.fb.ins().iconst(types::I32, i64::from(self.cfg.arm9_code_cycles(pc)));
        self.fb.ins().call_indirect(self.sig_interp, fptr, &[self.ctx_ptr, iv, pf, cc]);
        self.clear_cache();

        if terminate {
            self.fb.ins().return_(&[]);
        } else {
            let new_ts = self.fb.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.ctx_ptr,
                offset_of!(JitCtx, ts) as i32,
            );
            self.fb.def_var(self.ts_var, new_ts);
            let fexit = self.fb.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.ctx_ptr,
                offset_of!(JitCtx, force_exit) as i32,
            );
            let need_exit = self.fb.ins().icmp_imm(IntCC::NotEqual, fexit, 0);
            let ret_blk = self.fb.create_block();
            let cont_blk = self.fb.create_block();
            self.fb.ins().brif(need_exit, ret_blk, &[], cont_blk, &[]);
            self.fb.seal_block(ret_blk);
            self.fb.seal_block(cont_blk);

            self.fb.switch_to_block(ret_blk);
            self.fb.ins().return_(&[]);

            self.fb.switch_to_block(cont_blk);
        }
    }

    /// Emits the shared cold SMC exit block (if used), seals all leader blocks, and finalizes IR.
    pub(crate) fn finish(mut self) {
        if let Some(smc_blk) = self.smc_exit_blk {
            self.fb.seal_block(smc_blk);
            self.fb.switch_to_block(smc_blk);
            let params = self.fb.block_params(smc_blk);
            let addr = params[0];
            let pf = params[1];
            let rgn = params[2];
            let ts = self.fb.use_var(self.ts_var);
            self.fb.ins().store(
                MemFlags::trusted(),
                ts,
                self.ctx_ptr,
                offset_of!(JitCtx, ts) as i32,
            );
            let r15_off = offset_of!(ArmState, r) as i32 + 15 * 4;
            self.fb.ins().store(MemFlags::trusted(), pf, self.state_ptr, r15_off);
            let helpers = self.load_ctx_ptr_field(offset_of!(JitCtx, helpers));
            let fptr = self.fb.ins().load(
                self.ptr_ty,
                MemFlags::trusted(),
                helpers,
                offset_of!(HelperTable, smc_mark) as i32,
            );
            self.fb.ins().call_indirect(self.sig_jump, fptr, &[self.ctx_ptr, addr, rgn]);
            self.fb.ins().return_(&[]);
        }
        for &blk in self.leaders.values() {
            self.fb.seal_block(blk);
        }
        self.fb.finalize();
    }
}
