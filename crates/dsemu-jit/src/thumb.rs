//! Thumb (16-bit) local-CFG scanner and Cranelift IR translator for ARM946E-S and ARM7TDMI.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{InstBuilder, types};

use crate::emit::{BlockConfig, BlockEmitter, MemWidth};

/// Maximum total Thumb instructions compiled into one local CFG unit.
pub(crate) const MAX_THUMB_CFG_INSNS: usize = 24;
/// Maximum distinct basic blocks compiled into one local CFG unit.
pub(crate) const MAX_THUMB_CFG_BLOCKS: usize = 3;

/// One straight-line basic block inside a scanned Thumb local CFG.
pub(crate) struct ThumbSubBlock {
    pub start_pc: u32,
    pub insns: Vec<u16>,
    pub fallthrough_pc: Option<u32>,
}

/// Result of pre-scanning a local Thumb CFG inside one 1 KB page before IR emission.
pub(crate) struct ThumbBlockScan {
    pub blocks: Vec<ThumbSubBlock>,
    pub leader_pcs: Vec<u32>,
    pub may_touch_io: bool,
    pub is_idle_loop: bool,
}

/// Scans a local Thumb CFG starting at `cfg.start_pc` strictly inside its 1 KB page.
pub(crate) fn scan_thumb_block(
    cfg: &BlockConfig,
    mut fetch: impl FnMut(u32) -> u16,
) -> ThumbBlockScan {
    let page_base = cfg.start_pc & !0x3FF;
    let mut visited: BTreeMap<u32, u16> = BTreeMap::new();
    let mut leaders: BTreeSet<u32> = BTreeSet::new();
    let mut worklist: VecDeque<u32> = VecDeque::new();
    let mut may_touch_io = false;

    leaders.insert(cfg.start_pc);
    worklist.push_back(cfg.start_pc);

    while let Some(bstart) = worklist.pop_front() {
        let mut pc = bstart;
        while visited.len() < MAX_THUMB_CFG_INSNS && (pc & !0x3FF) == page_base {
            if visited.contains_key(&pc) {
                break;
            }
            let instr = fetch(pc);
            visited.insert(pc, instr);

            let (_, _, terminates, io_hint) = classify_thumb(instr, cfg.is_arm9);
            may_touch_io |= io_hint;

            let top5 = instr >> 11;
            let branch_target = if top5 == 28 {
                let offset = (((u32::from(instr) & 0x7FF) << 21) as i32) >> 20;
                Some(cfg.pf(pc).wrapping_add(offset as u32) & !1)
            } else if (top5 & 0x1E) == 26 && ((instr >> 8) & 0xF) < 14 {
                let offset = ((u32::from(instr) << 24) as i32) >> 23;
                Some(cfg.pf(pc).wrapping_add(offset as u32) & !1)
            } else {
                None
            };

            if let Some(target) = branch_target
                && (target & !0x3FF) == page_base
                && (leaders.contains(&target) || leaders.len() < MAX_THUMB_CFG_BLOCKS)
                && leaders.insert(target)
            {
                worklist.push_back(target);
            }

            if terminates {
                break;
            }
            let next_pc = pc.wrapping_add(2);
            if leaders.contains(&next_pc) {
                break;
            }
            pc = next_pc;
        }
    }

    let leader_pcs: Vec<u32> =
        leaders.iter().copied().filter(|pc| visited.contains_key(pc)).collect();
    let leader_set: BTreeSet<u32> = leader_pcs.iter().copied().collect();
    let mut blocks = Vec::with_capacity(leader_pcs.len());

    for &lpc in &leader_pcs {
        let mut insns = Vec::new();
        let mut pc = lpc;
        let mut fallthrough_pc = None;
        while let Some(&instr) = visited.get(&pc) {
            insns.push(instr);
            let (_, _, terminates, _) = classify_thumb(instr, cfg.is_arm9);
            let next_pc = pc.wrapping_add(2);
            if terminates {
                break;
            }
            if leader_set.contains(&next_pc) {
                fallthrough_pc = Some(next_pc);
                break;
            }
            if !visited.contains_key(&next_pc) {
                break;
            }
            pc = next_pc;
        }
        blocks.push(ThumbSubBlock { start_pc: lpc, insns, fallthrough_pc });
    }

    let is_idle_loop = blocks.len() == 1 && detect_thumb_idle_loop(cfg, &blocks[0]);
    ThumbBlockScan { blocks, leader_pcs, may_touch_io, is_idle_loop }
}

