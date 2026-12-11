//! ARM (32-bit) basic-block scanner and Cranelift IR translator for ARM946E-S and ARM7TDMI.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{InstBuilder, Value, types};

use crate::emit::{BlockConfig, BlockEmitter, MemWidth};

/// Maximum number of ARM instructions compiled into a single basic block.
pub(crate) const MAX_ARM_BLOCK_INSNS: usize = 64;

/// Result of pre-scanning a raw ARM instruction slice before IR emission.
pub(crate) struct ArmBlockScan {
    pub insns: Vec<u32>,
    pub used_r: u16,
    pub used_cpsr: bool,
    pub has_self_loop: bool,
}

/// Scans an ARM basic block starting at `cfg.start_pc` without crossing a 1 KB page boundary.
pub(crate) fn scan_arm_block(cfg: &BlockConfig, mut fetch: impl FnMut(u32) -> u32) -> ArmBlockScan {
    let page_base = cfg.start_pc & !0x3FF;
    let mut insns = Vec::with_capacity(16);
    let mut has_self_loop = false;
    let mut used_r: u16 = 0;
    let mut used_cpsr = false;

    for i in 0..MAX_ARM_BLOCK_INSNS {
        let pc = cfg.start_pc.wrapping_add((i as u32) * 4);
        if (pc & !0x3FF) != page_base {
            break;
        }
        let instr = fetch(pc);
        insns.push(instr);

        let cond = instr >> 28;
        if cond != 0xE {
            used_cpsr = true;
        }

        // Check for self-loop back-edge on B (never on BL since BL writes LR and usually calls).
        if cond <= 0xE && ((instr >> 24) & 0xF) == 0xA {
            let offset = ((instr << 8) as i32) >> 6;
            let target = cfg.pf(pc).wrapping_add(offset as u32);
            if target == cfg.start_pc {
                has_self_loop = true;
            }
        }

        // Collect conservative register usage mask for this instruction.
        let (r_mask, touches_cpsr, terminates) = classify_arm(instr, cfg.is_arm9);
        used_r |= r_mask;
        used_cpsr |= touches_cpsr;

        if terminates {
            break;
        }
    }

    ArmBlockScan { insns, used_r: used_r & 0x7FFF, used_cpsr, has_self_loop }
}

