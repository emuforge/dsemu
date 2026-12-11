//! ARM and Thumb load/store instructions (single, halfword/doubleword, swap, block).

use super::{ArmBus, ArmCore};

#[inline]
fn shift_imm_offset(val: u32, shift_type: u32, shift: u32, cpsr: u32) -> u32 {
    match shift_type {
        0 => val << shift,
        1 => {
            if shift == 0 {
                0
            } else {
                val >> shift
            }
        }
        2 => {
            if shift == 0 {
                ((val as i32) >> 31) as u32
            } else {
                ((val as i32) >> shift) as u32
            }
        }
        _ => {
            if shift == 0 {
                (val >> 1) | ((cpsr & 0x2000_0000) << 2)
            } else {
                val.rotate_right(shift)
            }
        }
    }
}

#[inline(always)]
fn wb_ldrstr_body<
    C: ArmCore,
    B: ArmBus,
    const IS_LOAD: bool,
    const IS_BYTE: bool,
    const IS_PRE: bool,
    const IS_UP: bool,
    const IS_WB: bool,
>(
    cpu: &mut C,
    bus: &mut B,
    instr: u32,
    mut offset: u32,
) {
    let rn = ((instr >> 16) & 0xF) as usize;
    let rd = ((instr >> 12) & 0xF) as usize;
    if !IS_UP {
        offset = offset.wrapping_neg();
    }

    let base = cpu.state().r[rn];
    let addr = if IS_PRE { base.wrapping_add(offset) } else { base };

    if IS_LOAD {
        if IS_BYTE {
            let val = cpu.data_read8(bus, addr);
            if !IS_PRE || IS_WB {
                cpu.state_mut().r[rn] = base.wrapping_add(offset);
            }
            cpu.add_cycles_cdi(bus);
            cpu.state_mut().r[rd] = val;
        } else {
            let raw = cpu.data_read32(bus, addr);
            let mut val = raw.rotate_right((addr & 3) << 3);
            if !IS_PRE || IS_WB {
                cpu.state_mut().r[rn] = base.wrapping_add(offset);
            }
            cpu.add_cycles_cdi(bus);
            if rd == 15 {
                if !cpu.is_arm9() {
                    val &= !1;
                }
                cpu.jump_to(bus, val, false);
            } else {
                cpu.state_mut().r[rd] = val;
            }
        }
    } else if IS_BYTE {
        let val = cpu.state().r[rd] as u8;
        cpu.data_write8(bus, addr, val);
        if !IS_PRE || IS_WB {
            cpu.state_mut().r[rn] = base.wrapping_add(offset);
        }
        cpu.add_cycles_cd(bus);
    } else {
        let mut storeval = cpu.state().r[rd];
        if rd == 15 {
            storeval = storeval.wrapping_add(4);
        }
        cpu.data_write32(bus, addr, storeval);
        if !IS_PRE || IS_WB {
            cpu.state_mut().r[rn] = base.wrapping_add(offset);
        }
        cpu.add_cycles_cd(bus);
    }
}

/// Specialized ARM immediate single word/byte load or store (`LDR`, `STR`, `LDRB`, `STRB`).
pub fn a_wb_ldrstr_imm<
    C: ArmCore,
    B: ArmBus,
    const IS_LOAD: bool,
    const IS_BYTE: bool,
    const IS_PRE: bool,
    const IS_UP: bool,
    const IS_WB: bool,
>(
    cpu: &mut C,
    bus: &mut B,
) {
    let instr = cpu.state().cur_instr;
    let offset = instr & 0xFFF;
    wb_ldrstr_body::<C, B, IS_LOAD, IS_BYTE, IS_PRE, IS_UP, IS_WB>(cpu, bus, instr, offset);
}

/// Specialized ARM register-offset single word/byte load or store (`LDR`, `STR`, `LDRB`, `STRB`).
pub fn a_wb_ldrstr_reg<
    C: ArmCore,
    B: ArmBus,
    const IS_LOAD: bool,
    const IS_BYTE: bool,
    const IS_PRE: bool,
    const IS_UP: bool,
    const IS_WB: bool,