/// Detects a pure read-only Thumb self-loop with no loop-carried register mutation (melonDS ARMJIT design).
fn detect_thumb_idle_loop(cfg: &BlockConfig, sub: &ThumbSubBlock) -> bool {
    let n = sub.insns.len();
    if n == 0 || n > 8 || sub.start_pc != cfg.start_pc {
        return false;
    }
    let last_pc = sub.start_pc.wrapping_add(((n - 1) as u32) * 2);
    let last = u32::from(sub.insns[n - 1]);
    let last_top5 = last >> 11;
    let (target, is_cond) = if last_top5 == 28 {
        let offset = (((last & 0x7FF) << 21) as i32) >> 20;
        (cfg.pf(last_pc).wrapping_add(offset as u32) & !1, false)
    } else if (last_top5 & 0x1E) == 26 && ((last >> 8) & 0xF) < 14 {
        let offset = ((last << 24) as i32) >> 23;
        (cfg.pf(last_pc).wrapping_add(offset as u32) & !1, true)
    } else {
        return false;
    };
    if target != cfg.start_pc {
        return false;
    }
    if n == 1 {
        return !is_cond;
    }

    let mut ops = Vec::with_capacity(n - 1);
    let mut written_all = 0u16;
    let mut writes_cpsr = false;

    for &raw in &sub.insns[..n - 1] {
        let i = u32::from(raw);
        match i >> 11 {
            0..=2 => {
                let rd = (i & 7) as usize;
                let rs = ((i >> 3) & 7) as usize;
                writes_cpsr = true;
                written_all |= reg_bit(rd);
                ops.push((reg_bit(rs), reg_bit(rd)));
            }
            3 => {
                let rd = (i & 7) as usize;
                let rs = ((i >> 3) & 7) as usize;
                let rn = ((i >> 6) & 7) as usize;
                let is_imm = (i & (1 << 10)) != 0;
                writes_cpsr = true;
                written_all |= reg_bit(rd);
                ops.push((reg_bit(rs) | if is_imm { 0 } else { reg_bit(rn) }, reg_bit(rd)));
            }
            4 => {
                let rd = ((i >> 8) & 7) as usize;
                writes_cpsr = true;
                written_all |= reg_bit(rd);
                ops.push((0, reg_bit(rd)));
            }
            5 => {
                let rd = ((i >> 8) & 7) as usize;
                writes_cpsr = true;
                ops.push((reg_bit(rd), 0));
            }
            6 | 7 => {
                let rd = ((i >> 8) & 7) as usize;
                writes_cpsr = true;
                written_all |= reg_bit(rd);
                ops.push((reg_bit(rd), reg_bit(rd)));
            }
            8 => {
                if (i & 0x0400) == 0 {
                    let op = (i >> 6) & 0xF;
                    let rd = (i & 7) as usize;
                    let rs = ((i >> 3) & 7) as usize;
                    match op {
                        0 | 1 | 12 | 14 => {
                            writes_cpsr = true;
                            written_all |= reg_bit(rd);
                            ops.push((reg_bit(rd) | reg_bit(rs), reg_bit(rd)));
                        }
                        8 | 10 | 11 => {
                            writes_cpsr = true;
                            ops.push((reg_bit(rd) | reg_bit(rs), 0));
                        }
                        9 | 15 => {
                            writes_cpsr = true;
                            written_all |= reg_bit(rd);
                            ops.push((reg_bit(rs), reg_bit(rd)));
                        }
                        _ => return false,
                    }
                } else {
                    let op = (i >> 8) & 3;
                    let rd = ((i & 7) | ((i >> 4) & 8)) as usize;
                    let rs = ((i >> 3) & 0xF) as usize;
                    match op {
                        1 => {
                            writes_cpsr = true;
                            ops.push((reg_bit(rd) | reg_bit(rs), 0));
                        }
                        2 if rd < 15 => {
                            written_all |= reg_bit(rd);
                            ops.push((reg_bit(rs), reg_bit(rd)));
                        }
                        _ => return false,
                    }
                }
            }
            // Format 6: PC-relative LDR
            9 => {
                let rd = ((i >> 8) & 7) as usize;
                written_all |= reg_bit(rd);
                ops.push((0, reg_bit(rd)));
            }
            // Format 7/8: register-offset loads only (op in 3..=7)
            10 | 11 => {
                if ((i >> 9) & 7) < 3 {
                    return false;
                }
                let rd = (i & 7) as usize;
                let rb = ((i >> 3) & 7) as usize;
                let ro = ((i >> 6) & 7) as usize;
                written_all |= reg_bit(rd);
                ops.push((reg_bit(rb) | reg_bit(ro), reg_bit(rd)));
            }
            // Format 9/10/11 loads (LDR/LDRB/LDRH/SP-LDR)
            13 | 15 | 17 => {
                let rd = (i & 7) as usize;
                let rb = ((i >> 3) & 7) as usize;
                written_all |= reg_bit(rd);
                ops.push((reg_bit(rb), reg_bit(rd)));
            }
            19 => {
                let rd = ((i >> 8) & 7) as usize;
                written_all |= reg_bit(rd);
                ops.push((reg_bit(13), reg_bit(rd)));
            }
            _ => return false,
        }
    }

    if is_cond && !writes_cpsr {
        return false;
    }
    let mut written_so_far = 0u16;
    for (reads, writes) in ops {
        if (reads & written_all & !written_so_far) != 0 {
            return false;
        }
        written_so_far |= writes;
    }
    true
}