/// Returns `(used_r_mask, uses_cpsr, terminates_block)` for one ARM instruction.
fn classify_arm(instr: u32, is_arm9: bool) -> (u16, bool, bool) {
    let cond = instr >> 28;
    if cond == 0xF {
        if is_arm9 && (instr & 0xFE00_0000) == 0xFA00_0000 {
            // BLX <imm>
            return (1 << 14, true, true);
        }
        return (0x7FFF, true, true);
    }

    let uncond = cond == 0xE;
    let top3 = (instr >> 25) & 7;
    match top3 {
        // B / BL
        5 => {
            let link = (instr & (1 << 24)) != 0;
            (if link { 1 << 14 } else { 0 }, false, uncond)
        }
        // Data-processing immediate (or MSR imm)
        1 => {
            let op = (instr >> 21) & 0xF;
            let s = (instr & (1 << 20)) != 0;
            if !s && (8..=11).contains(&op) {
                // MSR immediate -> fallback & terminate
                return (0x7FFF, true, true);
            }
            let rn = ((instr >> 16) & 0xF) as usize;
            let rd = ((instr >> 12) & 0xF) as usize;
            let mut m = 0u16;
            if op != 13 && op != 15 {
                m |= reg_bit(rn);
            }
            if !(8..=11).contains(&op) {
                m |= reg_bit(rd);
            }
            let cpsr = s || matches!(op, 5..=11);
            let term = uncond && !(8..=11).contains(&op) && rd == 15;
            (m, cpsr, term)
        }
        // Data-processing register / Multiply / BX / CLZ / Halfword / SWP / MRS / MSR
        0 => {
            let b7 = (instr >> 7) & 1;
            let b4 = (instr >> 4) & 1;
            if b7 == 1 && b4 == 1 {
                let sh = (instr >> 5) & 3;
                if sh == 0 {
                    // Multiply / SWP
                    let bits24_20 = (instr >> 20) & 0x1F;
                    if bits24_20 <= 3 {
                        // MUL / MLA
                        let rd = ((instr >> 16) & 0xF) as usize;
                        let rn = ((instr >> 12) & 0xF) as usize;
                        let rs = ((instr >> 8) & 0xF) as usize;
                        let rm = (instr & 0xF) as usize;
                        let s = (instr & (1 << 20)) != 0;
                        let mut m = reg_bit(rd) | reg_bit(rs) | reg_bit(rm);
                        if (bits24_20 & 2) != 0 {
                            m |= reg_bit(rn);
                        }
                        return (m, s, false);
                    }
                    if (8..=15).contains(&bits24_20) {
                        // UMULL / UMLAL / SMULL / SMLAL
                        let rd_hi = ((instr >> 16) & 0xF) as usize;
                        let rd_lo = ((instr >> 12) & 0xF) as usize;
                        let rs = ((instr >> 8) & 0xF) as usize;
                        let rm = (instr & 0xF) as usize;
                        let s = (instr & (1 << 20)) != 0;
                        return (
                            reg_bit(rd_hi) | reg_bit(rd_lo) | reg_bit(rs) | reg_bit(rm),
                            s,
                            false,
                        );
                    }
                    return (0x7FFF, true, false);
                }
                // Halfword / signed byte / doubleword transfer
                let rn = ((instr >> 16) & 0xF) as usize;
                let rd = ((instr >> 12) & 0xF) as usize;
                let rm = (instr & 0xF) as usize;
                let is_imm = (instr & (1 << 22)) != 0;
                let is_load = (instr & (1 << 20)) != 0;
                if !is_load && sh >= 2 {
                    // LDRD / STRD -> fallback
                    return (0x7FFF, true, false);
                }
                let mut m = reg_bit(rn) | reg_bit(rd);
                if !is_imm {
                    m |= reg_bit(rm);
                }
                return (m, false, uncond && is_load && rd == 15);
            }
            // BX / BLX reg / CLZ / MRS / MSR / DSP
            let op = (instr >> 21) & 0xF;
            let s = (instr & (1 << 20)) != 0;
            if !s && (8..=11).contains(&op) {
                if (instr & 0x0FFF_FFF0) == 0x012F_FF10 {
                    // BX Rm
                    return (reg_bit((instr & 0xF) as usize), true, uncond);
                }
                if is_arm9 && (instr & 0x0FFF_FFF0) == 0x012F_FF30 {
                    // BLX Rm
                    return (reg_bit((instr & 0xF) as usize) | (1 << 14), true, uncond);
                }
                if is_arm9 && (instr & 0x0FFF_0FF0) == 0x016F_0F10 {
                    // CLZ Rd, Rm
                    let rd = ((instr >> 12) & 0xF) as usize;
                    let rm = (instr & 0xF) as usize;
                    return (reg_bit(rd) | reg_bit(rm), false, false);
                }
                // MRS / MSR / QADD / SMLAXY -> fallback
                let is_msr = (instr & 0x0FB0_00F0) == 0x0120_0000;
                return (0x7FFF, true, is_msr);
            }
            // Standard ALU register (imm-shift or reg-shift)
            let rn = ((instr >> 16) & 0xF) as usize;
            let rd = ((instr >> 12) & 0xF) as usize;
            let rm = (instr & 0xF) as usize;
            let rs = ((instr >> 8) & 0xF) as usize;
            let mut m = reg_bit(rm);
            if op != 13 && op != 15 {
                m |= reg_bit(rn);
            }
            if !(8..=11).contains(&op) {
                m |= reg_bit(rd);
            }
            if b4 == 1 {
                m |= reg_bit(rs);
            }
            let shift_type = (instr >> 5) & 3;
            let shift_imm = (instr >> 7) & 0x1F;
            let uses_rrx = b4 == 0 && shift_type == 3 && shift_imm == 0;
            let cpsr = s || uses_rrx || matches!(op, 5..=11);
            let term = uncond && !(8..=11).contains(&op) && rd == 15;
            (m, cpsr, term)
        }
        // Single data transfer (imm / reg)
        2 | 3 => {
            if top3 == 3 && (instr & (1 << 4)) != 0 {
                // Undefined / media
                return (0x7FFF, true, true);
            }
            let rn = ((instr >> 16) & 0xF) as usize;
            let rd = ((instr >> 12) & 0xF) as usize;
            let is_load = (instr & (1 << 20)) != 0;
            let is_byte = (instr & (1 << 22)) != 0;
            let mut m = reg_bit(rn) | reg_bit(rd);
            let mut cpsr = false;
            if top3 == 3 {
                m |= reg_bit((instr & 0xF) as usize);
                if ((instr >> 5) & 3) == 3 && ((instr >> 7) & 0x1F) == 0 {
                    cpsr = true; // RRX
                }
            }
            let term = uncond && is_load && !is_byte && rd == 15;
            (m, cpsr, term)
        }
        // Block data transfer (LDM / STM)
        4 => {
            let s_bit = (instr & (1 << 22)) != 0;
            let is_load = (instr & (1 << 20)) != 0;
            let has_pc = (instr & (1 << 15)) != 0;
            let term = (uncond && is_load && has_pc) || s_bit;
            (0x7FFF, s_bit || has_pc, term)
        }
        // Coprocessor / SWI
        _ => (0x7FFF, true, true),
    }
}