>(
    cpu: &mut C,
    bus: &mut B,
) {
    let instr = cpu.state().cur_instr;
    let rm = cpu.state().r[(instr & 0xF) as usize];
    let shift = (instr >> 7) & 0x1F;
    let shift_type = (instr >> 5) & 0x3;
    let offset = shift_imm_offset(rm, shift_type, shift, cpu.state().cpsr);
    wb_ldrstr_body::<C, B, IS_LOAD, IS_BYTE, IS_PRE, IS_UP, IS_WB>(cpu, bus, instr, offset);
}

/// Specialized ARM halfword / signed byte / doubleword load or store.
pub fn a_hd_ldrstr_op<
    C: ArmCore,
    B: ArmBus,
    const IS_LOAD: bool,
    const OP: u8,
    const IS_IMM: bool,
>(
    cpu: &mut C,
    bus: &mut B,
) {
    let instr = cpu.state().cur_instr;
    let is_pre = (instr & (1 << 24)) != 0;
    let is_up = (instr & (1 << 23)) != 0;
    let is_wb = (instr & (1 << 21)) != 0;
    let rn = ((instr >> 16) & 0xF) as usize;
    let rd = ((instr >> 12) & 0xF) as usize;

    let mut offset = if IS_IMM {
        (instr & 0xF) | ((instr >> 4) & 0xF0)
    } else {
        cpu.state().r[(instr & 0xF) as usize]
    };
    if !is_up {
        offset = offset.wrapping_neg();
    }

    let base = cpu.state().r[rn];
    let addr = if is_pre { base.wrapping_add(offset) } else { base };
    let wb_addr = base.wrapping_add(offset);

    match (IS_LOAD, OP) {
        (false, 1) => {
            // STRH
            let val = cpu.state().r[rd] as u16;
            cpu.data_write16(bus, addr, val);
            if !is_pre || is_wb {
                cpu.state_mut().r[rn] = wb_addr;
            }
            cpu.add_cycles_cd(bus);
        }
        (false, 2) => {
            // LDRD (ARMv5)
            if !cpu.is_arm9() {
                return;
            }
            if !is_pre || is_wb {
                cpu.state_mut().r[rn] = wb_addr;
            }
            let r = rd & !1;
            let v0 = cpu.data_read32(bus, addr);
            let v1 = cpu.data_read32_s(bus, addr.wrapping_add(4));
            cpu.state_mut().r[r] = v0;
            cpu.state_mut().r[r + 1] = v1;
            cpu.add_cycles_cdi(bus);
        }
        (false, 3) => {
            // STRD (ARMv5)
            if !cpu.is_arm9() {
                return;
            }
            if !is_pre || is_wb {
                cpu.state_mut().r[rn] = wb_addr;
            }
            let r = rd & !1;
            let v0 = cpu.state().r[r];
            let v1 = cpu.state().r[r + 1];
            cpu.data_write32(bus, addr, v0);
            cpu.data_write32_s(bus, addr.wrapping_add(4), v1);
            cpu.add_cycles_cd(bus);
        }
        (true, 1) => {
            // LDRH
            if !is_pre || is_wb {
                cpu.state_mut().r[rn] = wb_addr;
            }
            let val = cpu.data_read16(bus, addr);
            cpu.state_mut().r[rd] = val;
            cpu.add_cycles_cdi(bus);
        }
        (true, 2) => {
            // LDRSB
            if !is_pre || is_wb {
                cpu.state_mut().r[rn] = wb_addr;
            }
            let val = cpu.data_read8(bus, addr) as i8 as i32 as u32;
            cpu.state_mut().r[rd] = val;
            cpu.add_cycles_cdi(bus);
        }
        (true, 3) => {
            // LDRSH
            if !is_pre || is_wb {
                cpu.state_mut().r[rn] = wb_addr;
            }
            let val = cpu.data_read16(bus, addr) as i16 as i32 as u32;
            cpu.state_mut().r[rd] = val;
            cpu.add_cycles_cdi(bus);
        }
        _ => {}
    }
}

/// ARM `SWP`.
pub fn a_swp<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let base = cpu.state().r[((instr >> 16) & 0xF) as usize];
    let rm = cpu.state().r[(instr & 0xF) as usize];
    let rd = ((instr >> 12) & 0xF) as usize;

    let val = cpu.data_read32(bus, base);
    cpu.state_mut().r[rd] = val.rotate_right(8 * (base & 3));
    let num_d = cpu.state().data_cycles;
    cpu.data_write32(bus, base, rm);
    cpu.state_mut().data_cycles += num_d;
    cpu.add_cycles_cdi(bus);
}