#[inline]
const fn reg_bit(r: usize) -> u16 {
    if r < 15 { 1u16 << r } else { 0 }
}

/// Returns `(used_r_mask, uses_cpsr, terminates_block, may_touch_io)` for one Thumb instruction.
fn classify_thumb(instr: u16, is_arm9: bool) -> (u16, bool, bool, bool) {
    let i = u32::from(instr);
    match i >> 11 {
        0..=2 => (reg_bit((i & 7) as usize) | reg_bit(((i >> 3) & 7) as usize), true, false, false),
        3 => {
            let rd = (i & 7) as usize;
            let rs = ((i >> 3) & 7) as usize;
            let rn = ((i >> 6) & 7) as usize;
            let mut m = reg_bit(rd) | reg_bit(rs);
            if (i & (1 << 10)) == 0 {
                m |= reg_bit(rn);
            }
            (m, true, false, false)
        }
        4..=7 => (reg_bit(((i >> 8) & 7) as usize), true, false, false),
        8 => {
            if (i & 0x0400) == 0 {
                let is_mul = ((i >> 6) & 0xF) == 13;
                (
                    reg_bit((i & 7) as usize) | reg_bit(((i >> 3) & 7) as usize),
                    true,
                    false,
                    is_mul && !is_arm9,
                )
            } else {
                let op = (i >> 8) & 3;
                let rd = ((i & 7) | ((i >> 4) & 8)) as usize;
                let rs = ((i >> 3) & 0xF) as usize;
                match op {
                    0 => (reg_bit(rd) | reg_bit(rs), false, rd == 15, false),
                    1 => (reg_bit(rd) | reg_bit(rs), true, false, false),
                    2 => (reg_bit(rd) | reg_bit(rs), false, rd == 15, false),
                    _ => {
                        let is_blx = (i & (1 << 7)) != 0;
                        let m = reg_bit(rs) | if is_blx && is_arm9 { 1 << 14 } else { 0 };
                        (m, true, !is_blx || is_arm9, false)
                    }
                }
            }
        }
        9 => (reg_bit(((i >> 8) & 7) as usize), false, false, true),
        10 | 11 => (
            reg_bit((i & 7) as usize)
                | reg_bit(((i >> 3) & 7) as usize)
                | reg_bit(((i >> 6) & 7) as usize),
            false,
            false,
            true,
        ),
        12..=17 => {
            (reg_bit((i & 7) as usize) | reg_bit(((i >> 3) & 7) as usize), false, false, true)
        }
        18 | 19 => (reg_bit(((i >> 8) & 7) as usize) | (1 << 13), false, false, true),
        20 => (reg_bit(((i >> 8) & 7) as usize), false, false, false),
        21 => (reg_bit(((i >> 8) & 7) as usize) | (1 << 13), false, false, false),
        22 | 23 => {
            if (i & 0x0F00) == 0x0000 {
                (1 << 13, false, false, false)
            } else if (i & 0x0E00) == 0x0400 {
                // PUSH {rlist[, lr]}
                let m = (i & 0xFF) as u16 | (1 << 13) | if (i & 0x100) != 0 { 1 << 14 } else { 0 };
                (m, false, false, true)
            } else if (i & 0x0E00) == 0x0C00 {
                // POP {rlist[, pc]}
                let has_pc = (i & 0x100) != 0;
                let m = (i & 0xFF) as u16 | (1 << 13);
                (m, has_pc, has_pc, true)
            } else {
                let is_bkpt = (i & 0x0F00) == 0x0E00;
                (0x7FFF, true, is_bkpt, true)
            }
        }
        24 | 25 => {
            let rb = ((i >> 8) & 7) as usize;
            let m = (i & 0xFF) as u16 | reg_bit(rb);
            (m, false, false, true)
        }
        26 | 27 => {
            let cond = (i >> 8) & 0xF;
            if cond < 14 { (0, true, false, false) } else { (0x7FFF, true, true, true) }
        }
        28 => (0, false, true, false),
        29 => (1 << 14, true, true, false),
        30 => (1 << 14, false, false, false),
        _ => (1 << 14, true, true, false),
    }
}

