//! Cranelift IR emission helpers shared by the ARM and Thumb translators.

use std::mem::offset_of;

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    AbiParam, Block, InstBuilder, MemFlags, SigRef, Signature, Value, types,
};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, Variable};
use dsemu_core::arm::ArmState;

use crate::runtime::{HelperTable, JitCtx};

/// Static properties of the basic block being compiled.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BlockConfig {
    pub is_arm9: bool,
    pub thumb: bool,
    pub start_pc: u32,
    pub is_itcm: bool,
    pub rcc: i32,
    pub arm9_main_fast_rw: bool,
    pub arm9_main_t16: i32,
    pub arm9_main_t32: i32,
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

/// Cranelift IR emitter for one basic block (with optional self-loop header).
pub(crate) struct BlockEmitter<'a, 'b> {
    pub cfg: BlockConfig,
    pub fb: FunctionBuilder<'a>,
    pub ptr_ty: types::Type,
    pub ctx_ptr: Value,
    pub state_ptr: Value,
    pub loop_header: Option<Block>,
    /// Bitmask of `R0..R14` pre-loaded into SSA variables at entry.
    pub used_r: u16,
    /// Bitmask of `R0..R14` written anywhere so far (flushed on exit / helper call).
    pub dirty_r: u16,
    /// Whether `CPSR` is pre-loaded into `cpsr_var`.
    pub used_cpsr: bool,
    /// Whether `CPSR` has been modified.
    pub dirty_cpsr: bool,
    /// Whether any instruction in the block executed a slow-path / I/O call (requires checking `event_mask` on self-loop).
    pub touched_io: bool,
    pub r_vars: [Variable; 15],
    pub cpsr_var: Variable,
    pub ts_var: Variable,

    // Cached Cranelift helper signatures.
    sig_read: SigRef,
    sig_write: SigRef,
    sig_jump: SigRef,
    sig_interp: SigRef,
    _phantom: std::marker::PhantomData<&'b ()>,
}

impl<'a, 'b> BlockEmitter<'a, 'b> {
    /// Initializes the entry block, loads `state_ptr`, `ts_var`, and all pre-scanned registers.
    pub(crate) fn new(
        mut fb: FunctionBuilder<'a>,
        ptr_ty: types::Type,
        call_conv: CallConv,
        cfg: BlockConfig,
        used_r: u16,
        used_cpsr: bool,
        has_self_loop: bool,
    ) -> Self {
        let entry = fb.create_block();
        fb.append_block_params_for_function_params(entry);
        fb.switch_to_block(entry);
        fb.seal_block(entry);

        let ctx_ptr = fb.block_params(entry)[0];
        let state_ptr =
            fb.ins().load(ptr_ty, MemFlags::trusted(), ctx_ptr, offset_of!(JitCtx, state) as i32);

        let r_vars = std::array::from_fn(|_| fb.declare_var(types::I32));
        let cpsr_var = fb.declare_var(types::I32);
        let ts_var = fb.declare_var(types::I64);

        let init_ts =
            fb.ins().load(types::I64, MemFlags::trusted(), ctx_ptr, offset_of!(JitCtx, ts) as i32);
        fb.def_var(ts_var, init_ts);

        for (reg, &var) in r_vars.iter().enumerate() {
            if (used_r & (1 << reg)) != 0 {
                let off = offset_of!(ArmState, r) as i32 + (reg as i32) * 4;
                let v = fb.ins().load(types::I32, MemFlags::trusted(), state_ptr, off);
                fb.def_var(var, v);
            }
        }
        if used_cpsr {
            let v = fb.ins().load(
                types::I32,
                MemFlags::trusted(),
                state_ptr,
                offset_of!(ArmState, cpsr) as i32,
            );
            fb.def_var(cpsr_var, v);
        }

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

        let loop_header = if has_self_loop {
            let lh = fb.create_block();
            fb.ins().jump(lh, &[]);
            fb.switch_to_block(lh);
            // Sealed at the end of block emission once all back-edges are emitted.
            Some(lh)
        } else {
            None
        };

        Self {
            cfg,
            fb,
            ptr_ty,
            ctx_ptr,
            state_ptr,
            loop_header,
            used_r,
            // In a self-loop, any register written later in the body is live across back-edges
            // into earlier flush points, so mark all pre-loaded registers/CPSR dirty from entry.
            dirty_r: if has_self_loop { used_r } else { 0 },
            used_cpsr,
            dirty_cpsr: has_self_loop && used_cpsr,
            touched_io: false,
            r_vars,
            cpsr_var,
            ts_var,
            sig_read,
            sig_write,
            sig_jump,
            sig_interp,
            _phantom: std::marker::PhantomData,
        }
    }

    /// Reads register `reg` (`0..=15`) while executing at `pc`.
    #[inline]
    pub(crate) fn get_r(&mut self, reg: usize, pc: u32) -> Value {
        if reg == 15 {
            self.fb.ins().iconst(types::I32, i64::from(self.cfg.pf(pc)))
        } else {
            self.fb.use_var(self.r_vars[reg])
        }
    }