#[inline]
const fn reg_bit(r: usize) -> u16 {
    if r < 15 { 1u16 << r } else { 0 }
}

/// Emits Cranelift IR for an entire pre-scanned ARM basic block.
pub(crate) fn emit_arm_block(em: &mut BlockEmitter<'_, '_>, scan: &ArmBlockScan) {
    let mut terminated = false;
    let mut last_pc = em.cfg.start_pc;

    for (i, &instr) in scan.insns.iter().enumerate() {
        let pc = em.cfg.start_pc.wrapping_add((i as u32) * 4);
        last_pc = pc;
        let cond = instr >> 28;

        if cond == 0xF {
            if em.cfg.is_arm9 && (instr & 0xFE00_0000) == 0xFA00_0000 {
                let mut offset = ((instr << 8) as i32) >> 6;
                if (instr & 0x0100_0000) != 0 {
                    offset += 2;
                }
                let lr = em.fb.ins().iconst(types::I32, i64::from(em.cfg.pf(pc).wrapping_sub(4)));
                em.set_r(14, lr);
                let target = em.cfg.pf(pc).wrapping_add(offset as u32);
                em.emit_direct_branch(target, true);
                terminated = true;
                break;
            }
            em.emit_interp_fallback(pc, instr, true);
            terminated = true;
            break;
        }

        if cond == 0xE {
            if emit_arm_body(em, pc, instr) {
                terminated = true;
                break;
            }
        } else {
            let cond_val = em.emit_cond(cond);
            let then_blk = em.fb.create_block();
            let else_blk = em.fb.create_block();
            let next_blk = em.fb.create_block();
            em.fb.ins().brif(cond_val, then_blk, &[], else_blk, &[]);
            em.fb.seal_block(then_blk);
            em.fb.seal_block(else_blk);

            em.fb.switch_to_block(then_blk);
            let branch_terminated = emit_arm_body(em, pc, instr);
            if !branch_terminated {
                em.fb.ins().jump(next_blk, &[]);
            }

            em.fb.switch_to_block(else_blk);
            em.add_cycles(em.cfg.seq_cycles(pc));
            em.fb.ins().jump(next_blk, &[]);

            em.fb.seal_block(next_blk);
            em.fb.switch_to_block(next_blk);
        }
    }

    if !terminated {
        let next_r15 = em.cfg.pf(last_pc);
        em.exit_with_r15(next_r15);
    }
}

/// Emits one ARM instruction body (condition already passed). Returns `true` if it terminated the current IR block.
fn emit_arm_body(em: &mut BlockEmitter<'_, '_>, pc: u32, instr: u32) -> bool {
    let top3 = (instr >> 25) & 7;
    match top3 {
        // B / BL
        5 => {
            if (instr & (1 << 24)) != 0 {
                let lr = em.fb.ins().iconst(types::I32, i64::from(em.cfg.pf(pc).wrapping_sub(4)));
                em.set_r(14, lr);
            }
            let offset = ((instr << 8) as i32) >> 6;
            let target = em.cfg.pf(pc).wrapping_add(offset as u32);
            em.emit_direct_branch(target, false);
            true
        }
        // Data processing immediate
        1 => {
            let op = ((instr >> 21) & 0xF) as u8;
            let s = (instr & (1 << 20)) != 0;
            if !s && (8..=11).contains(&op) {
                em.emit_interp_fallback(pc, instr, true);
                return true;
            }
            let rot = (instr >> 7) & 0x1E;
            let imm = (instr & 0xFF).rotate_right(rot);
            let b = em.fb.ins().iconst(types::I32, i64::from(imm));
            let shift_carry = if s && is_logical_op(op) && rot != 0 {
                Some(em.fb.ins().iconst(types::I32, i64::from((imm >> 31) & 1)))
            } else {
                None
            };
            emit_arm_alu(em, pc, instr, op, s, b, shift_carry, 0)
        }
        // Data processing register / Multiply / BX / CLZ / Halfword
        0 => emit_arm_group0(em, pc, instr),
        // Single data transfer (imm / reg)
        2 | 3 => {
            if top3 == 3 && (instr & (1 << 4)) != 0 {
                em.emit_interp_fallback(pc, instr, true);
                return true;
            }
            emit_arm_ldrstr(em, pc, instr, top3 == 3)
        }
        // Block transfer (LDM / STM) - delegate to interpreter helper (uses fast burst_read32/write32)
        4 => {
            let s_bit = (instr & (1 << 22)) != 0;
            let is_load = (instr & (1 << 20)) != 0;
            let has_pc = (instr & (1 << 15)) != 0;
            let term = s_bit || (is_load && has_pc);
            em.emit_interp_fallback(pc, instr, term);
            term
        }
        // Coprocessor / SWI
        _ => {
            em.emit_interp_fallback(pc, instr, true);
            true
        }
    }
}