/// Computes per-instruction live `N(8)|Z(4)|C(2)|V(1)` flags needed after each Thumb instruction
/// in a straight-line sub-block (conservatively `0x0F` at exits, branches, memory ops, and fallbacks).
fn compute_thumb_live_flags(insns: &[u16], is_arm9: bool) -> Vec<u8> {
    let mut needed = vec![0x0Fu8; insns.len()];
    let mut live: u8 = 0x0F;
    for idx in (0..insns.len()).rev() {
        needed[idx] = live;
        let i = u32::from(insns[idx]);
        match i >> 11 {
            0..=2 => {
                // LSL / LSR / ASR imm
                let s = (i >> 6) & 0x1F;
                let writes = if (i >> 11) == 0 && s == 0 { 0x0C } else { 0x0E };
                live &= !writes;
            }
            3 | 5 | 6 | 7 => {
                // ADD/SUB 3-bit imm/reg, CMP/ADD/SUB 8-bit imm -> overwrites all NZCV
                live = 0;
            }
            4 => {
                // MOV 8-bit imm -> overwrites NZ
                live &= !0x0C;
            }
            8 => {
                if (i & 0x0400) == 0 {
                    let op = (i >> 6) & 0xF;
                    match op {
                        0 | 1 | 8 | 12 | 14 | 15 => live &= !0x0C,
                        13 if is_arm9 => live &= !0x0C,
                        9..=11 => live = 0,
                        5 | 6 => live = 0x02, // ADC / SBC reads C, overwrites NZCV
                        2..=4 | 7 => live = (live & !0x0C) | 0x02, // shift by reg may preserve C when sh==0
                        _ => live = 0x0F,
                    }
                } else {
                    let op = (i >> 8) & 3;
                    let rd = ((i & 7) | ((i >> 4) & 8)) as usize;
                    match op {
                        0 | 2 if rd < 15 => {} // Hi-reg ADD / MOV: no flag reads/writes
                        1 => live = 0,         // Hi-reg CMP: overwrites NZCV
                        _ => live = 0x0F,
                    }
                }
            }
            20 | 21 | 30 => {
                // ADD Rd, PC/SP, #imm*4, or BL prefix: no flag reads/writes, no exit
            }
            22 if (i & 0x0F00) == 0 => {
                // ADD/SUB SP, #imm*4: no flag reads/writes
            }
            _ => {
                // Memory, branch, SWI, PUSH/POP: conservative barrier
                live = 0x0F;
            }
        }
    }
    needed
}

