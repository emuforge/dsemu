//! Thumb (16-bit) basic-block scanner and Cranelift IR translator for ARM946E-S and ARM7TDMI.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{InstBuilder, types};

use crate::emit::{BlockConfig, BlockEmitter, MemWidth};

/// Maximum number of Thumb instructions compiled into a single basic block.
pub(crate) const MAX_THUMB_BLOCK_INSNS: usize = 64;

/// Result of pre-scanning a raw Thumb instruction slice before IR emission.
pub(crate) struct ThumbBlockScan {
    pub insns: Vec<u16>,
    pub used_r: u16,
    pub used_cpsr: bool,
    pub has_self_loop: bool,
}

/// Scans a Thumb basic block starting at `cfg.start_pc` without crossing a 1 KB page boundary.
pub(crate) fn scan_thumb_block(
    cfg: &BlockConfig,
    mut fetch: impl FnMut(u32) -> u16,
) -> ThumbBlockScan {
    let page_base = cfg.start_pc & !0x3FF;
    let mut insns = Vec::with_capacity(16);
    let mut has_self_loop = false;
    let mut used_r: u16 = 0;
    let mut used_cpsr = false;

    for i in 0..MAX_THUMB_BLOCK_INSNS {
        let pc = cfg.start_pc.wrapping_add((i as u32) * 2);
        if (pc & !0x3FF) != page_base {
            break;
        }
        let instr = fetch(pc);
        insns.push(instr);

        let top5 = instr >> 11;
        // Self-loop detection on B or B<cond>.
        if top5 == 28 {
            let offset = (((u32::from(instr) & 0x7FF) << 21) as i32) >> 20;
            let target = cfg.pf(pc).wrapping_add(offset as u32);
            if target == cfg.start_pc {
                has_self_loop = true;
            }
        } else if (top5 & 0x1E) == 26 && ((instr >> 8) & 0xF) < 14 {
            let offset = ((u32::from(instr) << 24) as i32) >> 23;
            let target = cfg.pf(pc).wrapping_add(offset as u32);
            if target == cfg.start_pc {
                has_self_loop = true;
            }
        }

        let (r_mask, touches_cpsr, terminates) = classify_thumb(instr, cfg.is_arm9);
        used_r |= r_mask;
        used_cpsr |= touches_cpsr;

        if terminates {
            break;
        }
    }

    ThumbBlockScan { insns, used_r: used_r & 0x7FFF, used_cpsr, has_self_loop }
}

#[inline]
const fn reg_bit(r: usize) -> u16 {
    if r < 15 { 1u16 << r } else { 0 }
}