#[inline]
const fn is_logical_op(op: u8) -> bool {
    matches!(op, 0 | 1 | 8 | 9 | 12 | 13 | 14 | 15)
}

fn emit_arm_group0(em: &mut BlockEmitter<'_, '_>, pc: u32, instr: u32) -> bool {
    let b7 = (instr >> 7) & 1;
    let b4 = (instr >> 4) & 1;

    if b7 == 1 && b4 == 1 {
        let sh = (instr >> 5) & 3;
        if sh == 0 {
            // Multiply (ARM9 has constant cycles; ARM7 has data-dependent multiplier cycles -> fallback).
            let bits24_20 = (instr >> 20) & 0x1F;
            if em.cfg.is_arm9 && bits24_20 <= 3 {
                let rd = ((instr >> 16) & 0xF) as usize;
                let rn = ((instr >> 12) & 0xF) as usize;
                let rs = ((instr >> 8) & 0xF) as usize;
                let rm = (instr & 0xF) as usize;
                if rd < 15 && rs < 15 && rm < 15 && ((bits24_20 & 2) == 0 || rn < 15) {
                    let vm = em.get_r(rm, pc);
                    let vs = em.get_r(rs, pc);
                    let mut res = em.fb.ins().imul(vm, vs);
                    if (bits24_20 & 2) != 0 {
                        let vn = em.get_r(rn, pc);
                        res = em.fb.ins().iadd(res, vn);
                    }
                    em.set_r(rd, res);
                    let s = (instr & (1 << 20)) != 0;
                    if s {
                        em.set_nz(res);
                    }
                    em.add_cycles(em.cfg.ci_cycles(pc, if s { 3 } else { 1 }));
                    return false;
                }
            }
            if em.cfg.is_arm9 && (8..=15).contains(&bits24_20) {
                let rd_hi = ((instr >> 16) & 0xF) as usize;
                let rd_lo = ((instr >> 12) & 0xF) as usize;
                let rs = ((instr >> 8) & 0xF) as usize;
                let rm = (instr & 0xF) as usize;
                if rd_hi < 15 && rd_lo < 15 && rs < 15 && rm < 15 {
                    let signed = (bits24_20 & 4) != 0;
                    let accum = (bits24_20 & 2) != 0;
                    let s = (bits24_20 & 1) != 0;
                    let vm = em.get_r(rm, pc);
                    let vs = em.get_r(rs, pc);
                    let m64 = if signed {
                        em.fb.ins().sextend(types::I64, vm)
                    } else {
                        em.fb.ins().uextend(types::I64, vm)
                    };
                    let s64 = if signed {
                        em.fb.ins().sextend(types::I64, vs)
                    } else {
                        em.fb.ins().uextend(types::I64, vs)
                    };
                    let mut prod = em.fb.ins().imul(m64, s64);
                    if accum {
                        let lo = em.get_r(rd_lo, pc);
                        let hi = em.get_r(rd_hi, pc);
                        let lo64 = em.fb.ins().uextend(types::I64, lo);
                        let hi64 = em.fb.ins().uextend(types::I64, hi);
                        let hi_sh = em.fb.ins().ishl_imm(hi64, 32);
                        let acc = em.fb.ins().bor(lo64, hi_sh);
                        prod = em.fb.ins().iadd(prod, acc);
                    }
                    let out_lo = em.fb.ins().ireduce(types::I32, prod);
                    let prod_hi = em.fb.ins().ushr_imm(prod, 32);
                    let out_hi = em.fb.ins().ireduce(types::I32, prod_hi);
                    em.set_r(rd_lo, out_lo);
                    em.set_r(rd_hi, out_hi);
                    if s {
                        let cpsr = em.get_cpsr();
                        let cleared = em.fb.ins().band_imm(cpsr, 0x3FFF_FFFF);
                        let n_bit = em.fb.ins().band_imm(out_hi, 0x8000_0000u32 as i64);
                        let is_z = em.fb.ins().icmp_imm(IntCC::Equal, prod, 0);
                        let z32 = em.fb.ins().uextend(types::I32, is_z);
                        let z_bit = em.fb.ins().ishl_imm(z32, 30);
                        let nz = em.fb.ins().bor(n_bit, z_bit);
                        let next = em.fb.ins().bor(cleared, nz);
                        em.set_cpsr(next);
                    }
                    em.add_cycles(em.cfg.ci_cycles(pc, if s { 3 } else { 1 }));
                    return false;
                }
            }
            em.emit_interp_fallback(pc, instr, false);
            return false;
        }
        // Halfword / signed byte load/store
        return emit_arm_hd_ldrstr(em, pc, instr, sh as u8);
    }

    let op = ((instr >> 21) & 0xF) as u8;
    let s = (instr & (1 << 20)) != 0;
    if !s && (8..=11).contains(&op) {
        if (instr & 0x0FFF_FFF0) == 0x012F_FF10 {
            // BX Rm
            let target = em.get_r((instr & 0xF) as usize, pc);
            em.emit_jump_to_helper(target, false);
            return true;
        }
        if em.cfg.is_arm9 && (instr & 0x0FFF_FFF0) == 0x012F_FF30 {
            // BLX Rm
            let rm = (instr & 0xF) as usize;
            let target = em.get_r(rm, pc);
            let lr = em.fb.ins().iconst(types::I32, i64::from(em.cfg.pf(pc).wrapping_sub(4)));
            em.set_r(14, lr);
            em.emit_jump_to_helper(target, false);
            return true;
        }
        if em.cfg.is_arm9 && (instr & 0x0FFF_0FF0) == 0x016F_0F10 {
            // CLZ Rd, Rm
            let rd = ((instr >> 12) & 0xF) as usize;
            let rm = (instr & 0xF) as usize;
            if rd < 15 && rm < 15 {
                let v = em.get_r(rm, pc);
                let c = em.fb.ins().clz(v);
                em.set_r(rd, c);
                em.add_cycles(em.cfg.seq_cycles(pc));
                return false;
            }
        }
        // MRS / MSR / DSP -> fallback
        let is_msr = (instr & 0x0FB0_00F0) == 0x0120_0000;
        em.emit_interp_fallback(pc, instr, is_msr);
        return is_msr;
    }

    // ALU register + immediate shift (b4 == 0) or register shift (b4 == 1)
    let rm = (instr & 0xF) as usize;
    let shift_type = (instr >> 5) & 3;
    let set_shift_carry = s && is_logical_op(op);

    if b4 == 0 {
        let shift_imm = (instr >> 7) & 0x1F;
        let val = em.get_r(rm, pc);
        let (b, carry) = emit_shift_imm(em, val, shift_type, shift_imm, set_shift_carry);
        emit_arm_alu(em, pc, instr, op, s, b, carry, 0)
    } else {
        // Register shift: fallback if any operand is R15 (PC+12 edge case), else native.
        let rn = ((instr >> 16) & 0xF) as usize;
        let rs = ((instr >> 8) & 0xF) as usize;
        let rd = ((instr >> 12) & 0xF) as usize;
        if rm == 15 || rn == 15 || rs == 15 || rd == 15 {
            let term = !(8..=11).contains(&op) && rd == 15;
            em.emit_interp_fallback(pc, instr, term);
            return term;
        }
        let val = em.get_r(rm, pc);
        let sh_reg = em.get_r(rs, pc);
        let sh = em.fb.ins().band_imm(sh_reg, 0xFF);
        let (b, carry) = emit_shift_reg(em, val, shift_type, sh, set_shift_carry);
        emit_arm_alu(em, pc, instr, op, s, b, carry, 1)
    }
}