/// ARM `SWPB`.
pub fn a_swpb<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let base = cpu.state().r[((instr >> 16) & 0xF) as usize];
    let rm = (cpu.state().r[(instr & 0xF) as usize] & 0xFF) as u8;
    let rd = ((instr >> 12) & 0xF) as usize;

    let val = cpu.data_read8(bus, base);
    cpu.state_mut().r[rd] = val;
    let num_d = cpu.state().data_cycles;
    cpu.data_write8(bus, base, rm);
    cpu.state_mut().data_cycles += num_d;
    cpu.add_cycles_cdi(bus);
}

/// ARM `LDM`.
pub fn a_ldm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let baseid = ((instr >> 16) & 0xF) as usize;
    let mut base = cpu.state().r[baseid];
    let mut wbbase = 0u32;
    let mut preinc = (instr & (1 << 24)) != 0;
    let is_up = (instr & (1 << 23)) != 0;
    let is_s = (instr & (1 << 22)) != 0;
    let is_wb = (instr & (1 << 21)) != 0;
    let mut first = true;

    if !is_up {
        base = base.wrapping_sub(4 * (instr & 0xFFFF).count_ones());
        if is_wb {
            wbbase = base;
        }
        preinc = !preinc;
    }

    let user_bank = is_s && (instr & (1 << 15)) == 0;
    if user_bank {
        let cpsr = cpu.state().cpsr;
        cpu.update_mode(cpsr, (cpsr & !0x1F) | 0x10, true);
    }

    let mut mask = instr & 0x7FFF;
    if mask != 0 {
        let start_addr = if preinc { base.wrapping_add(4) } else { base };
        if cpu.try_burst_read32(bus, start_addr, mask) {
            base = base.wrapping_add(4 * mask.count_ones());
            first = false;
        } else {
            let i = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if preinc {
                base = base.wrapping_add(4);
            }
            let v = cpu.data_read32(bus, base);
            cpu.state_mut().r[i] = v;
            first = false;
            if !preinc {
                base = base.wrapping_add(4);
            }
            while mask != 0 {
                let i = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                if preinc {
                    base = base.wrapping_add(4);
                }
                let v = cpu.data_read32_s(bus, base);
                cpu.state_mut().r[i] = v;
                if !preinc {
                    base = base.wrapping_add(4);
                }
            }
        }
    }

    let mut pc = 0u32;
    if (instr & (1 << 15)) != 0 {
        if preinc {
            base = base.wrapping_add(4);
        }
        pc = if first { cpu.data_read32(bus, base) } else { cpu.data_read32_s(bus, base) };
        if !preinc {
            base = base.wrapping_add(4);
        }
        if !cpu.is_arm9() {
            pc &= !1;
        }
    }

    if is_wb {
        if is_up {
            wbbase = base;
        }
        if (instr & (1 << baseid)) != 0 {
            if cpu.is_arm9() {
                let rlist = instr & 0xFFFF;
                if (rlist & !(1 << baseid)) == 0 || (rlist & !((2u32 << baseid) - 1)) != 0 {
                    cpu.state_mut().r[baseid] = wbbase;
                }
            }
        } else {
            cpu.state_mut().r[baseid] = wbbase;
        }
    }

    if user_bank {
        let cpsr = cpu.state().cpsr;
        cpu.update_mode((cpsr & !0x1F) | 0x10, cpsr, true);
    }

    if (instr & (1 << 15)) != 0 {
        cpu.jump_to(bus, pc, is_s);
    }
    cpu.add_cycles_cdi(bus);
}