/// Returns `(used_r_mask, uses_cpsr, terminates_block)` for one Thumb instruction.
fn classify_thumb(instr: u16, is_arm9: bool) -> (u16, bool, bool) {
    let i = u32::from(instr);
    match i >> 11 {
        // Shift by immediate (LSL / LSR / ASR)
        0..=2 => (reg_bit((i & 7) as usize) | reg_bit(((i >> 3) & 7) as usize), true, false),
        // ADD / SUB reg or 3-bit imm
        3 => {
            let rd = (i & 7) as usize;
            let rs = ((i >> 3) & 7) as usize;
            let rn = ((i >> 6) & 7) as usize;
            let mut m = reg_bit(rd) | reg_bit(rs);
            if (i & (1 << 10)) == 0 {
                m |= reg_bit(rn);
            }
            (m, true, false)
        }
        // MOV / CMP / ADD / SUB 8-bit imm
        4..=7 => (reg_bit(((i >> 8) & 7) as usize), true, false),
        // ALU ops / Hi-reg / BX / BLX / PC-rel LDR
        8 => {
            if (i & 0x0400) == 0 {
                // ALU reg-reg
                (reg_bit((i & 7) as usize) | reg_bit(((i >> 3) & 7) as usize), true, false)
            } else {
                // Hi-reg ops / BX / BLX
                let op = (i >> 8) & 3;
                let rd = ((i & 7) | ((i >> 4) & 8)) as usize;
                let rs = ((i >> 3) & 0xF) as usize;
                match op {
                    0 => (reg_bit(rd) | reg_bit(rs), false, rd == 15),
                    1 => (reg_bit(rd) | reg_bit(rs), true, false),
                    2 => (reg_bit(rd) | reg_bit(rs), false, rd == 15),
                    _ => {
                        let is_blx = (i & (1 << 7)) != 0;
                        let m = reg_bit(rs) | if is_blx && is_arm9 { 1 << 14 } else { 0 };
                        (m, true, !is_blx || is_arm9)
                    }
                }
            }
        }
        // PC-relative LDR
        9 => (reg_bit(((i >> 8) & 7) as usize), false, false),
        // Register-offset load/store (word/byte/halfword/signed)
        10 | 11 => (
            reg_bit((i & 7) as usize)
                | reg_bit(((i >> 3) & 7) as usize)
                | reg_bit(((i >> 6) & 7) as usize),
            false,
            false,
        ),
        // Immediate-offset load/store (word/byte/halfword)
        12..=17 => (reg_bit((i & 7) as usize) | reg_bit(((i >> 3) & 7) as usize), false, false),
        // SP-relative STR / LDR
        18 | 19 => (reg_bit(((i >> 8) & 7) as usize) | (1 << 13), false, false),
        // ADD Rd, PC/SP, #imm
        20 => (reg_bit(((i >> 8) & 7) as usize), false, false),
        21 => (reg_bit(((i >> 8) & 7) as usize) | (1 << 13), false, false),
        // ADD/SUB SP, PUSH, POP
        22 | 23 => {
            if (i & 0x0F00) == 0x0000 {
                (1 << 13, false, false)
            } else {
                // PUSH / POP / BKPT -> fallback
                let is_pop_pc = (i & 0x0F00) == 0x0D00;
                let is_bkpt = (i & 0x0F00) == 0x0E00;
                (0x7FFF, true, is_pop_pc || is_bkpt)
            }
        }
        // STMIA / LDMIA -> fallback
        24 | 25 => (0x7FFF, false, false),
        // B<cond> / SWI
        26 | 27 => {
            let cond = (i >> 8) & 0xF;
            if cond < 14 {
                (0, true, false)
            } else {
                // Undefined (14) or SWI (15)
                (0x7FFF, true, true)
            }
        }
        // Unconditional B
        28 => (0, false, true),
        // BLX suffix (ARM9) / undefined
        29 => (1 << 14, true, true),
        // BL prefix
        30 => (1 << 14, false, false),
        // BL suffix
        _ => (1 << 14, true, true),
    }
}

/// Emits Cranelift IR for an entire pre-scanned Thumb basic block.
pub(crate) fn emit_thumb_block(em: &mut BlockEmitter<'_, '_>, scan: &ThumbBlockScan) {
    let mut terminated = false;
    let mut last_pc = em.cfg.start_pc;

    for (idx, &raw) in scan.insns.iter().enumerate() {
        let pc = em.cfg.start_pc.wrapping_add((idx as u32) * 2);
        last_pc = pc;
        let i = u32::from(raw);

        if emit_thumb_insn(em, pc, i) {
            terminated = true;
            break;
        }
    }

    if !terminated {
        let next_r15 = em.cfg.pf(last_pc);
        em.exit_with_r15(next_r15);
    }
}