fn emit_shift_imm(
    em: &mut BlockEmitter<'_, '_>,
    val: Value,
    shift_type: u32,
    s: u32,
    need_carry: bool,
) -> (Value, Option<Value>) {
    match shift_type {
        0 => {
            // LSL
            if s == 0 {
                (val, None)
            } else {
                let c = if need_carry {
                    let t = em.fb.ins().ushr_imm(val, i64::from(32 - s));
                    Some(em.fb.ins().band_imm(t, 1))
                } else {
                    None
                };
                (em.fb.ins().ishl_imm(val, i64::from(s)), c)
            }
        }
        1 => {
            // LSR
            if s == 0 {
                let c = if need_carry { Some(em.fb.ins().ushr_imm(val, 31)) } else { None };
                (em.fb.ins().iconst(types::I32, 0), c)
            } else {
                let c = if need_carry {
                    let t = em.fb.ins().ushr_imm(val, i64::from(s - 1));
                    Some(em.fb.ins().band_imm(t, 1))
                } else {
                    None
                };
                (em.fb.ins().ushr_imm(val, i64::from(s)), c)
            }
        }
        2 => {
            // ASR
            if s == 0 {
                let c = if need_carry { Some(em.fb.ins().ushr_imm(val, 31)) } else { None };
                (em.fb.ins().sshr_imm(val, 31), c)
            } else {
                let c = if need_carry {
                    let t = em.fb.ins().ushr_imm(val, i64::from(s - 1));
                    Some(em.fb.ins().band_imm(t, 1))
                } else {
                    None
                };
                (em.fb.ins().sshr_imm(val, i64::from(s)), c)
            }
        }
        _ => {
            // ROR / RRX
            if s == 0 {
                let c = if need_carry { Some(em.fb.ins().band_imm(val, 1)) } else { None };
                let cpsr = em.get_cpsr();
                let old_c = em.fb.ins().band_imm(cpsr, 0x2000_0000);
                let hi = em.fb.ins().ishl_imm(old_c, 2);
                let lo = em.fb.ins().ushr_imm(val, 1);
                (em.fb.ins().bor(lo, hi), c)
            } else {
                let c = if need_carry {
                    let t = em.fb.ins().ushr_imm(val, i64::from(s - 1));
                    Some(em.fb.ins().band_imm(t, 1))
                } else {
                    None
                };
                (em.fb.ins().rotr_imm(val, i64::from(s)), c)
            }
        }
    }
}