/// Emits Cranelift IR for an entire pre-scanned Thumb local CFG.
pub(crate) fn emit_thumb_block(
    em: &mut BlockEmitter<'_, '_>,
    scan: &ThumbBlockScan,
    fetch_word: &impl Fn(u32) -> u32,
) {
    for sub in &scan.blocks {
        let blk = em.leaders[&sub.start_pc];
        em.begin_leader_block(blk);
        let live_flags = compute_thumb_live_flags(&sub.insns, em.cfg.is_arm9);

        let mut terminated = false;
        let mut last_pc = sub.start_pc;
        let mut known_lr: Option<u32> = None;

        for (idx, &raw) in sub.insns.iter().enumerate() {
            let pc = sub.start_pc.wrapping_add((idx as u32) * 2);
            last_pc = pc;
            let i = u32::from(raw);

            if emit_thumb_insn(em, pc, i, live_flags[idx], &mut known_lr, fetch_word) {
                terminated = true;
                break;
            }
        }

        if !terminated {
            if let Some(ft_pc) = sub.fallthrough_pc
                && let Some(&ft_blk) = em.leaders.get(&ft_pc)
            {
                em.flush_dirty_regs();
                em.flush_cycles_to_var();
                em.clear_cache();
                em.fb.ins().jump(ft_blk, &[]);
            } else {
                let next_pc = last_pc.wrapping_add(2);
                if em.cfg.is_same_page(next_pc) {
                    em.exit_chain_const(next_pc, true);
                } else {
                    em.exit_with_r15(em.cfg.pf(last_pc));
                }
            }
        }
    }
}