    /// Writes register `reg` (`0..15`).
    #[inline]
    pub(crate) fn set_r(&mut self, reg: usize, val: Value) {
        debug_assert!(reg < 15);
        self.fb.def_var(self.r_vars[reg], val);
        self.dirty_r |= 1 << reg;
    }

    /// Reads `CPSR`.
    #[inline]
    pub(crate) fn get_cpsr(&mut self) -> Value {
        self.fb.use_var(self.cpsr_var)
    }

    /// Writes `CPSR`.
    #[inline]
    pub(crate) fn set_cpsr(&mut self, val: Value) {
        self.fb.def_var(self.cpsr_var, val);
        self.dirty_cpsr = true;
    }

    /// Adds a constant number of cycles to `ts_var`.
    #[inline]
    pub(crate) fn add_cycles(&mut self, cycles: i32) {
        if cycles != 0 {
            let ts = self.fb.use_var(self.ts_var);
            let next = self.fb.ins().iadd_imm(ts, i64::from(cycles));
            self.fb.def_var(self.ts_var, next);
        }
    }

    /// Flushes all modified registers and `ts_var` to `ArmState` / `JitCtx`.
    pub(crate) fn flush_state(&mut self) {
        let ts = self.fb.use_var(self.ts_var);
        self.fb.ins().store(MemFlags::trusted(), ts, self.ctx_ptr, offset_of!(JitCtx, ts) as i32);
        let mut mask = self.dirty_r;
        while mask != 0 {
            let reg = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let v = self.fb.use_var(self.r_vars[reg]);
            let off = offset_of!(ArmState, r) as i32 + (reg as i32) * 4;
            self.fb.ins().store(MemFlags::trusted(), v, self.state_ptr, off);
        }
        if self.dirty_cpsr {
            let cpsr = self.fb.use_var(self.cpsr_var);
            self.fb.ins().store(
                MemFlags::trusted(),
                cpsr,
                self.state_ptr,
                offset_of!(ArmState, cpsr) as i32,
            );
        }
    }