fn emit_shift_reg(
    em: &mut BlockEmitter<'_, '_>,
    val: Value,
    shift_type: u32,
    sh: Value,
    need_carry: bool,
) -> (Value, Option<Value>) {
    let old_c = if need_carry {
        let cpsr = em.get_cpsr();
        let s = em.fb.ins().ushr_imm(cpsr, 29);
        Some(em.fb.ins().band_imm(s, 1))
    } else {
        None
    };

    let merge = em.fb.create_block();
    em.fb.append_block_param(merge, types::I32);
    if need_carry {
        em.fb.append_block_param(merge, types::I32);
    }

    let is_zero = em.fb.ins().icmp_imm(IntCC::Equal, sh, 0);
    let nz_blk = em.fb.create_block();
    if let Some(oc) = old_c {
        em.fb.ins().brif(is_zero, merge, &[val.into(), oc.into()], nz_blk, &[]);
    } else {
        em.fb.ins().brif(is_zero, merge, &[val.into()], nz_blk, &[]);
    }
    em.fb.seal_block(nz_blk);
    em.fb.switch_to_block(nz_blk);

    match shift_type {
        0 => {
            // LSL Rs
            let lt32 = em.fb.ins().icmp_imm(IntCC::UnsignedLessThan, sh, 32);
            let small = em.fb.create_block();
            let big = em.fb.create_block();
            em.fb.ins().brif(lt32, small, &[], big, &[]);
            em.fb.seal_block(small);
            em.fb.seal_block(big);

            em.fb.switch_to_block(small);
            let res = em.fb.ins().ishl(val, sh);
            if need_carry {
                let c32 = em.fb.ins().iconst(types::I32, 32);
                let inv = em.fb.ins().isub(c32, sh);
                let t = em.fb.ins().ushr(val, inv);
                let c = em.fb.ins().band_imm(t, 1);
                em.fb.ins().jump(merge, &[res.into(), c.into()]);
            } else {
                em.fb.ins().jump(merge, &[res.into()]);
            }

            em.fb.switch_to_block(big);
            let zero = em.fb.ins().iconst(types::I32, 0);
            if need_carry {
                let eq32 = em.fb.ins().icmp_imm(IntCC::Equal, sh, 32);
                let eq32_i32 = em.fb.ins().uextend(types::I32, eq32);
                let b0 = em.fb.ins().band_imm(val, 1);
                let c = em.fb.ins().band(eq32_i32, b0);
                em.fb.ins().jump(merge, &[zero.into(), c.into()]);
            } else {
                em.fb.ins().jump(merge, &[zero.into()]);
            }
        }
        1 => {
            // LSR Rs
            let lt32 = em.fb.ins().icmp_imm(IntCC::UnsignedLessThan, sh, 32);
            let small = em.fb.create_block();
            let big = em.fb.create_block();
            em.fb.ins().brif(lt32, small, &[], big, &[]);
            em.fb.seal_block(small);
            em.fb.seal_block(big);

            em.fb.switch_to_block(small);
            let res = em.fb.ins().ushr(val, sh);
            if need_carry {
                let sm1 = em.fb.ins().iadd_imm(sh, -1);
                let t = em.fb.ins().ushr(val, sm1);
                let c = em.fb.ins().band_imm(t, 1);
                em.fb.ins().jump(merge, &[res.into(), c.into()]);
            } else {
                em.fb.ins().jump(merge, &[res.into()]);
            }

            em.fb.switch_to_block(big);
            let zero = em.fb.ins().iconst(types::I32, 0);
            if need_carry {
                let eq32 = em.fb.ins().icmp_imm(IntCC::Equal, sh, 32);
                let eq32_i32 = em.fb.ins().uextend(types::I32, eq32);
                let b31 = em.fb.ins().ushr_imm(val, 31);
                let c = em.fb.ins().band(eq32_i32, b31);
                em.fb.ins().jump(merge, &[zero.into(), c.into()]);
            } else {
                em.fb.ins().jump(merge, &[zero.into()]);
            }
        }
        2 => {
            // ASR Rs
            let lt32 = em.fb.ins().icmp_imm(IntCC::UnsignedLessThan, sh, 32);
            let small = em.fb.create_block();
            let big = em.fb.create_block();
            em.fb.ins().brif(lt32, small, &[], big, &[]);
            em.fb.seal_block(small);
            em.fb.seal_block(big);

            em.fb.switch_to_block(small);
            let res = em.fb.ins().sshr(val, sh);
            if need_carry {
                let sm1 = em.fb.ins().iadd_imm(sh, -1);
                let t = em.fb.ins().ushr(val, sm1);
                let c = em.fb.ins().band_imm(t, 1);
                em.fb.ins().jump(merge, &[res.into(), c.into()]);
            } else {
                em.fb.ins().jump(merge, &[res.into()]);
            }

            em.fb.switch_to_block(big);
            let sign = em.fb.ins().sshr_imm(val, 31);
            if need_carry {
                let c = em.fb.ins().ushr_imm(val, 31);
                em.fb.ins().jump(merge, &[sign.into(), c.into()]);
            } else {
                em.fb.ins().jump(merge, &[sign.into()]);
            }
        }
        _ => {
            // ROR Rs (sh != 0)
            let sh5 = em.fb.ins().band_imm(sh, 31);
            let res = em.fb.ins().rotr(val, sh5);
            if need_carry {
                let c = em.fb.ins().ushr_imm(res, 31);
                em.fb.ins().jump(merge, &[res.into(), c.into()]);
            } else {
                em.fb.ins().jump(merge, &[res.into()]);
            }
        }
    }

    em.fb.seal_block(merge);
    em.fb.switch_to_block(merge);
    let r = em.fb.block_params(merge)[0];
    let c = if need_carry { Some(em.fb.block_params(merge)[1]) } else { None };
    (r, c)
}