/// Emits one Thumb instruction. Returns `true` if it terminated the current IR block.
fn emit_thumb_insn(em: &mut BlockEmitter<'_, '_>, pc: u32, i: u32) -> bool {
    match i >> 11 {
        // Format 1: LSL / LSR / ASR immediate
        0 => {
            let rd = (i & 7) as usize;
            let rs = ((i >> 3) & 7) as usize;
            let s = (i >> 6) & 0x1F;
            let val = em.get_r(rs, pc);
            if s == 0 {
                em.set_r(rd, val);
                em.set_nz(val);
            } else {
                let c_t = em.fb.ins().ushr_imm(val, i64::from(32 - s));
                let c = em.fb.ins().band_imm(c_t, 1);
                let res = em.fb.ins().ishl_imm(val, i64::from(s));
                em.set_r(rd, res);
                em.set_nzc(res, c);
            }
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        1 => {
            let rd = (i & 7) as usize;
            let rs = ((i >> 3) & 7) as usize;
            let s = (i >> 6) & 0x1F;
            let val = em.get_r(rs, pc);
            if s == 0 {
                let c = em.fb.ins().ushr_imm(val, 31);
                let zero = em.fb.ins().iconst(types::I32, 0);
                em.set_r(rd, zero);
                em.set_nzc(zero, c);
            } else {
                let c_t = em.fb.ins().ushr_imm(val, i64::from(s - 1));
                let c = em.fb.ins().band_imm(c_t, 1);
                let res = em.fb.ins().ushr_imm(val, i64::from(s));
                em.set_r(rd, res);
                em.set_nzc(res, c);
            }
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        2 => {
            let rd = (i & 7) as usize;
            let rs = ((i >> 3) & 7) as usize;
            let s = (i >> 6) & 0x1F;
            let val = em.get_r(rs, pc);
            if s == 0 {
                let c = em.fb.ins().ushr_imm(val, 31);
                let res = em.fb.ins().sshr_imm(val, 31);
                em.set_r(rd, res);
                em.set_nzc(res, c);
            } else {
                let c_t = em.fb.ins().ushr_imm(val, i64::from(s - 1));
                let c = em.fb.ins().band_imm(c_t, 1);
                let res = em.fb.ins().sshr_imm(val, i64::from(s));
                em.set_r(rd, res);
                em.set_nzc(res, c);
            }
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        // Format 2: ADD / SUB reg / 3-bit imm
        3 => {
            let rd = (i & 7) as usize;
            let rs = ((i >> 3) & 7) as usize;
            let rn_or_imm = (i >> 6) & 7;
            let is_sub = (i & (1 << 9)) != 0;
            let is_imm = (i & (1 << 10)) != 0;
            let a = em.get_r(rs, pc);
            let b = if is_imm {
                em.fb.ins().iconst(types::I32, i64::from(rn_or_imm))
            } else {
                em.get_r(rn_or_imm as usize, pc)
            };
            let res = if is_sub { em.emit_sub(a, b, true) } else { em.emit_add(a, b, true) };
            em.set_r(rd, res);
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        // Format 3: MOV / CMP / ADD / SUB 8-bit imm
        4 => {
            let rd = ((i >> 8) & 7) as usize;
            let imm = em.fb.ins().iconst(types::I32, i64::from(i & 0xFF));
            em.set_r(rd, imm);
            em.set_nz(imm);
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        5 => {
            let rd = ((i >> 8) & 7) as usize;
            let a = em.get_r(rd, pc);
            let b = em.fb.ins().iconst(types::I32, i64::from(i & 0xFF));
            let _ = em.emit_sub(a, b, true);
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        6 => {
            let rd = ((i >> 8) & 7) as usize;
            let a = em.get_r(rd, pc);
            let b = em.fb.ins().iconst(types::I32, i64::from(i & 0xFF));
            let res = em.emit_add(a, b, true);
            em.set_r(rd, res);
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        7 => {
            let rd = ((i >> 8) & 7) as usize;
            let a = em.get_r(rd, pc);
            let b = em.fb.ins().iconst(types::I32, i64::from(i & 0xFF));
            let res = em.emit_sub(a, b, true);
            em.set_r(rd, res);
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        // Format 4 & 5: ALU ops / Hi-reg / BX / BLX
        8 => {
            if (i & 0x0400) == 0 {
                emit_thumb_alu(em, pc, i);
                false
            } else {
                let op = (i >> 8) & 3;
                let rd = ((i & 7) | ((i >> 4) & 8)) as usize;
                let rs = ((i >> 3) & 0xF) as usize;
                match op {
                    0 => {
                        // ADD Rd, Rs
                        let a = em.get_r(rd, pc);
                        let b = em.get_r(rs, pc);
                        let res = em.fb.ins().iadd(a, b);
                        em.add_cycles(em.cfg.seq_cycles(pc));
                        if rd == 15 {
                            let target = em.fb.ins().bor_imm(res, 1);
                            em.emit_jump_to_helper(target, false);
                            return true;
                        }
                        em.set_r(rd, res);
                        false
                    }
                    1 => {
                        // CMP Rd, Rs
                        let a = em.get_r(rd, pc);
                        let b = em.get_r(rs, pc);
                        let _ = em.emit_sub(a, b, true);
                        em.add_cycles(em.cfg.seq_cycles(pc));
                        false
                    }
                    2 => {
                        // MOV Rd, Rs
                        let val = em.get_r(rs, pc);
                        em.add_cycles(em.cfg.seq_cycles(pc));
                        if rd == 15 {
                            let target = em.fb.ins().bor_imm(val, 1);
                            em.emit_jump_to_helper(target, false);
                            return true;
                        }
                        em.set_r(rd, val);
                        false
                    }
                    _ => {
                        // BX Rs / BLX Rs
                        let is_blx = (i & (1 << 7)) != 0;
                        if is_blx {
                            if !em.cfg.is_arm9 {
                                // On ARM7, BLX reg is a no-op (matches `branch::t_blx_reg`).
                                return false;
                            }
                            let target = em.get_r(rs, pc);
                            let lr = em
                                .fb
                                .ins()
                                .iconst(types::I32, i64::from(em.cfg.pf(pc).wrapping_sub(1)));
                            em.set_r(14, lr);
                            em.emit_jump_to_helper(target, false);
                            true
                        } else {
                            let target = em.get_r(rs, pc);
                            em.emit_jump_to_helper(target, false);
                            true
                        }
                    }
                }
            }
        }
        // Format 6: PC-relative LDR Rd, [PC, #imm*4]
        9 => {
            let rd = ((i >> 8) & 7) as usize;
            let addr_const = (em.cfg.pf(pc) & !2).wrapping_add((i & 0xFF) << 2);
            let addr = em.fb.ins().iconst(types::I32, i64::from(addr_const));
            em.emit_load_into(pc, addr, MemWidth::U32, true, None, Some(rd));
            false
        }
        // Format 7 & 8: Register-offset load/store
        10 | 11 => {
            let rd = (i & 7) as usize;
            let rb = ((i >> 3) & 7) as usize;
            let ro = ((i >> 6) & 7) as usize;
            let base = em.get_r(rb, pc);
            let off = em.get_r(ro, pc);
            let addr = em.fb.ins().iadd(base, off);
            match (i >> 9) & 7 {
                0 => {
                    let v = em.get_r(rd, pc);
                    em.emit_store(pc, addr, v, MemWidth::U32, None);
                }
                1 => {
                    let v = em.get_r(rd, pc);
                    em.emit_store(pc, addr, v, MemWidth::U16, None);
                }
                2 => {
                    let v = em.get_r(rd, pc);
                    em.emit_store(pc, addr, v, MemWidth::U8, None);
                }
                3 => {
                    em.emit_load_into(pc, addr, MemWidth::S8, false, None, Some(rd));
                }
                4 => {
                    em.emit_load_into(pc, addr, MemWidth::U32, true, None, Some(rd));
                }
                5 => {
                    em.emit_load_into(pc, addr, MemWidth::U16, false, None, Some(rd));
                }
                6 => {
                    em.emit_load_into(pc, addr, MemWidth::U8, false, None, Some(rd));
                }
                _ => {
                    em.emit_load_into(pc, addr, MemWidth::S16, false, None, Some(rd));
                }
            }
            false
        }
        // Format 9: Immediate-offset word / byte load/store
        12 => {
            let rd = (i & 7) as usize;
            let rb = ((i >> 3) & 7) as usize;
            let off = ((i >> 6) & 0x1F) << 2;
            let base = em.get_r(rb, pc);
            let addr = em.fb.ins().iadd_imm(base, i64::from(off));
            let v = em.get_r(rd, pc);
            em.emit_store(pc, addr, v, MemWidth::U32, None);
            false
        }
        13 => {
            let rd = (i & 7) as usize;
            let rb = ((i >> 3) & 7) as usize;
            let off = ((i >> 6) & 0x1F) << 2;
            let base = em.get_r(rb, pc);
            let addr = em.fb.ins().iadd_imm(base, i64::from(off));
            em.emit_load_into(pc, addr, MemWidth::U32, true, None, Some(rd));
            false
        }
        14 => {
            let rd = (i & 7) as usize;
            let rb = ((i >> 3) & 7) as usize;
            let off = (i >> 6) & 0x1F;
            let base = em.get_r(rb, pc);
            let addr = em.fb.ins().iadd_imm(base, i64::from(off));
            let v = em.get_r(rd, pc);
            em.emit_store(pc, addr, v, MemWidth::U8, None);
            false
        }
        15 => {
            let rd = (i & 7) as usize;
            let rb = ((i >> 3) & 7) as usize;
            let off = (i >> 6) & 0x1F;
            let base = em.get_r(rb, pc);
            let addr = em.fb.ins().iadd_imm(base, i64::from(off));
            em.emit_load_into(pc, addr, MemWidth::U8, false, None, Some(rd));
            false
        }
        // Format 10: Immediate-offset halfword load/store
        16 => {
            let rd = (i & 7) as usize;
            let rb = ((i >> 3) & 7) as usize;
            let off = ((i >> 6) & 0x1F) << 1;
            let base = em.get_r(rb, pc);
            let addr = em.fb.ins().iadd_imm(base, i64::from(off));
            let v = em.get_r(rd, pc);
            em.emit_store(pc, addr, v, MemWidth::U16, None);
            false
        }
        17 => {
            let rd = (i & 7) as usize;
            let rb = ((i >> 3) & 7) as usize;
            let off = ((i >> 6) & 0x1F) << 1;
            let base = em.get_r(rb, pc);
            let addr = em.fb.ins().iadd_imm(base, i64::from(off));
            em.emit_load_into(pc, addr, MemWidth::U16, false, None, Some(rd));
            false
        }
        // Format 11: SP-relative STR / LDR
        18 => {
            let rd = ((i >> 8) & 7) as usize;
            let off = (i & 0xFF) << 2;
            let sp = em.get_r(13, pc);
            let addr = em.fb.ins().iadd_imm(sp, i64::from(off));
            let v = em.get_r(rd, pc);
            em.emit_store(pc, addr, v, MemWidth::U32, None);
            false
        }
        19 => {
            let rd = ((i >> 8) & 7) as usize;
            let off = (i & 0xFF) << 2;
            let sp = em.get_r(13, pc);
            let addr = em.fb.ins().iadd_imm(sp, i64::from(off));
            em.emit_load_into(pc, addr, MemWidth::U32, true, None, Some(rd));
            false
        }
        // Format 12: ADD Rd, PC/SP, #imm*4
        20 => {
            let rd = ((i >> 8) & 7) as usize;
            let val = (em.cfg.pf(pc) & !2).wrapping_add((i & 0xFF) << 2);
            let v = em.fb.ins().iconst(types::I32, i64::from(val));
            em.set_r(rd, v);
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        21 => {
            let rd = ((i >> 8) & 7) as usize;
            let off = (i & 0xFF) << 2;
            let sp = em.get_r(13, pc);
            let v = em.fb.ins().iadd_imm(sp, i64::from(off));
            em.set_r(rd, v);
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        // Format 13 & 14: ADD/SUB SP, PUSH, POP
        22 | 23 => {
            if (i & 0x0F00) == 0x0000 {
                let off = ((i & 0x7F) << 2) as i64;
                let sp = em.get_r(13, pc);
                let next = if (i & (1 << 7)) != 0 {
                    em.fb.ins().iadd_imm(sp, -off)
                } else {
                    em.fb.ins().iadd_imm(sp, off)
                };
                em.set_r(13, next);
                em.add_cycles(em.cfg.seq_cycles(pc));
                false
            } else {
                let is_pop_pc = (i & 0x0F00) == 0x0D00;
                let is_bkpt = (i & 0x0F00) == 0x0E00;
                let term = is_pop_pc || is_bkpt;
                em.emit_interp_fallback(pc, i, term);
                term
            }
        }
        // Format 15: STMIA / LDMIA -> fallback
        24 | 25 => {
            em.emit_interp_fallback(pc, i, false);
            false
        }
        // Format 16 & 17: B<cond> / SWI
        26 | 27 => {
            let cond = (i >> 8) & 0xF;
            if cond < 14 {
                let offset = ((i << 24) as i32) >> 23;
                let target = em.cfg.pf(pc).wrapping_add(offset as u32);
                let taken_val = em.emit_cond(cond);
                let taken_blk = em.fb.create_block();
                let not_taken_blk = em.fb.create_block();
                em.fb.ins().brif(taken_val, taken_blk, &[], not_taken_blk, &[]);
                em.fb.seal_block(taken_blk);
                em.fb.seal_block(not_taken_blk);

                em.fb.switch_to_block(taken_blk);
                em.emit_direct_branch(target, true);

                em.fb.switch_to_block(not_taken_blk);
                em.add_cycles(em.cfg.seq_cycles(pc));
                false
            } else {
                em.emit_interp_fallback(pc, i, true);
                true
            }
        }
        // Format 18: Unconditional B
        28 => {
            let offset = (((i & 0x7FF) << 21) as i32) >> 20;
            let target = em.cfg.pf(pc).wrapping_add(offset as u32);
            em.emit_direct_branch(target, true);
            true
        }
        // Format 19: BL prefix
        30 => {
            let offset = (((i & 0x7FF) << 21) as i32) >> 9;
            let val = em.cfg.pf(pc).wrapping_add(offset as u32);
            let v = em.fb.ins().iconst(types::I32, i64::from(val));
            em.set_r(14, v);
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        // Format 19: BLX suffix (29) / BL suffix (31)
        29 | 31 => {
            let is_bl = (i & (1 << 12)) != 0;
            if !is_bl && em.cfg.is_arm9 && (i & 1) != 0 {
                // Undefined BLX with odd offset -> delegate to interpreter `t_unk`.
                em.emit_interp_fallback(pc, i, true);
                return true;
            }
            let off = (i & 0x7FF) << 1;
            let lr_in = em.get_r(14, pc);
            let raw_target = em.fb.ins().iadd_imm(lr_in, i64::from(off));
            let target = if !em.cfg.is_arm9 || is_bl {
                em.fb.ins().bor_imm(raw_target, 1)
            } else {
                em.fb.ins().band_imm(raw_target, !1i64)
            };
            let new_lr = em.cfg.pf(pc).wrapping_sub(2) | 1;
            let new_lr_val = em.fb.ins().iconst(types::I32, i64::from(new_lr));
            em.set_r(14, new_lr_val);
            em.emit_jump_to_helper(target, false);
            true
        }
        _ => {
            em.emit_interp_fallback(pc, i, true);
            true
        }
    }
}

fn emit_thumb_alu(em: &mut BlockEmitter<'_, '_>, pc: u32, i: u32) {
    let op = (i >> 6) & 0xF;
    let rd = (i & 7) as usize;
    let rs = ((i >> 3) & 7) as usize;
    let a = em.get_r(rd, pc);
    let b = em.get_r(rs, pc);

    match op {
        0 => {
            // AND
            let r = em.fb.ins().band(a, b);
            em.set_r(rd, r);
            em.set_nz(r);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        1 => {
            // EOR
            let r = em.fb.ins().bxor(a, b);
            em.set_r(rd, r);
            em.set_nz(r);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        2..=4 | 7 => {
            // LSL / LSR / ASR / ROR by register -> delegate or emit inline
            let sh = em.fb.ins().band_imm(b, 0xFF);
            let old_c = {
                let cpsr = em.get_cpsr();
                let s = em.fb.ins().ushr_imm(cpsr, 29);
                em.fb.ins().band_imm(s, 1)
            };
            let merge = em.fb.create_block();
            em.fb.append_block_param(merge, types::I32);
            em.fb.append_block_param(merge, types::I32);
            let is_z = em.fb.ins().icmp_imm(IntCC::Equal, sh, 0);
            let nz = em.fb.create_block();
            em.fb.ins().brif(is_z, merge, &[a.into(), old_c.into()], nz, &[]);
            em.fb.seal_block(nz);
            em.fb.switch_to_block(nz);

            match op {
                2 => {
                    let lt32 = em.fb.ins().icmp_imm(IntCC::UnsignedLessThan, sh, 32);
                    let small = em.fb.create_block();
                    let big = em.fb.create_block();
                    em.fb.ins().brif(lt32, small, &[], big, &[]);
                    em.fb.seal_block(small);
                    em.fb.seal_block(big);

                    em.fb.switch_to_block(small);
                    let res = em.fb.ins().ishl(a, sh);
                    let c32 = em.fb.ins().iconst(types::I32, 32);
                    let inv = em.fb.ins().isub(c32, sh);
                    let t = em.fb.ins().ushr(a, inv);
                    let c = em.fb.ins().band_imm(t, 1);
                    em.fb.ins().jump(merge, &[res.into(), c.into()]);

                    em.fb.switch_to_block(big);
                    let zero = em.fb.ins().iconst(types::I32, 0);
                    let eq32 = em.fb.ins().icmp_imm(IntCC::Equal, sh, 32);
                    let eq32_i = em.fb.ins().uextend(types::I32, eq32);
                    let b0 = em.fb.ins().band_imm(a, 1);
                    let c = em.fb.ins().band(eq32_i, b0);
                    em.fb.ins().jump(merge, &[zero.into(), c.into()]);
                }
                3 => {
                    let lt32 = em.fb.ins().icmp_imm(IntCC::UnsignedLessThan, sh, 32);
                    let small = em.fb.create_block();
                    let big = em.fb.create_block();
                    em.fb.ins().brif(lt32, small, &[], big, &[]);
                    em.fb.seal_block(small);
                    em.fb.seal_block(big);

                    em.fb.switch_to_block(small);
                    let res = em.fb.ins().ushr(a, sh);
                    let sm1 = em.fb.ins().iadd_imm(sh, -1);
                    let t = em.fb.ins().ushr(a, sm1);
                    let c = em.fb.ins().band_imm(t, 1);
                    em.fb.ins().jump(merge, &[res.into(), c.into()]);

                    em.fb.switch_to_block(big);
                    let zero = em.fb.ins().iconst(types::I32, 0);
                    let eq32 = em.fb.ins().icmp_imm(IntCC::Equal, sh, 32);
                    let eq32_i = em.fb.ins().uextend(types::I32, eq32);
                    let b31 = em.fb.ins().ushr_imm(a, 31);
                    let c = em.fb.ins().band(eq32_i, b31);
                    em.fb.ins().jump(merge, &[zero.into(), c.into()]);
                }
                4 => {
                    let lt32 = em.fb.ins().icmp_imm(IntCC::UnsignedLessThan, sh, 32);
                    let small = em.fb.create_block();
                    let big = em.fb.create_block();
                    em.fb.ins().brif(lt32, small, &[], big, &[]);
                    em.fb.seal_block(small);
                    em.fb.seal_block(big);

                    em.fb.switch_to_block(small);
                    let res = em.fb.ins().sshr(a, sh);
                    let sm1 = em.fb.ins().iadd_imm(sh, -1);
                    let t = em.fb.ins().ushr(a, sm1);
                    let c = em.fb.ins().band_imm(t, 1);
                    em.fb.ins().jump(merge, &[res.into(), c.into()]);

                    em.fb.switch_to_block(big);
                    let sign = em.fb.ins().sshr_imm(a, 31);
                    let c = em.fb.ins().ushr_imm(a, 31);
                    em.fb.ins().jump(merge, &[sign.into(), c.into()]);
                }
                _ => {
                    // ROR
                    let sh5 = em.fb.ins().band_imm(sh, 31);
                    let res = em.fb.ins().rotr(a, sh5);
                    let c = em.fb.ins().ushr_imm(res, 31);
                    em.fb.ins().jump(merge, &[res.into(), c.into()]);
                }
            }
            em.fb.seal_block(merge);
            em.fb.switch_to_block(merge);
            let res = em.fb.block_params(merge)[0];
            let carry = em.fb.block_params(merge)[1];
            em.set_r(rd, res);
            em.set_nzc(res, carry);
            em.add_cycles(em.cfg.ci_cycles(pc, 1));
        }
        5 => {
            // ADC
            let r = em.emit_adc(a, b, true);
            em.set_r(rd, r);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        6 => {
            // SBC
            let r = em.emit_sbc(a, b, true);
            em.set_r(rd, r);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        8 => {
            // TST
            let r = em.fb.ins().band(a, b);
            em.set_nz(r);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        9 => {
            // NEG (0 - b)
            let zero = em.fb.ins().iconst(types::I32, 0);
            let r = em.emit_sub(zero, b, true);
            em.set_r(rd, r);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        10 => {
            // CMP
            let _ = em.emit_sub(a, b, true);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        11 => {
            // CMN
            let _ = em.emit_add(a, b, true);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        12 => {
            // ORR
            let r = em.fb.ins().bor(a, b);
            em.set_r(rd, r);
            em.set_nz(r);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        13 => {
            // MUL
            if em.cfg.is_arm9 {
                let r = em.fb.ins().imul(a, b);
                em.set_r(rd, r);
                em.set_nz(r);
                em.add_cycles(em.cfg.ci_cycles(pc, 3));
            } else {
                em.emit_interp_fallback(pc, i, false);
            }
        }
        14 => {
            // BIC
            let nb = em.fb.ins().bnot(b);
            let r = em.fb.ins().band(a, nb);
            em.set_r(rd, r);
            em.set_nz(r);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        _ => {
            // MVN
            let r = em.fb.ins().bnot(b);
            em.set_r(rd, r);
            em.set_nz(r);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
    }
}