/// ARM `STM`.
pub fn a_stm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let baseid = ((instr >> 16) & 0xF) as usize;
    let mut base = cpu.state().r[baseid];
    let oldbase = base;
    let mut preinc = (instr & (1 << 24)) != 0;
    let is_up = (instr & (1 << 23)) != 0;
    let is_s = (instr & (1 << 22)) != 0;
    let is_wb = (instr & (1 << 21)) != 0;

    if !is_up {
        base = base.wrapping_sub(4 * (instr & 0xFFFF).count_ones());
        if is_wb {
            cpu.state_mut().r[baseid] = base;
        }
        preinc = !preinc;
    }

    let mut is_banked = false;
    if is_s {
        let mode = cpu.state().cpsr & 0x1F;
        if mode == 0x11 {
            is_banked = (8..15).contains(&baseid);
        } else if mode != 0x10 && mode != 0x1F {
            is_banked = (13..15).contains(&baseid);
        }
        let cpsr = cpu.state().cpsr;
        cpu.update_mode(cpsr, (cpsr & !0x1F) | 0x10, true);
    }

    let mut mask = instr & 0xFFFF;
    if mask != 0 {
        let fast_stm = !is_s && (mask & ((1 << baseid) | (1 << 15))) == 0;
        let start_addr = if preinc { base.wrapping_add(4) } else { base };
        if fast_stm && cpu.try_burst_write32(bus, start_addr, mask) {
            base = base.wrapping_add(4 * mask.count_ones());
        } else {
            let i = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if preinc {
                base = base.wrapping_add(4);
            }
            let val = if i == baseid && !is_banked { oldbase } else { cpu.state().r[i] };
            cpu.data_write32(bus, base, val);
            if !preinc {
                base = base.wrapping_add(4);
            }
            while mask != 0 {
                let i = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                if preinc {
                    base = base.wrapping_add(4);
                }
                let val = if i == baseid && !is_banked {
                    if cpu.is_arm9() { oldbase } else { base }
                } else {
                    cpu.state().r[i]
                };
                cpu.data_write32_s(bus, base, val);
                if !preinc {
                    base = base.wrapping_add(4);
                }
            }
        }
    }

    if is_s {
        let cpsr = cpu.state().cpsr;
        cpu.update_mode((cpsr & !0x1F) | 0x10, cpsr, true);
    }

    if is_up && is_wb {
        cpu.state_mut().r[baseid] = base;
    }
    cpu.add_cycles_cd(bus);
}

// ---- THUMB load/store ----

/// Thumb `LDR Rd, [PC, #imm]`.
pub fn t_ldr_pcrel<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = (cpu.state().r[15] & !2).wrapping_add((instr & 0xFF) << 2);
    let val = cpu.data_read32(bus, addr);
    cpu.state_mut().r[((instr >> 8) & 7) as usize] = val;
    cpu.add_cycles_cdi(bus);
}

/// Thumb `STR Rd, [Rb, Ro]`.
pub fn t_str_reg<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = cpu.state().r[((instr >> 3) & 7) as usize]
        .wrapping_add(cpu.state().r[((instr >> 6) & 7) as usize]);
    let val = cpu.state().r[(instr & 7) as usize];
    cpu.data_write32(bus, addr, val);
    cpu.add_cycles_cd(bus);
}

/// Thumb `STRB Rd, [Rb, Ro]`.
pub fn t_strb_reg<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = cpu.state().r[((instr >> 3) & 7) as usize]
        .wrapping_add(cpu.state().r[((instr >> 6) & 7) as usize]);
    let val = cpu.state().r[(instr & 7) as usize] as u8;
    cpu.data_write8(bus, addr, val);
    cpu.add_cycles_cd(bus);
}

/// Thumb `LDR Rd, [Rb, Ro]`.
pub fn t_ldr_reg<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = cpu.state().r[((instr >> 3) & 7) as usize]
        .wrapping_add(cpu.state().r[((instr >> 6) & 7) as usize]);
    let val = cpu.data_read32(bus, addr).rotate_right(8 * (addr & 3));
    cpu.state_mut().r[(instr & 7) as usize] = val;
    cpu.add_cycles_cdi(bus);
}

/// Thumb `LDRB Rd, [Rb, Ro]`.
pub fn t_ldrb_reg<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = cpu.state().r[((instr >> 3) & 7) as usize]
        .wrapping_add(cpu.state().r[((instr >> 6) & 7) as usize]);
    let val = cpu.data_read8(bus, addr);
    cpu.state_mut().r[(instr & 7) as usize] = val;
    cpu.add_cycles_cdi(bus);
}

/// Thumb `STRH Rd, [Rb, Ro]`.
pub fn t_strh_reg<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = cpu.state().r[((instr >> 3) & 7) as usize]
        .wrapping_add(cpu.state().r[((instr >> 6) & 7) as usize]);
    let val = cpu.state().r[(instr & 7) as usize] as u16;
    cpu.data_write16(bus, addr, val);
    cpu.add_cycles_cd(bus);
}