#[allow(clippy::too_many_arguments)]
fn emit_arm_alu(
    em: &mut BlockEmitter<'_, '_>,
    pc: u32,
    instr: u32,
    op: u8,
    s: bool,
    b: Value,
    shift_carry: Option<Value>,
    extra_i: i32,
) -> bool {
    let rn = ((instr >> 16) & 0xF) as usize;
    let rd = ((instr >> 12) & 0xF) as usize;

    let set_logical = |em: &mut BlockEmitter<'_, '_>, res: Value, do_s: bool| {
        if do_s {
            if let Some(c) = shift_carry {
                em.set_nzc(res, c);
            } else {
                em.set_nz(res);
            }
        }
    };

    let res = match op {
        0 => {
            let a = em.get_r(rn, pc);
            let r = em.fb.ins().band(a, b);
            set_logical(em, r, s);
            r
        }
        1 => {
            let a = em.get_r(rn, pc);
            let r = em.fb.ins().bxor(a, b);
            set_logical(em, r, s);
            r
        }
        2 => {
            let a = em.get_r(rn, pc);
            em.emit_sub(a, b, s)
        }
        3 => {
            let a = em.get_r(rn, pc);
            em.emit_sub(b, a, s)
        }
        4 => {
            let a = em.get_r(rn, pc);
            em.emit_add(a, b, s)
        }
        5 => {
            let a = em.get_r(rn, pc);
            em.emit_adc(a, b, s)
        }
        6 => {
            let a = em.get_r(rn, pc);
            em.emit_sbc(a, b, s)
        }
        7 => {
            let a = em.get_r(rn, pc);
            em.emit_sbc(b, a, s)
        }
        8 => {
            let a = em.get_r(rn, pc);
            let r = em.fb.ins().band(a, b);
            set_logical(em, r, true);
            r
        }
        9 => {
            let a = em.get_r(rn, pc);
            let r = em.fb.ins().bxor(a, b);
            set_logical(em, r, true);
            r
        }
        10 => {
            let a = em.get_r(rn, pc);
            em.emit_sub(a, b, true)
        }
        11 => {
            let a = em.get_r(rn, pc);
            em.emit_add(a, b, true)
        }
        12 => {
            let a = em.get_r(rn, pc);
            let r = em.fb.ins().bor(a, b);
            set_logical(em, r, s);
            r
        }
        13 => {
            set_logical(em, b, s);
            b
        }
        14 => {
            let a = em.get_r(rn, pc);
            let nb = em.fb.ins().bnot(b);
            let r = em.fb.ins().band(a, nb);
            set_logical(em, r, s);
            r
        }
        _ => {
            let r = em.fb.ins().bnot(b);
            set_logical(em, r, s);
            r
        }
    };

    let cyc = if extra_i != 0 { em.cfg.ci_cycles(pc, extra_i) } else { em.cfg.seq_cycles(pc) };
    em.add_cycles(cyc);

    if !(8..=11).contains(&op) {
        if rd == 15 {
            if s {
                em.emit_jump_to_helper(res, true);
            } else {
                let target = em.fb.ins().band_imm(res, !1i64);
                em.emit_jump_to_helper(target, false);
            }
            return true;
        }
        em.set_r(rd, res);
    }
    false
}