/// Emits one Thumb instruction. Returns `true` if it terminated the current IR block.
fn emit_thumb_insn(
    em: &mut BlockEmitter<'_, '_>,
    pc: u32,
    i: u32,
    live_flags: u8,
    known_lr: &mut Option<u32>,
    fetch_word: &impl Fn(u32) -> u32,
) -> bool {
    let top5 = i >> 11;
    // Clear compile-time `LR` tracker on any instruction other than BL prefix (30) / BL suffix (29, 31).
    if top5 != 29 && top5 != 30 && top5 != 31 {
        *known_lr = None;
    }

    match top5 {
        // Format 1: LSL / LSR / ASR immediate
        0 => {
            let rd = (i & 7) as usize;
            let rs = ((i >> 3) & 7) as usize;
            let s = (i >> 6) & 0x1F;
            let val = em.get_r(rs, pc);
            if s == 0 {
                em.set_r(rd, val);
                if (live_flags & 0x0C) != 0 {
                    em.set_nz(val);
                }
            } else {
                let res = em.fb.ins().ishl_imm(val, i64::from(s));
                em.set_r(rd, res);
                if (live_flags & 0x02) != 0 {
                    let c_t = em.fb.ins().ushr_imm(val, i64::from(32 - s));
                    let c = em.fb.ins().band_imm(c_t, 1);
                    em.set_nzc(res, c);
                } else if (live_flags & 0x0C) != 0 {
                    em.set_nz(res);
                }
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
                let zero = em.fb.ins().iconst(types::I32, 0);
                em.set_r(rd, zero);
                if (live_flags & 0x02) != 0 {
                    let c = em.fb.ins().ushr_imm(val, 31);
                    em.set_nzc(zero, c);
                } else if (live_flags & 0x0C) != 0 {
                    em.set_nz(zero);
                }
            } else {
                let res = em.fb.ins().ushr_imm(val, i64::from(s));
                em.set_r(rd, res);
                if (live_flags & 0x02) != 0 {
                    let c_t = em.fb.ins().ushr_imm(val, i64::from(s - 1));
                    let c = em.fb.ins().band_imm(c_t, 1);
                    em.set_nzc(res, c);
                } else if (live_flags & 0x0C) != 0 {
                    em.set_nz(res);
                }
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
                let res = em.fb.ins().sshr_imm(val, 31);
                em.set_r(rd, res);
                if (live_flags & 0x02) != 0 {
                    let c = em.fb.ins().ushr_imm(val, 31);
                    em.set_nzc(res, c);
                } else if (live_flags & 0x0C) != 0 {
                    em.set_nz(res);
                }
            } else {
                let res = em.fb.ins().sshr_imm(val, i64::from(s));
                em.set_r(rd, res);
                if (live_flags & 0x02) != 0 {
                    let c_t = em.fb.ins().ushr_imm(val, i64::from(s - 1));
                    let c = em.fb.ins().band_imm(c_t, 1);
                    em.set_nzc(res, c);
                } else if (live_flags & 0x0C) != 0 {
                    em.set_nz(res);
                }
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
            let res = if is_sub {
                em.emit_sub_live(a, b, live_flags)
            } else {
                em.emit_add_live(a, b, live_flags)
            };
            em.set_r(rd, res);
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        // Format 3: MOV / CMP / ADD / SUB 8-bit imm
        4 => {
            let rd = ((i >> 8) & 7) as usize;
            let imm = em.fb.ins().iconst(types::I32, i64::from(i & 0xFF));
            em.set_r(rd, imm);
            if (live_flags & 0x0C) != 0 {
                em.set_nz(imm);
            }
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        5 => {
            let rd = ((i >> 8) & 7) as usize;
            let a = em.get_r(rd, pc);
            let b = em.fb.ins().iconst(types::I32, i64::from(i & 0xFF));
            let _ = em.emit_sub_live(a, b, live_flags);
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        6 => {
            let rd = ((i >> 8) & 7) as usize;
            let a = em.get_r(rd, pc);
            let b = em.fb.ins().iconst(types::I32, i64::from(i & 0xFF));
            let res = em.emit_add_live(a, b, live_flags);
            em.set_r(rd, res);
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        7 => {
            let rd = ((i >> 8) & 7) as usize;
            let a = em.get_r(rd, pc);
            let b = em.fb.ins().iconst(types::I32, i64::from(i & 0xFF));
            let res = em.emit_sub_live(a, b, live_flags);
            em.set_r(rd, res);
            em.add_cycles(em.cfg.seq_cycles(pc));
            false
        }
        // Format 4 & 5: ALU ops / Hi-reg / BX / BLX
        8 => {
            if (i & 0x0400) == 0 {
                emit_thumb_alu(em, pc, i, live_flags);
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
                        let _ = em.emit_sub_live(a, b, live_flags);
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
            let same_1k = (addr_const & !0x3FF) == (em.cfg.start_pc & !0x3FF);
            let word = if same_1k { Some(fetch_word(addr_const)) } else { None };
            if em
                .try_emit_const_addr_load(pc, addr_const, MemWidth::U32, true, Some(rd), word)
                .is_none()
            {
                let addr = em.fb.ins().iconst(types::I32, i64::from(addr_const));
                em.emit_load_into(pc, addr, MemWidth::U32, true, None, Some(rd), false);
            }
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
                    em.emit_store(pc, addr, v, MemWidth::U32, None, false);
                }
                1 => {
                    let v = em.get_r(rd, pc);
                    em.emit_store(pc, addr, v, MemWidth::U16, None, false);
                }
                2 => {
                    let v = em.get_r(rd, pc);
                    em.emit_store(pc, addr, v, MemWidth::U8, None, false);
                }
                3 => {
                    em.emit_load_into(pc, addr, MemWidth::S8, false, None, Some(rd), false);
                }
                4 => {
                    em.emit_load_into(pc, addr, MemWidth::U32, true, None, Some(rd), false);
                }
                5 => {
                    em.emit_load_into(pc, addr, MemWidth::U16, false, None, Some(rd), false);
                }
                6 => {
                    em.emit_load_into(pc, addr, MemWidth::U8, false, None, Some(rd), false);
                }
                _ => {
                    em.emit_load_into(pc, addr, MemWidth::S16, false, None, Some(rd), false);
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
            em.emit_store(pc, addr, v, MemWidth::U32, None, false);
            false
        }
        13 => {
            let rd = (i & 7) as usize;
            let rb = ((i >> 3) & 7) as usize;
            let off = ((i >> 6) & 0x1F) << 2;
            let base = em.get_r(rb, pc);
            let addr = em.fb.ins().iadd_imm(base, i64::from(off));
            em.emit_load_into(pc, addr, MemWidth::U32, true, None, Some(rd), false);
            false
        }
        14 => {
            let rd = (i & 7) as usize;
            let rb = ((i >> 3) & 7) as usize;
            let off = (i >> 6) & 0x1F;
            let base = em.get_r(rb, pc);
            let addr = em.fb.ins().iadd_imm(base, i64::from(off));
            let v = em.get_r(rd, pc);
            em.emit_store(pc, addr, v, MemWidth::U8, None, false);
            false
        }
        15 => {
            let rd = (i & 7) as usize;
            let rb = ((i >> 3) & 7) as usize;
            let off = (i >> 6) & 0x1F;
            let base = em.get_r(rb, pc);
            let addr = em.fb.ins().iadd_imm(base, i64::from(off));
            em.emit_load_into(pc, addr, MemWidth::U8, false, None, Some(rd), false);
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
            em.emit_store(pc, addr, v, MemWidth::U16, None, false);
            false
        }
        17 => {
            let rd = (i & 7) as usize;
            let rb = ((i >> 3) & 7) as usize;
            let off = ((i >> 6) & 0x1F) << 1;
            let base = em.get_r(rb, pc);
            let addr = em.fb.ins().iadd_imm(base, i64::from(off));
            em.emit_load_into(pc, addr, MemWidth::U16, false, None, Some(rd), false);
            false
        }
        // Format 11: SP-relative STR / LDR
        18 => {
            let rd = ((i >> 8) & 7) as usize;
            let off = (i & 0xFF) << 2;
            let sp = em.get_r(13, pc);
            let addr = em.fb.ins().iadd_imm(sp, i64::from(off));
            let v = em.get_r(rd, pc);
            em.emit_store(pc, addr, v, MemWidth::U32, None, true);
            false
        }
        19 => {
            let rd = ((i >> 8) & 7) as usize;
            let off = (i & 0xFF) << 2;
            let sp = em.get_r(13, pc);
            let addr = em.fb.ins().iadd_imm(sp, i64::from(off));
            em.emit_load_into(pc, addr, MemWidth::U32, true, None, Some(rd), true);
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
            } else if (i & 0x0E00) == 0x0400 {
                // PUSH {rlist[, lr]}
                let mask = (i & 0xFF) | if (i & 0x100) != 0 { 1 << 14 } else { 0 };
                if mask != 0 {
                    em.emit_ldm_stm_fast(pc, i, 13, mask, false, true, false, true)
                } else {
                    em.emit_interp_fallback(pc, i, false);
                    false
                }
            } else if (i & 0x0E00) == 0x0C00 {
                // POP {rlist[, pc]}
                let mask = (i & 0xFF) | if (i & 0x100) != 0 { 1 << 15 } else { 0 };
                if mask != 0 {
                    em.emit_ldm_stm_fast(pc, i, 13, mask, true, false, true, true)
                } else {
                    em.emit_interp_fallback(pc, i, false);
                    false
                }
            } else {
                let is_bkpt = (i & 0x0F00) == 0x0E00;
                em.emit_interp_fallback(pc, i, is_bkpt);
                is_bkpt
            }
        }
        // Format 15: STMIA / LDMIA
        24 | 25 => {
            let is_load = (i >> 11) == 25;
            let rb = ((i >> 8) & 7) as usize;
            let mask = i & 0xFF;
            if mask != 0 && (mask & (1 << rb)) == 0 {
                em.emit_ldm_stm_fast(pc, i, rb, mask, is_load, false, true, true)
            } else {
                em.emit_interp_fallback(pc, i, false);
                false
            }
        }
        // Format 16 & 17: B<cond> / SWI
        26 | 27 => {
            let cond = (i >> 8) & 0xF;
            if cond < 14 {
                let offset = ((i << 24) as i32) >> 23;
                let target = em.cfg.pf(pc).wrapping_add(offset as u32);
                let taken_val = em.emit_cond(cond);
                em.flush_dirty_regs();
                em.flush_cycles_to_var();
                em.clear_cache();
                let taken_blk = em.fb.create_block();
                let not_taken_blk = em.fb.create_block();
                em.fb.ins().brif(taken_val, taken_blk, &[], not_taken_blk, &[]);
                em.fb.seal_block(taken_blk);
                em.fb.seal_block(not_taken_blk);

                em.fb.switch_to_block(taken_blk);
                em.emit_direct_branch(pc, target, true);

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
            em.emit_direct_branch(pc, target, true);
            true
        }
        // Format 19: BL prefix
        30 => {
            let offset = (((i & 0x7FF) << 21) as i32) >> 9;
            let val = em.cfg.pf(pc).wrapping_add(offset as u32);
            let v = em.fb.ins().iconst(types::I32, i64::from(val));
            em.set_r(14, v);
            *known_lr = Some(val);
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
            let target_thumb = !em.cfg.is_arm9 || is_bl;
            let new_lr = em.cfg.pf(pc).wrapping_sub(2) | 1;
            let new_lr_val = em.fb.ins().iconst(types::I32, i64::from(new_lr));
            if let Some(lr_base) = *known_lr {
                let target_pc = lr_base.wrapping_add(off);
                em.set_r(14, new_lr_val);
                em.emit_direct_exit_branch(target_pc, target_thumb);
                return true;
            }
            let lr_in = em.get_r(14, pc);
            let raw_target = em.fb.ins().iadd_imm(lr_in, i64::from(off));
            let target = if target_thumb {
                em.fb.ins().bor_imm(raw_target, 1)
            } else {
                em.fb.ins().band_imm(raw_target, !1i64)
            };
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

fn emit_thumb_alu(em: &mut BlockEmitter<'_, '_>, pc: u32, i: u32, live_flags: u8) {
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
            if (live_flags & 0x0C) != 0 {
                em.set_nz(r);
            }
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        1 => {
            // EOR
            let r = em.fb.ins().bxor(a, b);
            em.set_r(rd, r);
            if (live_flags & 0x0C) != 0 {
                em.set_nz(r);
            }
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
            let r = em.emit_adc(a, b, live_flags != 0);
            em.set_r(rd, r);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        6 => {
            // SBC
            let r = em.emit_sbc(a, b, live_flags != 0);
            em.set_r(rd, r);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        8 => {
            // TST
            let r = em.fb.ins().band(a, b);
            if (live_flags & 0x0C) != 0 {
                em.set_nz(r);
            }
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        9 => {
            // NEG (0 - b)
            let zero = em.fb.ins().iconst(types::I32, 0);
            let r = em.emit_sub_live(zero, b, live_flags);
            em.set_r(rd, r);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        10 => {
            // CMP
            let _ = em.emit_sub_live(a, b, live_flags);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        11 => {
            // CMN
            let _ = em.emit_add_live(a, b, live_flags);
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        12 => {
            // ORR
            let r = em.fb.ins().bor(a, b);
            em.set_r(rd, r);
            if (live_flags & 0x0C) != 0 {
                em.set_nz(r);
            }
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        13 => {
            // MUL
            if em.cfg.is_arm9 {
                let r = em.fb.ins().imul(a, b);
                em.set_r(rd, r);
                if (live_flags & 0x0C) != 0 {
                    em.set_nz(r);
                }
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
            if (live_flags & 0x0C) != 0 {
                em.set_nz(r);
            }
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
        _ => {
            // MVN
            let r = em.fb.ins().bnot(b);
            em.set_r(rd, r);
            if (live_flags & 0x0C) != 0 {
                em.set_nz(r);
            }
            em.add_cycles(em.cfg.seq_cycles(pc));
        }
    }
}