/// Thumb `LDRSB Rd, [Rb, Ro]`.
pub fn t_ldrsb_reg<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = cpu.state().r[((instr >> 3) & 7) as usize]
        .wrapping_add(cpu.state().r[((instr >> 6) & 7) as usize]);
    let val = cpu.data_read8(bus, addr) as i8 as i32 as u32;
    cpu.state_mut().r[(instr & 7) as usize] = val;
    cpu.add_cycles_cdi(bus);
}

/// Thumb `LDRH Rd, [Rb, Ro]`.
pub fn t_ldrh_reg<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = cpu.state().r[((instr >> 3) & 7) as usize]
        .wrapping_add(cpu.state().r[((instr >> 6) & 7) as usize]);
    let val = cpu.data_read16(bus, addr);
    cpu.state_mut().r[(instr & 7) as usize] = val;
    cpu.add_cycles_cdi(bus);
}

/// Thumb `LDRSH Rd, [Rb, Ro]`.
pub fn t_ldrsh_reg<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = cpu.state().r[((instr >> 3) & 7) as usize]
        .wrapping_add(cpu.state().r[((instr >> 6) & 7) as usize]);
    let val = cpu.data_read16(bus, addr) as i16 as i32 as u32;
    cpu.state_mut().r[(instr & 7) as usize] = val;
    cpu.add_cycles_cdi(bus);
}

/// Thumb `STR Rd, [Rb, #imm]`.
pub fn t_str_imm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = ((instr >> 4) & 0x7C).wrapping_add(cpu.state().r[((instr >> 3) & 7) as usize]);
    let val = cpu.state().r[(instr & 7) as usize];
    cpu.data_write32(bus, addr, val);
    cpu.add_cycles_cd(bus);
}

/// Thumb `LDR Rd, [Rb, #imm]`.
pub fn t_ldr_imm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = ((instr >> 4) & 0x7C).wrapping_add(cpu.state().r[((instr >> 3) & 7) as usize]);
    let val = cpu.data_read32(bus, addr).rotate_right(8 * (addr & 3));
    cpu.state_mut().r[(instr & 7) as usize] = val;
    cpu.add_cycles_cdi(bus);
}

/// Thumb `STRB Rd, [Rb, #imm]`.
pub fn t_strb_imm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = ((instr >> 6) & 0x1F).wrapping_add(cpu.state().r[((instr >> 3) & 7) as usize]);
    let val = cpu.state().r[(instr & 7) as usize] as u8;
    cpu.data_write8(bus, addr, val);
    cpu.add_cycles_cd(bus);
}

/// Thumb `LDRB Rd, [Rb, #imm]`.
pub fn t_ldrb_imm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = ((instr >> 6) & 0x1F).wrapping_add(cpu.state().r[((instr >> 3) & 7) as usize]);
    let val = cpu.data_read8(bus, addr);
    cpu.state_mut().r[(instr & 7) as usize] = val;
    cpu.add_cycles_cdi(bus);
}

/// Thumb `STRH Rd, [Rb, #imm]`.
pub fn t_strh_imm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = ((instr >> 5) & 0x3E).wrapping_add(cpu.state().r[((instr >> 3) & 7) as usize]);
    let val = cpu.state().r[(instr & 7) as usize] as u16;
    cpu.data_write16(bus, addr, val);
    cpu.add_cycles_cd(bus);
}

/// Thumb `LDRH Rd, [Rb, #imm]`.
pub fn t_ldrh_imm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = ((instr >> 5) & 0x3E).wrapping_add(cpu.state().r[((instr >> 3) & 7) as usize]);
    let val = cpu.data_read16(bus, addr);
    cpu.state_mut().r[(instr & 7) as usize] = val;
    cpu.add_cycles_cdi(bus);
}

/// Thumb `STR Rd, [SP, #imm]`.
pub fn t_str_sprel<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = ((instr << 2) & 0x3FC).wrapping_add(cpu.state().r[13]);
    let val = cpu.state().r[((instr >> 8) & 7) as usize];
    cpu.data_write32(bus, addr, val);
    cpu.add_cycles_cd(bus);
}