fn emit_arm_ldrstr(em: &mut BlockEmitter<'_, '_>, pc: u32, instr: u32, is_reg: bool) -> bool {
    let is_pre = (instr & (1 << 24)) != 0;
    let is_up = (instr & (1 << 23)) != 0;
    let is_byte = (instr & (1 << 22)) != 0;
    let is_wb = (instr & (1 << 21)) != 0;
    let is_load = (instr & (1 << 20)) != 0;
    let rn = ((instr >> 16) & 0xF) as usize;
    let rd = ((instr >> 12) & 0xF) as usize;

    let offset = if is_reg {
        let rm = (instr & 0xF) as usize;
        let shift_imm = (instr >> 7) & 0x1F;
        let shift_type = (instr >> 5) & 3;
        let v = em.get_r(rm, pc);
        emit_shift_imm(em, v, shift_type, shift_imm, false).0
    } else {
        em.fb.ins().iconst(types::I32, i64::from(instr & 0xFFF))
    };

    let base = em.get_r(rn, pc);
    let wb_addr =
        if is_up { em.fb.ins().iadd(base, offset) } else { em.fb.ins().isub(base, offset) };
    let addr = if is_pre { wb_addr } else { base };
    let do_wb = (!is_pre || is_wb) && rn < 15;
    let wb = if do_wb { Some((rn, wb_addr)) } else { None };

    if is_load {
        let width = if is_byte { MemWidth::U8 } else { MemWidth::U32 };
        let rd_opt = if rd < 15 { Some(rd) } else { None };
        let loaded = em.emit_load_into(pc, addr, width, true, wb, rd_opt);
        if rd == 15 {
            if is_byte {
                // LDRB PC is unpredictable; ignore write to PC as interpreter does via r[15] = val.
                em.emit_jump_to_helper(loaded, false);
            } else {
                let target =
                    if em.cfg.is_arm9 { loaded } else { em.fb.ins().band_imm(loaded, !1i64) };
                em.emit_jump_to_helper(target, false);
            }
            return true;
        }
    } else {
        let mut store_val = em.get_r(rd, pc);
        if rd == 15 && !is_byte {
            store_val = em.fb.ins().iadd_imm(store_val, 4);
        }
        let width = if is_byte { MemWidth::U8 } else { MemWidth::U32 };
        em.emit_store(pc, addr, store_val, width, wb);
    }
    false
}

fn emit_arm_hd_ldrstr(em: &mut BlockEmitter<'_, '_>, pc: u32, instr: u32, op: u8) -> bool {
    let is_pre = (instr & (1 << 24)) != 0;
    let is_up = (instr & (1 << 23)) != 0;
    let is_imm = (instr & (1 << 22)) != 0;
    let is_wb = (instr & (1 << 21)) != 0;
    let is_load = (instr & (1 << 20)) != 0;
    let rn = ((instr >> 16) & 0xF) as usize;
    let rd = ((instr >> 12) & 0xF) as usize;

    if (!is_load && op >= 2) || rd == 15 {
        // LDRD / STRD or unusual rd==15 -> fallback
        em.emit_interp_fallback(pc, instr, false);
        return false;
    }

    let offset = if is_imm {
        let imm = (instr & 0xF) | ((instr >> 4) & 0xF0);
        em.fb.ins().iconst(types::I32, i64::from(imm))
    } else {
        em.get_r((instr & 0xF) as usize, pc)
    };
    let base = em.get_r(rn, pc);
    let wb_addr =
        if is_up { em.fb.ins().iadd(base, offset) } else { em.fb.ins().isub(base, offset) };
    let addr = if is_pre { wb_addr } else { base };
    let wb = if (!is_pre || is_wb) && rn < 15 { Some((rn, wb_addr)) } else { None };

    match (is_load, op) {
        (false, 1) => {
            let v = em.get_r(rd, pc);
            em.emit_store(pc, addr, v, MemWidth::U16, wb);
        }
        (true, 1) => {
            em.emit_load_into(pc, addr, MemWidth::U16, false, wb, Some(rd));
        }
        (true, 2) => {
            em.emit_load_into(pc, addr, MemWidth::S8, false, wb, Some(rd));
        }
        (true, 3) => {
            em.emit_load_into(pc, addr, MemWidth::S16, false, wb, Some(rd));
        }
        _ => {
            em.emit_interp_fallback(pc, instr, false);
        }
    }
    false
}