    /// Reloads all `used_r`, `cpsr`, and `ts` from `ArmState` / `JitCtx` (after an interpreter fallback).
    pub(crate) fn reload_all(&mut self) {
        let ts = self.fb.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, ts) as i32,
        );
        self.fb.def_var(self.ts_var, ts);
        let mut mask = self.used_r;
        while mask != 0 {
            let reg = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let off = offset_of!(ArmState, r) as i32 + (reg as i32) * 4;
            let v = self.fb.ins().load(types::I32, MemFlags::trusted(), self.state_ptr, off);
            self.fb.def_var(self.r_vars[reg], v);
        }
        if self.used_cpsr {
            let v = self.fb.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.state_ptr,
                offset_of!(ArmState, cpsr) as i32,
            );
            self.fb.def_var(self.cpsr_var, v);
        }
    }

    /// Stores `r[15] = val` directly to `ArmState`.
    #[inline]
    pub(crate) fn store_r15_const(&mut self, val: u32) {
        let v = self.fb.ins().iconst(types::I32, i64::from(val));
        let off = offset_of!(ArmState, r) as i32 + 15 * 4;
        self.fb.ins().store(MemFlags::trusted(), v, self.state_ptr, off);
    }

    /// Flushes state, stores `r[15] = next_r15`, and returns from the block.
    pub(crate) fn exit_with_r15(&mut self, next_r15: u32) {
        self.flush_state();
        self.store_r15_const(next_r15);
        self.fb.ins().return_(&[]);
    }

    /// Emits a direct branch to `target_pc` (with `target_thumb`), optimizing self-loops and same-page jumps.
    pub(crate) fn emit_direct_branch(&mut self, target_pc: u32, target_thumb: bool) {
        if target_pc == self.cfg.start_pc
            && target_thumb == self.cfg.thumb
            && let Some(lh) = self.loop_header
        {
            let cyc = self.cfg.same_page_branch_cycles(target_pc, target_thumb);
            self.add_cycles(cyc);
            let ts = self.fb.use_var(self.ts_var);
            let target = self.fb.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.ctx_ptr,
                offset_of!(JitCtx, target) as i32,
            );
            let cont = self.fb.ins().icmp(IntCC::UnsignedLessThan, ts, target);
            let exit_blk = self.fb.create_block();
            if self.touched_io {
                let check_ev = self.fb.create_block();
                self.fb.ins().brif(cont, check_ev, &[], exit_blk, &[]);
                self.fb.seal_block(check_ev);
                self.fb.switch_to_block(check_ev);
                let ev_ptr = self.fb.ins().load(
                    self.ptr_ty,
                    MemFlags::trusted(),
                    self.ctx_ptr,
                    offset_of!(JitCtx, event_mask) as i32,
                );
                let ev = self.fb.ins().load(types::I8, MemFlags::trusted(), ev_ptr, 0);
                let no_ev = self.fb.ins().icmp_imm(IntCC::Equal, ev, 0);
                self.fb.ins().brif(no_ev, lh, &[], exit_blk, &[]);
            } else {
                self.fb.ins().brif(cont, lh, &[], exit_blk, &[]);
            }
            self.fb.seal_block(exit_blk);
            self.fb.switch_to_block(exit_blk);
            let r15 = target_pc.wrapping_add(if target_thumb { 2 } else { 4 });
            self.exit_with_r15(r15);
            return;
        }

        if self.cfg.is_same_page(target_pc) && target_thumb == self.cfg.thumb {
            let cyc = self.cfg.same_page_branch_cycles(target_pc, target_thumb);
            self.add_cycles(cyc);
            let r15 = target_pc.wrapping_add(if target_thumb { 2 } else { 4 });
            self.exit_with_r15(r15);
        } else {
            let addr = if target_thumb { (target_pc & !1) | 1 } else { target_pc & !3 };
            let target_val = self.fb.ins().iconst(types::I32, i64::from(addr));
            self.emit_jump_to_helper(target_val, false);
        }
    }

    /// Calls `helpers.jump_to(ctx, target_addr, restore_cpsr)` and returns from the block.
    pub(crate) fn emit_jump_to_helper(&mut self, target_addr: Value, restore_cpsr: bool) {
        self.flush_state();
        let helpers = self.fb.ins().load(
            self.ptr_ty,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, helpers) as i32,
        );
        let fptr = self.fb.ins().load(
            self.ptr_ty,
            MemFlags::trusted(),
            helpers,
            offset_of!(HelperTable, jump_to) as i32,
        );
        let rc = self.fb.ins().iconst(types::I32, i64::from(u32::from(restore_cpsr)));
        self.fb.ins().call_indirect(self.sig_jump, fptr, &[self.ctx_ptr, target_addr, rc]);
        self.fb.ins().return_(&[]);
    }

    /// Evaluates ARM condition code `cond` (`0..=15`) against `CPSR`, returning a nonzero `I8` if true.
    pub(crate) fn emit_cond(&mut self, cond: u32) -> Value {
        let cpsr = self.get_cpsr();
        match cond & 0xF {
            0 => {
                // EQ: Z == 1
                let z = self.fb.ins().band_imm(cpsr, 0x4000_0000);
                self.fb.ins().icmp_imm(IntCC::NotEqual, z, 0)
            }
            1 => {
                // NE: Z == 0
                let z = self.fb.ins().band_imm(cpsr, 0x4000_0000);
                self.fb.ins().icmp_imm(IntCC::Equal, z, 0)
            }
            2 => {
                // CS/HS: C == 1
                let c = self.fb.ins().band_imm(cpsr, 0x2000_0000);
                self.fb.ins().icmp_imm(IntCC::NotEqual, c, 0)
            }
            3 => {
                // CC/LO: C == 0
                let c = self.fb.ins().band_imm(cpsr, 0x2000_0000);
                self.fb.ins().icmp_imm(IntCC::Equal, c, 0)
            }
            4 => {
                // MI: N == 1
                self.fb.ins().icmp_imm(IntCC::SignedLessThan, cpsr, 0)
            }
            5 => {
                // PL: N == 0
                self.fb.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, cpsr, 0)
            }
            6 => {
                // VS: V == 1
                let v = self.fb.ins().band_imm(cpsr, 0x1000_0000);
                self.fb.ins().icmp_imm(IntCC::NotEqual, v, 0)
            }
            7 => {
                // VC: V == 0
                let v = self.fb.ins().band_imm(cpsr, 0x1000_0000);
                self.fb.ins().icmp_imm(IntCC::Equal, v, 0)
            }
            8 => {
                // HI: C == 1 && Z == 0
                let cz = self.fb.ins().band_imm(cpsr, 0x6000_0000);
                self.fb.ins().icmp_imm(IntCC::Equal, cz, 0x2000_0000)
            }
            9 => {
                // LS: C == 0 || Z == 1
                let cz = self.fb.ins().band_imm(cpsr, 0x6000_0000);
                self.fb.ins().icmp_imm(IntCC::NotEqual, cz, 0x2000_0000)
            }
            10 => {
                // GE: N == V
                let v_at_31 = self.fb.ins().ishl_imm(cpsr, 3);
                let x = self.fb.ins().bxor(cpsr, v_at_31);
                self.fb.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, x, 0)
            }
            11 => {
                // LT: N != V
                let v_at_31 = self.fb.ins().ishl_imm(cpsr, 3);
                let x = self.fb.ins().bxor(cpsr, v_at_31);
                self.fb.ins().icmp_imm(IntCC::SignedLessThan, x, 0)
            }
            12 => {
                // GT: Z == 0 && N == V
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
                // LE: Z == 1 || N != V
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

    /// Updates `N`, `Z`, `C`, and `V` bits in `CPSR` (`c_bit`, `v_bit` are `I8` booleans `0`/`1`).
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

    /// Computes `a + b` and sets `N, Z, C, V` if `set_flags`.
    pub(crate) fn emit_add(&mut self, a: Value, b: Value, set_flags: bool) -> Value {
        let res = self.fb.ins().iadd(a, b);
        if set_flags {
            let c = self.fb.ins().icmp(IntCC::UnsignedLessThan, res, a);
            // V = (~(a ^ b) & (a ^ res)) < 0
            let ab = self.fb.ins().bxor(a, b);
            let not_ab = self.fb.ins().bnot(ab);
            let ar = self.fb.ins().bxor(a, res);
            let ov = self.fb.ins().band(not_ab, ar);
            let v = self.fb.ins().icmp_imm(IntCC::SignedLessThan, ov, 0);
            self.set_nzcv(res, c, v);
        }
        res
    }

    /// Computes `a - b` and sets `N, Z, C, V` if `set_flags`.
    pub(crate) fn emit_sub(&mut self, a: Value, b: Value, set_flags: bool) -> Value {
        let res = self.fb.ins().isub(a, b);
        if set_flags {
            let c = self.fb.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, a, b);
            // V = ((a ^ b) & (a ^ res)) < 0
            let ab = self.fb.ins().bxor(a, b);
            let ar = self.fb.ins().bxor(a, res);
            let ov = self.fb.ins().band(ab, ar);
            let v = self.fb.ins().icmp_imm(IntCC::SignedLessThan, ov, 0);
            self.set_nzcv(res, c, v);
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
            // C = 1 iff no borrow, i.e. diff >= 0 (signed 64-bit).
            let c = self.fb.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, diff, 0);
            let ab = self.fb.ins().bxor(a, b);
            let ar = self.fb.ins().bxor(a, res);
            let ov = self.fb.ins().band(ab, ar);
            let v = self.fb.ins().icmp_imm(IntCC::SignedLessThan, ov, 0);
            self.set_nzcv(res, c, v);
        }
        res
    }

    /// Emits a load (`U8`/`S8`/`U16`/`S16`/`U32`) with inline DTCM / Main RAM / ARM7 WRAM fast paths.
    ///
    /// Writes `writeback` (if any) and `rd` (when `rd < 15`) on non-abort paths, and exits cleanly
    /// if a slow-path event or data abort occurred. Returns the loaded `Value` (used when `rd == 15`).
    pub(crate) fn emit_load_into(
        &mut self,
        pc: u32,
        addr: Value,
        width: MemWidth,
        rotate_unaligned_u32: bool,
        writeback: Option<(usize, Value)>,
        rd: Option<usize>,
    ) -> Value {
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
                             off_mask: u32|
         -> Value {
            let off32 = fb.ins().band_imm(addr, i64::from(off_mask & align_mask));
            let off =
                if ptr_ty == types::I64 { fb.ins().uextend(types::I64, off32) } else { off32 };
            let ptr = fb.ins().iadd(base, off);
            let raw = fb.ins().load(load_ty, MemFlags::trusted(), ptr, 0);
            match width {
                MemWidth::U8 => fb.ins().uextend(types::I32, raw),
                MemWidth::S8 => fb.ins().sextend(types::I32, raw),
                MemWidth::U16 => fb.ins().uextend(types::I32, raw),
                MemWidth::S16 => fb.ins().sextend(types::I32, raw),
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
            // Fast path 1: ARM9 DTCM ((addr & dtcm_mask) == dtcm_base)
            let dtcm_mask = self.fb.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.ctx_ptr,
                offset_of!(JitCtx, dtcm_mask) as i32,
            );
            let dtcm_base = self.fb.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.ctx_ptr,
                offset_of!(JitCtx, dtcm_base) as i32,
            );
            let masked = self.fb.ins().band(addr, dtcm_mask);
            let is_dtcm = self.fb.ins().icmp(IntCC::Equal, masked, dtcm_base);
            let dtcm_blk = self.fb.create_block();
            let check_main = self.fb.create_block();
            self.fb.ins().brif(is_dtcm, dtcm_blk, &[], check_main, &[]);
            self.fb.seal_block(dtcm_blk);
            self.fb.seal_block(check_main);

            self.fb.switch_to_block(dtcm_blk);
            let dtcm_ptr = self.fb.ins().load(
                self.ptr_ty,
                MemFlags::trusted(),
                self.ctx_ptr,
                offset_of!(JitCtx, dtcm) as i32,
            );
            let val_dtcm = emit_raw_load(&mut self.fb, self.ptr_ty, dtcm_ptr, 0x3FFF);
            self.add_cycles(self.cfg.arm9_mem_cycles(pc, 1));
            self.fb.ins().jump(merge, &[val_dtcm.into()]);

            self.fb.switch_to_block(check_main);
            if self.cfg.arm9_main_fast_rw {
                // Fast path 2: Primary Main RAM (0x0200_0000..0x0240_0000)
                let hi = self.fb.ins().band_imm(addr, 0xFFC0_0000u32 as i64);
                let is_main = self.fb.ins().icmp_imm(IntCC::Equal, hi, 0x0200_0000);
                let main_blk = self.fb.create_block();
                self.fb.ins().brif(is_main, main_blk, &[], slow_blk, &[]);
                self.fb.seal_block(main_blk);

                self.fb.switch_to_block(main_blk);
                let main_ptr = self.fb.ins().load(
                    self.ptr_ty,
                    MemFlags::trusted(),
                    self.ctx_ptr,
                    offset_of!(JitCtx, main_ram) as i32,
                );
                let val_main = emit_raw_load(&mut self.fb, self.ptr_ty, main_ptr, 0x003F_FFFF);
                let d_cyc = match width {
                    MemWidth::U32 => self.cfg.arm9_main_t32,
                    _ => self.cfg.arm9_main_t16,
                };
                self.add_cycles(self.cfg.arm9_mem_cycles(pc, d_cyc));
                self.fb.ins().jump(merge, &[val_main.into()]);
            } else {
                self.fb.ins().jump(slow_blk, &[]);
            }
        } else {
            // ARM7 Fast path 1: ARM7 WRAM (0x0380_0000..0x03FF_FFFF)
            let hi7 = self.fb.ins().band_imm(addr, 0xFF80_0000u32 as i64);
            let is_wram = self.fb.ins().icmp_imm(IntCC::Equal, hi7, 0x0380_0000);
            let wram_blk = self.fb.create_block();
            let check_main = self.fb.create_block();
            self.fb.ins().brif(is_wram, wram_blk, &[], check_main, &[]);
            self.fb.seal_block(wram_blk);
            self.fb.seal_block(check_main);

            self.fb.switch_to_block(wram_blk);
            let wram_ptr = self.fb.ins().load(
                self.ptr_ty,
                MemFlags::trusted(),
                self.ctx_ptr,
                offset_of!(JitCtx, arm7_wram) as i32,
            );
            let val_wram = emit_raw_load(&mut self.fb, self.ptr_ty, wram_ptr, 0xFFFF);
            self.add_cycles(self.cfg.arm7_mem_cycles(true, 0x03, 1));
            self.fb.ins().jump(merge, &[val_wram.into()]);

            self.fb.switch_to_block(check_main);
            // ARM7 Fast path 2: Main RAM (0x0200_0000..0x02FF_FFFF)
            let hi_m = self.fb.ins().band_imm(addr, 0xFF00_0000u32 as i64);
            let is_main = self.fb.ins().icmp_imm(IntCC::Equal, hi_m, 0x0200_0000);
            let main_blk = self.fb.create_block();
            self.fb.ins().brif(is_main, main_blk, &[], slow_blk, &[]);
            self.fb.seal_block(main_blk);

            self.fb.switch_to_block(main_blk);
            let main_ptr = self.fb.ins().load(
                self.ptr_ty,
                MemFlags::trusted(),
                self.ctx_ptr,
                offset_of!(JitCtx, main_ram) as i32,
            );
            let val_main = emit_raw_load(&mut self.fb, self.ptr_ty, main_ptr, 0x003F_FFFF);
            let d_cyc = if width == MemWidth::U32 { 9 } else { 8 };
            self.add_cycles(self.cfg.arm7_mem_cycles(true, 0x02, d_cyc));
            self.fb.ins().jump(merge, &[val_main.into()]);
        }

        // Slow path: call Rust helper (handles I/O, VRAM, BIOS, Shared WRAM, ITCM, PU aborts).
        self.fb.seal_block(slow_blk);
        self.fb.switch_to_block(slow_blk);
        self.touched_io = true;
        self.flush_state();
        self.store_r15_const(self.cfg.pf(pc));
        let helpers = self.fb.ins().load(
            self.ptr_ty,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, helpers) as i32,
        );
        let h_off = match width {
            MemWidth::U8 | MemWidth::S8 => offset_of!(HelperTable, read8),
            MemWidth::U16 | MemWidth::S16 => offset_of!(HelperTable, read16),
            MemWidth::U32 => offset_of!(HelperTable, read32),
        };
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

        // Check `force_exit`: 2 = data_abort (exit immediately without writing rd/wb/r15),
        // 1 = event/halt (store rd + wb + r15, then exit), 0 = continue block.
        let fexit = self.fb.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, force_exit) as i32,
        );
        let is_abort = self.fb.ins().icmp_imm(IntCC::Equal, fexit, 2);
        let abort_blk = self.fb.create_block();
        let non_abort_blk = self.fb.create_block();
        self.fb.ins().brif(is_abort, abort_blk, &[], non_abort_blk, &[]);
        self.fb.seal_block(abort_blk);
        self.fb.seal_block(non_abort_blk);

        self.fb.switch_to_block(abort_blk);
        self.fb.ins().return_(&[]);

        self.fb.switch_to_block(non_abort_blk);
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

        let is_ev_exit = self.fb.ins().icmp_imm(IntCC::NotEqual, fexit, 0);
        let ev_blk = self.fb.create_block();
        self.fb.ins().brif(is_ev_exit, ev_blk, &[], merge, &[val_slow.into()]);
        self.fb.seal_block(ev_blk);

        self.fb.switch_to_block(ev_blk);
        if let Some((rn, wb_val)) = writeback {
            let off = offset_of!(ArmState, r) as i32 + (rn as i32) * 4;
            self.fb.ins().store(MemFlags::trusted(), wb_val, self.state_ptr, off);
        }
        if let Some(d) = rd {
            let off = offset_of!(ArmState, r) as i32 + (d as i32) * 4;
            self.fb.ins().store(MemFlags::trusted(), val_slow, self.state_ptr, off);
            self.store_r15_const(self.cfg.pf(pc));
            self.fb.ins().return_(&[]);
        } else {
            // `rd == 15`: caller immediately emits `jump_to`, so let it flow to `merge`!
            self.fb.ins().jump(merge, &[val_slow.into()]);
        }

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
    /// and inline self-modifying code page checks.
    ///
    /// Returns `after_blk` already switched-to; if a self-modifying store or slow-path event fires,
    /// the emitted code sets `r[15] = self.cfg.pf(pc)` (pointing to the next instruction) and exits!
    pub(crate) fn emit_store(
        &mut self,
        pc: u32,
        addr: Value,
        val: Value,
        width: MemWidth,
        post_writeback: Option<(usize, Value)>,
    ) {
        let merge = self.fb.create_block();
        let slow_blk = self.fb.create_block();

        let (align_mask, store_val) = match width {
            MemWidth::U8 | MemWidth::S8 => (0xFFFF_FFFFu32, self.fb.ins().ireduce(types::I8, val)),
            MemWidth::U16 | MemWidth::S16 => {
                (0xFFFF_FFFEu32, self.fb.ins().ireduce(types::I16, val))
            }
            MemWidth::U32 => (0xFFFF_FFFCu32, val),
        };

        let emit_raw_store =
            |fb: &mut FunctionBuilder<'_>, ptr_ty: types::Type, base: Value, off_mask: u32| {
                let off32 = fb.ins().band_imm(addr, i64::from(off_mask & align_mask));
                let off =
                    if ptr_ty == types::I64 { fb.ins().uextend(types::I64, off32) } else { off32 };
                let ptr = fb.ins().iadd(base, off);
                fb.ins().store(MemFlags::trusted(), store_val, ptr, 0);
            };

        if self.cfg.is_arm9 {
            // Fast path 1: ARM9 DTCM (data-only, never needs code invalidation!)
            let dtcm_mask = self.fb.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.ctx_ptr,
                offset_of!(JitCtx, dtcm_mask) as i32,
            );
            let dtcm_base = self.fb.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.ctx_ptr,
                offset_of!(JitCtx, dtcm_base) as i32,
            );
            let masked = self.fb.ins().band(addr, dtcm_mask);
            let is_dtcm = self.fb.ins().icmp(IntCC::Equal, masked, dtcm_base);
            let dtcm_blk = self.fb.create_block();
            let check_main = self.fb.create_block();
            self.fb.ins().brif(is_dtcm, dtcm_blk, &[], check_main, &[]);
            self.fb.seal_block(dtcm_blk);
            self.fb.seal_block(check_main);

            self.fb.switch_to_block(dtcm_blk);
            let dtcm_ptr = self.fb.ins().load(
                self.ptr_ty,
                MemFlags::trusted(),
                self.ctx_ptr,
                offset_of!(JitCtx, dtcm) as i32,
            );
            emit_raw_store(&mut self.fb, self.ptr_ty, dtcm_ptr, 0x3FFF);
            self.add_cycles(self.cfg.arm9_mem_cycles(pc, 1));
            self.fb.ins().jump(merge, &[]);

            self.fb.switch_to_block(check_main);
            if self.cfg.arm9_main_fast_rw {
                let hi = self.fb.ins().band_imm(addr, 0xFFC0_0000u32 as i64);
                let is_main = self.fb.ins().icmp_imm(IntCC::Equal, hi, 0x0200_0000);
                let main_blk = self.fb.create_block();
                self.fb.ins().brif(is_main, main_blk, &[], slow_blk, &[]);
                self.fb.seal_block(main_blk);

                self.fb.switch_to_block(main_blk);
                let main_ptr = self.fb.ins().load(
                    self.ptr_ty,
                    MemFlags::trusted(),
                    self.ctx_ptr,
                    offset_of!(JitCtx, main_ram) as i32,
                );
                emit_raw_store(&mut self.fb, self.ptr_ty, main_ptr, 0x003F_FFFF);
                let d_cyc = match width {
                    MemWidth::U32 => self.cfg.arm9_main_t32,
                    _ => self.cfg.arm9_main_t16,
                };
                self.add_cycles(self.cfg.arm9_mem_cycles(pc, d_cyc));
                self.emit_main_ram_smc_check(pc, addr, post_writeback, merge);
            } else {
                self.fb.ins().jump(slow_blk, &[]);
            }
        } else {
            // ARM7 Fast path 1: ARM7 WRAM
            let hi7 = self.fb.ins().band_imm(addr, 0xFF80_0000u32 as i64);
            let is_wram = self.fb.ins().icmp_imm(IntCC::Equal, hi7, 0x0380_0000);
            let wram_blk = self.fb.create_block();
            let check_main = self.fb.create_block();
            self.fb.ins().brif(is_wram, wram_blk, &[], check_main, &[]);
            self.fb.seal_block(wram_blk);
            self.fb.seal_block(check_main);

            self.fb.switch_to_block(wram_blk);
            let wram_ptr = self.fb.ins().load(
                self.ptr_ty,
                MemFlags::trusted(),
                self.ctx_ptr,
                offset_of!(JitCtx, arm7_wram) as i32,
            );
            emit_raw_store(&mut self.fb, self.ptr_ty, wram_ptr, 0xFFFF);
            self.add_cycles(self.cfg.arm7_mem_cycles(false, 0x03, 1));
            self.emit_wram7_smc_check(pc, addr, post_writeback, merge);

            self.fb.switch_to_block(check_main);
            // ARM7 Fast path 2: Main RAM
            let hi_m = self.fb.ins().band_imm(addr, 0xFF00_0000u32 as i64);
            let is_main = self.fb.ins().icmp_imm(IntCC::Equal, hi_m, 0x0200_0000);
            let main_blk = self.fb.create_block();
            self.fb.ins().brif(is_main, main_blk, &[], slow_blk, &[]);
            self.fb.seal_block(main_blk);

            self.fb.switch_to_block(main_blk);
            let main_ptr = self.fb.ins().load(
                self.ptr_ty,
                MemFlags::trusted(),
                self.ctx_ptr,
                offset_of!(JitCtx, main_ram) as i32,
            );
            emit_raw_store(&mut self.fb, self.ptr_ty, main_ptr, 0x003F_FFFF);
            let d_cyc = if width == MemWidth::U32 { 9 } else { 8 };
            self.add_cycles(self.cfg.arm7_mem_cycles(false, 0x02, d_cyc));
            self.emit_main_ram_smc_check(pc, addr, post_writeback, merge);
        }

        // Slow path: call Rust helper.
        self.fb.seal_block(slow_blk);
        self.fb.switch_to_block(slow_blk);
        self.touched_io = true;
        self.flush_state();
        self.store_r15_const(self.cfg.pf(pc));
        let helpers = self.fb.ins().load(
            self.ptr_ty,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, helpers) as i32,
        );
        let h_off = match width {
            MemWidth::U8 | MemWidth::S8 => offset_of!(HelperTable, write8),
            MemWidth::U16 | MemWidth::S16 => offset_of!(HelperTable, write16),
            MemWidth::U32 => offset_of!(HelperTable, write32),
        };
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
            // Only apply writeback when `force_exit == 1` (event/halt), not `2` (data_abort).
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

    /// Inline self-modifying code check for a fast-path Main RAM store.
    fn emit_main_ram_smc_check(
        &mut self,
        pc: u32,
        addr: Value,
        post_writeback: Option<(usize, Value)>,
        cont_blk: Block,
    ) {
        let masked = self.fb.ins().band_imm(addr, 0x003F_FFFF);
        let page = self.fb.ins().ushr_imm(masked, 10); // 0..4095
        let word_idx = self.fb.ins().ushr_imm(page, 6); // 0..63
        let byte_off32 = self.fb.ins().ishl_imm(word_idx, 3);
        let byte_off = if self.ptr_ty == types::I64 {
            self.fb.ins().uextend(types::I64, byte_off32)
        } else {
            byte_off32
        };
        let has_base = self.fb.ins().load(
            self.ptr_ty,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, has_code_main) as i32,
        );
        let has_ptr = self.fb.ins().iadd(has_base, byte_off);
        let has_word = self.fb.ins().load(types::I64, MemFlags::trusted(), has_ptr, 0);
        let bit_idx = self.fb.ins().band_imm(page, 63);
        let one = self.fb.ins().iconst(types::I64, 1);
        let bit_mask = self.fb.ins().ishl(one, bit_idx);
        let hit = self.fb.ins().band(has_word, bit_mask);
        let is_smc = self.fb.ins().icmp_imm(IntCC::NotEqual, hit, 0);

        let smc_blk = self.fb.create_block();
        self.fb.ins().brif(is_smc, smc_blk, &[], cont_blk, &[]);
        self.fb.seal_block(smc_blk);

        self.fb.switch_to_block(smc_blk);
        let dirty_base = self.fb.ins().load(
            self.ptr_ty,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, code_dirty_main) as i32,
        );
        let dirty_ptr = self.fb.ins().iadd(dirty_base, byte_off);
        let old_d = self.fb.ins().load(types::I64, MemFlags::trusted(), dirty_ptr, 0);
        let new_d = self.fb.ins().bor(old_d, bit_mask);
        self.fb.ins().store(MemFlags::trusted(), new_d, dirty_ptr, 0);

        let reg_ptr = self.fb.ins().load(
            self.ptr_ty,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, code_dirty_regions) as i32,
        );
        let old_r = self.fb.ins().load(types::I8, MemFlags::trusted(), reg_ptr, 0);
        let new_r = self.fb.ins().bor_imm(old_r, 1);
        self.fb.ins().store(MemFlags::trusted(), new_r, reg_ptr, 0);

        let one32 = self.fb.ins().iconst(types::I32, 1);
        self.fb.ins().store(
            MemFlags::trusted(),
            one32,
            self.ctx_ptr,
            offset_of!(JitCtx, force_exit) as i32,
        );
        if let Some((rn, wb_val)) = post_writeback {
            self.set_r(rn, wb_val);
        }
        self.exit_with_r15(self.cfg.pf(pc));
    }

    /// Inline self-modifying code check for a fast-path ARM7 WRAM store.
    fn emit_wram7_smc_check(
        &mut self,
        pc: u32,
        addr: Value,
        post_writeback: Option<(usize, Value)>,
        cont_blk: Block,
    ) {
        let masked = self.fb.ins().band_imm(addr, 0xFFFF);
        let page = self.fb.ins().ushr_imm(masked, 10); // 0..63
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

        let smc_blk = self.fb.create_block();
        self.fb.ins().brif(is_smc, smc_blk, &[], cont_blk, &[]);
        self.fb.seal_block(smc_blk);

        self.fb.switch_to_block(smc_blk);
        let dirty_ptr = self.fb.ins().load(
            self.ptr_ty,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, code_dirty_wram7) as i32,
        );
        let old_d = self.fb.ins().load(types::I64, MemFlags::trusted(), dirty_ptr, 0);
        let new_d = self.fb.ins().bor(old_d, bit_mask);
        self.fb.ins().store(MemFlags::trusted(), new_d, dirty_ptr, 0);

        let reg_ptr = self.fb.ins().load(
            self.ptr_ty,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, code_dirty_regions) as i32,
        );
        let old_r = self.fb.ins().load(types::I8, MemFlags::trusted(), reg_ptr, 0);
        let new_r = self.fb.ins().bor_imm(old_r, 4);
        self.fb.ins().store(MemFlags::trusted(), new_r, reg_ptr, 0);

        let one32 = self.fb.ins().iconst(types::I32, 1);
        self.fb.ins().store(
            MemFlags::trusted(),
            one32,
            self.ctx_ptr,
            offset_of!(JitCtx, force_exit) as i32,
        );
        if let Some((rn, wb_val)) = post_writeback {
            self.set_r(rn, wb_val);
        }
        self.exit_with_r15(self.cfg.pf(pc));
    }

    /// Calls `helpers.interp_arm` or `helpers.interp_thumb` for a rare/complex instruction,
    /// checks `force_exit`, and reloads cached registers if continuing.
    pub(crate) fn emit_interp_fallback(&mut self, pc: u32, instr: u32, terminate: bool) {
        self.touched_io = true;
        self.flush_state();
        let helpers = self.fb.ins().load(
            self.ptr_ty,
            MemFlags::trusted(),
            self.ctx_ptr,
            offset_of!(JitCtx, helpers) as i32,
        );
        let h_off = if self.cfg.thumb {
            offset_of!(HelperTable, interp_thumb)
        } else {
            offset_of!(HelperTable, interp_arm)
        };
        let fptr = self.fb.ins().load(self.ptr_ty, MemFlags::trusted(), helpers, h_off as i32);
        let iv = self.fb.ins().iconst(types::I32, i64::from(instr));
        let pf = self.fb.ins().iconst(types::I32, i64::from(self.cfg.pf(pc)));
        let cc = self.fb.ins().iconst(types::I32, i64::from(self.cfg.arm9_code_cycles(pc)));
        self.fb.ins().call_indirect(self.sig_interp, fptr, &[self.ctx_ptr, iv, pf, cc]);

        if terminate {
            self.fb.ins().return_(&[]);
        } else {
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
            self.reload_all();
        }
    }

    /// Seals `loop_header` (if created) and finalizes the Cranelift `FunctionBuilder`.
    pub(crate) fn finish(mut self) {
        if let Some(lh) = self.loop_header {
            self.fb.seal_block(lh);
        }
        self.fb.finalize();
    }
}