/// Thumb `LDR Rd, [SP, #imm]`.
pub fn t_ldr_sprel<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let addr = ((instr << 2) & 0x3FC).wrapping_add(cpu.state().r[13]);
    let val = cpu.data_read32(bus, addr);
    cpu.state_mut().r[((instr >> 8) & 7) as usize] = val;
    cpu.add_cycles_cdi(bus);
}

/// Thumb `PUSH`.
pub fn t_push<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let nregs = (instr & 0x1FF).count_ones();
    let mut base = cpu.state().r[13].wrapping_sub(nregs << 2);
    cpu.state_mut().r[13] = base;
    let rlist = (instr & 0xFF) | ((instr & 0x100) << 6);
    if rlist != 0 && cpu.try_burst_write32(bus, base, rlist) {
        cpu.add_cycles_cd(bus);
        return;
    }
    let mut first = true;

    let mut mask = instr & 0xFF;
    if mask != 0 {
        let i = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        let val = cpu.state().r[i];
        cpu.data_write32(bus, base, val);
        first = false;
        base = base.wrapping_add(4);
        while mask != 0 {
            let i = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let val = cpu.state().r[i];
            cpu.data_write32_s(bus, base, val);
            base = base.wrapping_add(4);
        }
    }
    if (instr & (1 << 8)) != 0 {
        let lr = cpu.state().r[14];
        if first {
            cpu.data_write32(bus, base, lr);
        } else {
            cpu.data_write32_s(bus, base, lr);
        }
    }
    cpu.add_cycles_cd(bus);
}

/// Thumb `POP`.
pub fn t_pop<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let mut base = cpu.state().r[13];
    let mut first = true;

    let mut mask = instr & 0xFF;
    if mask != 0 {
        if cpu.try_burst_read32(bus, base, mask) {
            base = base.wrapping_add(4 * mask.count_ones());
            first = false;
        } else {
            let i = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let val = cpu.data_read32(bus, base);
            cpu.state_mut().r[i] = val;
            first = false;
            base = base.wrapping_add(4);
            while mask != 0 {
                let i = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let val = cpu.data_read32_s(bus, base);
                cpu.state_mut().r[i] = val;
                base = base.wrapping_add(4);
            }
        }
    }
    if (instr & (1 << 8)) != 0 {
        let mut pc = if first { cpu.data_read32(bus, base) } else { cpu.data_read32_s(bus, base) };
        if !cpu.is_arm9() {
            pc |= 1;
        }
        cpu.jump_to(bus, pc, false);
        base = base.wrapping_add(4);
    }
    cpu.state_mut().r[13] = base;
    cpu.add_cycles_cdi(bus);
}

/// Thumb `STMIA`.
pub fn t_stmia<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rb = ((instr >> 8) & 7) as usize;
    let mut base = cpu.state().r[rb];

    let mut mask = instr & 0xFF;
    if mask != 0 {
        if cpu.try_burst_write32(bus, base, mask) {
            base = base.wrapping_add(4 * mask.count_ones());
        } else {
            let i = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let val = cpu.state().r[i];
            cpu.data_write32(bus, base, val);
            base = base.wrapping_add(4);
            while mask != 0 {
                let i = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let val = cpu.state().r[i];
                cpu.data_write32_s(bus, base, val);
                base = base.wrapping_add(4);
            }
        }
    }
    cpu.state_mut().r[rb] = base;
    cpu.add_cycles_cd(bus);
}

/// Thumb `LDMIA`.
pub fn t_ldmia<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rb = ((instr >> 8) & 7) as usize;
    let mut base = cpu.state().r[rb];

    let mut mask = instr & 0xFF;
    if mask != 0 {
        if cpu.try_burst_read32(bus, base, mask) {
            base = base.wrapping_add(4 * mask.count_ones());
        } else {
            let i = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let val = cpu.data_read32(bus, base);
            cpu.state_mut().r[i] = val;
            base = base.wrapping_add(4);
            while mask != 0 {
                let i = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let val = cpu.data_read32_s(bus, base);
                cpu.state_mut().r[i] = val;
                base = base.wrapping_add(4);
            }
        }
    }
    if (instr & (1 << rb)) == 0 {
        cpu.state_mut().r[rb] = base;
    }
    cpu.add_cycles_cdi(bus);
}
