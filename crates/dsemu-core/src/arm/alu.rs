//! ARM and Thumb ALU, multiply, and ARMv5TE DSP instructions.

use super::{ArmBus, ArmCore, system};

#[inline]
fn carry_add(a: u32, b: u32) -> bool {
    (u32::MAX - a) < b
}

#[inline]
fn carry_sub(a: u32, b: u32) -> bool {
    a >= b
}

#[inline]
fn overflow_add(a: u32, b: u32) -> bool {
    let res = a.wrapping_add(b);
    ((a ^ b) & 0x8000_0000) == 0 && ((a ^ res) & 0x8000_0000) != 0
}

#[inline]
fn overflow_sub(a: u32, b: u32) -> bool {
    let res = a.wrapping_sub(b);
    ((a ^ b) & 0x8000_0000) != 0 && ((a ^ res) & 0x8000_0000) != 0
}

#[inline]
fn overflow_adc(a: u32, b: u32, carry: u32) -> bool {
    let full = i64::from(a as i32) + i64::from(b as i32) + i64::from(carry);
    let res = a.wrapping_add(b).wrapping_add(carry);
    i64::from(res as i32) != full
}

#[inline]
fn overflow_sbc(a: u32, b: u32, borrow: u32) -> bool {
    let full = i64::from(a as i32) - i64::from(b as i32) - i64::from(borrow);
    let res = a.wrapping_sub(b).wrapping_sub(borrow);
    i64::from(res as i32) != full
}

#[inline(always)]
fn eval_alu_op<C: ArmCore, B: ArmBus, const OP: u8, const S: bool, const EXTRA_C: i32>(
    cpu: &mut C,
    bus: &mut B,
    instr: u32,
    b: u32,
) {
    let rn = ((instr >> 16) & 0xF) as usize;
    let rd = ((instr >> 12) & 0xF) as usize;
    let a = cpu.state().r[rn];

    let res = match OP {
        0 => {
            let r = a & b;
            if S {
                cpu.state_mut().set_nz((r & 0x8000_0000) != 0, r == 0);
            }
            r
        }
        1 => {
            let r = a ^ b;
            if S {
                cpu.state_mut().set_nz((r & 0x8000_0000) != 0, r == 0);
            }
            r
        }
        2 => {
            let r = a.wrapping_sub(b);
            if S {
                cpu.state_mut().set_nzcv(
                    (r & 0x8000_0000) != 0,
                    r == 0,
                    carry_sub(a, b),
                    overflow_sub(a, b),
                );
            }
            r
        }
        3 => {
            let r = b.wrapping_sub(a);
            if S {
                cpu.state_mut().set_nzcv(
                    (r & 0x8000_0000) != 0,
                    r == 0,
                    carry_sub(b, a),
                    overflow_sub(b, a),
                );
            }
            r
        }
        4 => {
            let r = a.wrapping_add(b);
            if S {
                cpu.state_mut().set_nzcv(
                    (r & 0x8000_0000) != 0,
                    r == 0,
                    carry_add(a, b),
                    overflow_add(a, b),
                );
            }
            r
        }
        5 => {
            let carry = u32::from((cpu.state().cpsr & 0x2000_0000) != 0);
            let tmp = a.wrapping_add(b);
            let r = tmp.wrapping_add(carry);
            if S {
                cpu.state_mut().set_nzcv(
                    (r & 0x8000_0000) != 0,
                    r == 0,
                    carry_add(a, b) || carry_add(tmp, carry),
                    overflow_adc(a, b, carry),
                );
            }
            r
        }
        6 => {
            let borrow = u32::from((cpu.state().cpsr & 0x2000_0000) == 0);
            let tmp = a.wrapping_sub(b);
            let r = tmp.wrapping_sub(borrow);
            if S {
                cpu.state_mut().set_nzcv(
                    (r & 0x8000_0000) != 0,
                    r == 0,
                    carry_sub(a, b) && carry_sub(tmp, borrow),
                    overflow_sbc(a, b, borrow),
                );
            }
            r
        }
        7 => {
            let borrow = u32::from((cpu.state().cpsr & 0x2000_0000) == 0);
            let tmp = b.wrapping_sub(a);
            let r = tmp.wrapping_sub(borrow);
            if S {
                cpu.state_mut().set_nzcv(
                    (r & 0x8000_0000) != 0,
                    r == 0,
                    carry_sub(b, a) && carry_sub(tmp, borrow),
                    overflow_sbc(b, a, borrow),
                );
            }
            r
        }
        8 => {
            let r = a & b;
            cpu.state_mut().set_nz((r & 0x8000_0000) != 0, r == 0);
            r
        }
        9 => {
            let r = a ^ b;
            cpu.state_mut().set_nz((r & 0x8000_0000) != 0, r == 0);
            r
        }
        10 => {
            let r = a.wrapping_sub(b);
            cpu.state_mut().set_nzcv(
                (r & 0x8000_0000) != 0,
                r == 0,
                carry_sub(a, b),
                overflow_sub(a, b),
            );
            r
        }
        11 => {
            let r = a.wrapping_add(b);
            cpu.state_mut().set_nzcv(
                (r & 0x8000_0000) != 0,
                r == 0,
                carry_add(a, b),
                overflow_add(a, b),
            );
            r
        }
        12 => {
            let r = a | b;
            if S {
                cpu.state_mut().set_nz((r & 0x8000_0000) != 0, r == 0);
            }
            r
        }
        13 => {
            if S {
                cpu.state_mut().set_nz((b & 0x8000_0000) != 0, b == 0);
            }
            b
        }
        14 => {
            let r = a & !b;
            if S {
                cpu.state_mut().set_nz((r & 0x8000_0000) != 0, r == 0);
            }
            r
        }
        _ => {
            let r = !b;
            if S {
                cpu.state_mut().set_nz((r & 0x8000_0000) != 0, r == 0);
            }
            r
        }
    };

    if EXTRA_C != 0 {
        cpu.add_cycles_ci(bus, EXTRA_C);
    } else {
        cpu.add_cycles_c(bus);
    }

    if !(8..=11).contains(&OP) {
        if rd == 15 {
            if S {
                cpu.jump_to(bus, res, true);
            } else {
                cpu.jump_to(bus, res & !1, false);
            }
        } else {
            cpu.state_mut().r[rd] = res;
        }
    }
}

#[inline(always)]
const fn is_logical_op(op: u8) -> bool {
    matches!(op, 0 | 1 | 8 | 9 | 12 | 13 | 14 | 15)
}

/// Specialized ARM immediate data-processing ALU instruction.
pub fn a_alu_imm<C: ArmCore, B: ArmBus, const OP: u8, const S: bool>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rot = (instr >> 7) & 0x1E;
    let b = (instr & 0xFF).rotate_right(rot);
    if S && is_logical_op(OP) && rot != 0 {
        cpu.state_mut().set_c((b & 0x8000_0000) != 0);
    }
    eval_alu_op::<C, B, OP, S, 0>(cpu, bus, instr, b);
}

/// Specialized ARM register + immediate-shift data-processing ALU instruction.
pub fn a_alu_reg_imm<C: ArmCore, B: ArmBus, const OP: u8, const S: bool, const SHIFT: u8>(
    cpu: &mut C,
    bus: &mut B,
) {
    let instr = cpu.state().cur_instr;
    let mut b = cpu.state().r[(instr & 0xF) as usize];
    let s = (instr >> 7) & 0x1F;
    let set_shift_carry = S && is_logical_op(OP);
    match SHIFT {
        0 => {
            if s > 0 {
                if set_shift_carry {
                    cpu.state_mut().set_c((b & (1u32 << (32 - s))) != 0);
                }
                b <<= s;
            }
        }
        1 => {
            if s == 0 {
                if set_shift_carry {
                    cpu.state_mut().set_c((b & 0x8000_0000) != 0);
                }
                b = 0;
            } else {
                if set_shift_carry {
                    cpu.state_mut().set_c((b & (1u32 << (s - 1))) != 0);
                }
                b >>= s;
            }
        }
        2 => {
            if s == 0 {
                if set_shift_carry {
                    cpu.state_mut().set_c((b & 0x8000_0000) != 0);
                }
                b = ((b as i32) >> 31) as u32;
            } else {
                if set_shift_carry {
                    cpu.state_mut().set_c((b & (1u32 << (s - 1))) != 0);
                }
                b = ((b as i32) >> s) as u32;
            }
        }
        _ => {
            if s == 0 {
                let new_c = (b & 1) != 0;
                let old_c = (cpu.state().cpsr & 0x2000_0000) << 2;
                b = (b >> 1) | old_c;
                if set_shift_carry {
                    cpu.state_mut().set_c(new_c);
                }
            } else {
                if set_shift_carry {
                    cpu.state_mut().set_c((b & (1u32 << (s - 1))) != 0);
                }
                b = b.rotate_right(s);
            }
        }
    }
    eval_alu_op::<C, B, OP, S, 0>(cpu, bus, instr, b);
}

/// Specialized ARM register + register-shift data-processing ALU instruction.
pub fn a_alu_reg_reg<C: ArmCore, B: ArmBus, const OP: u8, const S: bool>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rm_idx = (instr & 0xF) as usize;
    let mut b = cpu.state().r[rm_idx];
    if rm_idx == 15 {
        b = b.wrapping_add(4);
    }
    let s = cpu.state().r[((instr >> 8) & 0xF) as usize] & 0xFF;
    let shift_type = (instr >> 5) & 0x3;
    let set_shift_carry = S && is_logical_op(OP);
    match shift_type {
        0 => {
            if s > 31 {
                if set_shift_carry {
                    cpu.state_mut().set_c(s == 32 && (b & 1) != 0);
                }
                b = 0;
            } else if s > 0 {
                if set_shift_carry {
                    cpu.state_mut().set_c((b & (1u32 << (32 - s))) != 0);
                }
                b <<= s;
            }
        }
        1 => {
            if s > 31 {
                if set_shift_carry {
                    cpu.state_mut().set_c(s == 32 && (b & 0x8000_0000) != 0);
                }
                b = 0;
            } else if s > 0 {
                if set_shift_carry {
                    cpu.state_mut().set_c((b & (1u32 << (s - 1))) != 0);
                }
                b >>= s;
            }
        }
        2 => {
            if s > 31 {
                if set_shift_carry {
                    cpu.state_mut().set_c((b & 0x8000_0000) != 0);
                }
                b = ((b as i32) >> 31) as u32;
            } else if s > 0 {
                if set_shift_carry {
                    cpu.state_mut().set_c((b & (1u32 << (s - 1))) != 0);
                }
                b = ((b as i32) >> s) as u32;
            }
        }
        _ => {
            if s > 0 && set_shift_carry {
                cpu.state_mut().set_c((b & (1u32 << ((s - 1) & 31))) != 0);
            }
            b = b.rotate_right(s & 0x1F);
        }
    }
    eval_alu_op::<C, B, OP, S, 1>(cpu, bus, instr, b);
}

fn arm7_mul_cycles_signed(rs: u32, base: i32) -> i32 {
    if (rs & 0xFFFF_FF00) == 0 || (rs & 0xFFFF_FF00) == 0xFFFF_FF00 {
        base
    } else if (rs & 0xFFFF_0000) == 0 || (rs & 0xFFFF_0000) == 0xFFFF_0000 {
        base + 1
    } else if (rs & 0xFF00_0000) == 0 || (rs & 0xFF00_0000) == 0xFF00_0000 {
        base + 2
    } else {
        base + 3
    }
}

fn arm7_mul_cycles_unsigned(rs: u32, base: i32) -> i32 {
    if (rs & 0xFFFF_FF00) == 0 {
        base
    } else if (rs & 0xFFFF_0000) == 0 {
        base + 1
    } else if (rs & 0xFF00_0000) == 0 {
        base + 2
    } else {
        base + 3
    }
}

/// ARM `MUL`.
pub fn a_mul<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rm = cpu.state().r[(instr & 0xF) as usize];
    let rs = cpu.state().r[((instr >> 8) & 0xF) as usize];
    let res = rm.wrapping_mul(rs);
    cpu.state_mut().r[((instr >> 16) & 0xF) as usize] = res;
    let s = (instr & (1 << 20)) != 0;
    if s {
        cpu.state_mut().set_nz((res & 0x8000_0000) != 0, res == 0);
        if !cpu.is_arm9() {
            cpu.state_mut().set_c(false);
        }
    }
    let cycles = if cpu.is_arm9() { if s { 3 } else { 1 } } else { arm7_mul_cycles_signed(rs, 1) };
    cpu.add_cycles_ci(bus, cycles);
}

/// ARM `MLA`.
pub fn a_mla<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rm = cpu.state().r[(instr & 0xF) as usize];
    let rs = cpu.state().r[((instr >> 8) & 0xF) as usize];
    let rn = cpu.state().r[((instr >> 12) & 0xF) as usize];
    let res = rm.wrapping_mul(rs).wrapping_add(rn);
    cpu.state_mut().r[((instr >> 16) & 0xF) as usize] = res;
    let s = (instr & (1 << 20)) != 0;
    if s {
        cpu.state_mut().set_nz((res & 0x8000_0000) != 0, res == 0);
        if !cpu.is_arm9() {
            cpu.state_mut().set_c(false);
        }
    }
    let cycles = if cpu.is_arm9() { if s { 3 } else { 1 } } else { arm7_mul_cycles_signed(rs, 2) };
    cpu.add_cycles_ci(bus, cycles);
}

/// ARM `UMULL`.
pub fn a_umull<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rm = cpu.state().r[(instr & 0xF) as usize];
    let rs = cpu.state().r[((instr >> 8) & 0xF) as usize];
    let res = u64::from(rm) * u64::from(rs);
    cpu.state_mut().r[((instr >> 12) & 0xF) as usize] = res as u32;
    cpu.state_mut().r[((instr >> 16) & 0xF) as usize] = (res >> 32) as u32;
    let s = (instr & (1 << 20)) != 0;
    if s {
        cpu.state_mut().set_nz((res >> 63) != 0, res == 0);
        if !cpu.is_arm9() {
            cpu.state_mut().set_c(false);
        }
    }
    let cycles =
        if cpu.is_arm9() { if s { 3 } else { 1 } } else { arm7_mul_cycles_unsigned(rs, 2) };
    cpu.add_cycles_ci(bus, cycles);
}

/// ARM `UMLAL`.
pub fn a_umlal<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rm = cpu.state().r[(instr & 0xF) as usize];
    let rs = cpu.state().r[((instr >> 8) & 0xF) as usize];
    let rd_lo = ((instr >> 12) & 0xF) as usize;
    let rd_hi = ((instr >> 16) & 0xF) as usize;
    let rd = u64::from(cpu.state().r[rd_lo]) | (u64::from(cpu.state().r[rd_hi]) << 32);
    let res = (u64::from(rm) * u64::from(rs)).wrapping_add(rd);
    cpu.state_mut().r[rd_lo] = res as u32;
    cpu.state_mut().r[rd_hi] = (res >> 32) as u32;
    let s = (instr & (1 << 20)) != 0;
    if s {
        cpu.state_mut().set_nz((res >> 63) != 0, res == 0);
        if !cpu.is_arm9() {
            cpu.state_mut().set_c(false);
        }
    }
    let cycles =
        if cpu.is_arm9() { if s { 3 } else { 1 } } else { arm7_mul_cycles_unsigned(rs, 2) };
    cpu.add_cycles_ci(bus, cycles);
}

/// ARM `SMULL`.
pub fn a_smull<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rm = cpu.state().r[(instr & 0xF) as usize];
    let rs = cpu.state().r[((instr >> 8) & 0xF) as usize];
    let res = (i64::from(rm as i32) * i64::from(rs as i32)) as u64;
    cpu.state_mut().r[((instr >> 12) & 0xF) as usize] = res as u32;
    cpu.state_mut().r[((instr >> 16) & 0xF) as usize] = (res >> 32) as u32;
    let s = (instr & (1 << 20)) != 0;
    if s {
        cpu.state_mut().set_nz((res >> 63) != 0, res == 0);
        if !cpu.is_arm9() {
            cpu.state_mut().set_c(false);
        }
    }
    let cycles = if cpu.is_arm9() { if s { 3 } else { 1 } } else { arm7_mul_cycles_signed(rs, 2) };
    cpu.add_cycles_ci(bus, cycles);
}

/// ARM `SMLAL`.
pub fn a_smlal<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rm = cpu.state().r[(instr & 0xF) as usize];
    let rs = cpu.state().r[((instr >> 8) & 0xF) as usize];
    let rd_lo = ((instr >> 12) & 0xF) as usize;
    let rd_hi = ((instr >> 16) & 0xF) as usize;
    let rd = (u64::from(cpu.state().r[rd_lo]) | (u64::from(cpu.state().r[rd_hi]) << 32)) as i64;
    let res = (i64::from(rm as i32) * i64::from(rs as i32)).wrapping_add(rd) as u64;
    cpu.state_mut().r[rd_lo] = res as u32;
    cpu.state_mut().r[rd_hi] = (res >> 32) as u32;
    let s = (instr & (1 << 20)) != 0;
    if s {
        cpu.state_mut().set_nz((res >> 63) != 0, res == 0);
        if !cpu.is_arm9() {
            cpu.state_mut().set_c(false);
        }
    }
    let cycles = if cpu.is_arm9() { if s { 3 } else { 1 } } else { arm7_mul_cycles_signed(rs, 2) };
    cpu.add_cycles_ci(bus, cycles);
}

/// ARMv5TE `SMLAxy`.
pub fn a_smlaxy<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    if !cpu.is_arm9() {
        return;
    }
    let instr = cpu.state().cur_instr;
    let mut rm = cpu.state().r[(instr & 0xF) as usize];
    let mut rs = cpu.state().r[((instr >> 8) & 0xF) as usize];
    let rn = cpu.state().r[((instr >> 12) & 0xF) as usize];
    if (instr & (1 << 5)) != 0 {
        rm >>= 16;
    }
    if (instr & (1 << 6)) != 0 {
        rs >>= 16;
    }
    let res_mul = (i32::from(rm as i16) * i32::from(rs as i16)) as u32;
    let res = res_mul.wrapping_add(rn);
    cpu.state_mut().r[((instr >> 16) & 0xF) as usize] = res;
    if overflow_add(res_mul, rn) {
        cpu.state_mut().cpsr |= 0x0800_0000;
    }
    cpu.add_cycles_c(bus);
}

/// ARMv5TE `SMLAWy`.
pub fn a_smlawy<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    if !cpu.is_arm9() {
        return;
    }
    let instr = cpu.state().cur_instr;
    let rm = cpu.state().r[(instr & 0xF) as usize];
    let mut rs = cpu.state().r[((instr >> 8) & 0xF) as usize];
    let rn = cpu.state().r[((instr >> 12) & 0xF) as usize];
    if (instr & (1 << 6)) != 0 {
        rs >>= 16;
    }
    let res_mul = ((i64::from(rm as i32) * i64::from(rs as i16)) >> 16) as u32;
    let res = res_mul.wrapping_add(rn);
    cpu.state_mut().r[((instr >> 16) & 0xF) as usize] = res;
    if overflow_add(res_mul, rn) {
        cpu.state_mut().cpsr |= 0x0800_0000;
    }
    cpu.add_cycles_c(bus);
}

/// ARMv5TE `SMULxy`.
pub fn a_smulxy<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    if !cpu.is_arm9() {
        return;
    }
    let instr = cpu.state().cur_instr;
    let mut rm = cpu.state().r[(instr & 0xF) as usize];
    let mut rs = cpu.state().r[((instr >> 8) & 0xF) as usize];
    if (instr & (1 << 5)) != 0 {
        rm >>= 16;
    }
    if (instr & (1 << 6)) != 0 {
        rs >>= 16;
    }
    let res = (i32::from(rm as i16) * i32::from(rs as i16)) as u32;
    cpu.state_mut().r[((instr >> 16) & 0xF) as usize] = res;
    cpu.add_cycles_c(bus);
}

/// ARMv5TE `SMULWy`.
pub fn a_smulwy<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    if !cpu.is_arm9() {
        return;
    }
    let instr = cpu.state().cur_instr;
    let rm = cpu.state().r[(instr & 0xF) as usize];
    let mut rs = cpu.state().r[((instr >> 8) & 0xF) as usize];
    if (instr & (1 << 6)) != 0 {
        rs >>= 16;
    }
    let res = ((i64::from(rm as i32) * i64::from(rs as i16)) >> 16) as u32;
    cpu.state_mut().r[((instr >> 16) & 0xF) as usize] = res;
    cpu.add_cycles_c(bus);
}

/// ARMv5TE `SMLALxy`.
pub fn a_smlalxy<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    if !cpu.is_arm9() {
        return;
    }
    let instr = cpu.state().cur_instr;
    let mut rm = cpu.state().r[(instr & 0xF) as usize];
    let mut rs = cpu.state().r[((instr >> 8) & 0xF) as usize];
    if (instr & (1 << 5)) != 0 {
        rm >>= 16;
    }
    if (instr & (1 << 6)) != 0 {
        rs >>= 16;
    }
    let rd_lo = ((instr >> 12) & 0xF) as usize;
    let rd_hi = ((instr >> 16) & 0xF) as usize;
    let rd = (u64::from(cpu.state().r[rd_lo]) | (u64::from(cpu.state().r[rd_hi]) << 32)) as i64;
    let res = (i64::from(rm as i16) * i64::from(rs as i16)).wrapping_add(rd) as u64;
    cpu.state_mut().r[rd_lo] = res as u32;
    cpu.state_mut().r[rd_hi] = (res >> 32) as u32;
    cpu.add_cycles_ci(bus, 1);
}

/// ARMv5 `CLZ`.
pub fn a_clz<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    if !cpu.is_arm9() {
        system::a_unk(cpu, bus);
        return;
    }
    let instr = cpu.state().cur_instr;
    let val = cpu.state().r[(instr & 0xF) as usize];
    cpu.state_mut().r[((instr >> 12) & 0xF) as usize] = val.leading_zeros();
    cpu.add_cycles_c(bus);
}

/// ARMv5TE `QADD`.
pub fn a_qadd<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    if !cpu.is_arm9() {
        system::a_unk(cpu, bus);
        return;
    }
    let instr = cpu.state().cur_instr;
    let rm = cpu.state().r[(instr & 0xF) as usize];
    let rn = cpu.state().r[((instr >> 16) & 0xF) as usize];
    let mut res = rm.wrapping_add(rn);
    if overflow_add(rm, rn) {
        res = if (res & 0x8000_0000) != 0 { 0x7FFF_FFFF } else { 0x8000_0000 };
        cpu.state_mut().cpsr |= 0x0800_0000;
    }
    cpu.state_mut().r[((instr >> 12) & 0xF) as usize] = res;
    cpu.add_cycles_c(bus);
}

/// ARMv5TE `QSUB`.
pub fn a_qsub<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    if !cpu.is_arm9() {
        system::a_unk(cpu, bus);
        return;
    }
    let instr = cpu.state().cur_instr;
    let rm = cpu.state().r[(instr & 0xF) as usize];
    let rn = cpu.state().r[((instr >> 16) & 0xF) as usize];
    let mut res = rm.wrapping_sub(rn);
    if overflow_sub(rm, rn) {
        res = if (res & 0x8000_0000) != 0 { 0x7FFF_FFFF } else { 0x8000_0000 };
        cpu.state_mut().cpsr |= 0x0800_0000;
    }
    cpu.state_mut().r[((instr >> 12) & 0xF) as usize] = res;
    cpu.add_cycles_c(bus);
}

/// ARMv5TE `QDADD`.
pub fn a_qdadd<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    if !cpu.is_arm9() {
        system::a_unk(cpu, bus);
        return;
    }
    let instr = cpu.state().cur_instr;
    let rm = cpu.state().r[(instr & 0xF) as usize];
    let mut rn = cpu.state().r[((instr >> 16) & 0xF) as usize];
    if overflow_add(rn, rn) {
        rn = if (rn & 0x8000_0000) != 0 { 0x8000_0000 } else { 0x7FFF_FFFF };
        cpu.state_mut().cpsr |= 0x0800_0000;
    } else {
        rn <<= 1;
    }
    let mut res = rm.wrapping_add(rn);
    if overflow_add(rm, rn) {
        res = if (res & 0x8000_0000) != 0 { 0x7FFF_FFFF } else { 0x8000_0000 };
        cpu.state_mut().cpsr |= 0x0800_0000;
    }
    cpu.state_mut().r[((instr >> 12) & 0xF) as usize] = res;
    cpu.add_cycles_c(bus);
}

/// ARMv5TE `QDSUB`.
pub fn a_qdsub<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    if !cpu.is_arm9() {
        system::a_unk(cpu, bus);
        return;
    }
    let instr = cpu.state().cur_instr;
    let rm = cpu.state().r[(instr & 0xF) as usize];
    let mut rn = cpu.state().r[((instr >> 16) & 0xF) as usize];
    if overflow_add(rn, rn) {
        rn = if (rn & 0x8000_0000) != 0 { 0x8000_0000 } else { 0x7FFF_FFFF };
        cpu.state_mut().cpsr |= 0x0800_0000;
    } else {
        rn <<= 1;
    }
    let mut res = rm.wrapping_sub(rn);
    if overflow_sub(rm, rn) {
        res = if (res & 0x8000_0000) != 0 { 0x7FFF_FFFF } else { 0x8000_0000 };
        cpu.state_mut().cpsr |= 0x0800_0000;
    }
    cpu.state_mut().r[((instr >> 12) & 0xF) as usize] = res;
    cpu.add_cycles_c(bus);
}

// ---- THUMB ALU ----

/// Thumb `LSL Rd, Rs, #imm`.
pub fn t_lsl_imm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let mut op = cpu.state().r[((instr >> 3) & 7) as usize];
    let s = (instr >> 6) & 0x1F;
    if s > 0 {
        cpu.state_mut().set_c((op & (1u32 << (32 - s))) != 0);
        op <<= s;
    }
    cpu.state_mut().r[(instr & 7) as usize] = op;
    cpu.state_mut().set_nz((op & 0x8000_0000) != 0, op == 0);
    cpu.add_cycles_c(bus);
}

/// Thumb `LSR Rd, Rs, #imm`.
pub fn t_lsr_imm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let mut op = cpu.state().r[((instr >> 3) & 7) as usize];
    let s = (instr >> 6) & 0x1F;
    if s == 0 {
        cpu.state_mut().set_c((op & 0x8000_0000) != 0);
        op = 0;
    } else {
        cpu.state_mut().set_c((op & (1u32 << (s - 1))) != 0);
        op >>= s;
    }
    cpu.state_mut().r[(instr & 7) as usize] = op;
    cpu.state_mut().set_nz((op & 0x8000_0000) != 0, op == 0);
    cpu.add_cycles_c(bus);
}

/// Thumb `ASR Rd, Rs, #imm`.
pub fn t_asr_imm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let mut op = cpu.state().r[((instr >> 3) & 7) as usize];
    let s = (instr >> 6) & 0x1F;
    if s == 0 {
        cpu.state_mut().set_c((op & 0x8000_0000) != 0);
        op = ((op as i32) >> 31) as u32;
    } else {
        cpu.state_mut().set_c((op & (1u32 << (s - 1))) != 0);
        op = ((op as i32) >> s) as u32;
    }
    cpu.state_mut().r[(instr & 7) as usize] = op;
    cpu.state_mut().set_nz((op & 0x8000_0000) != 0, op == 0);
    cpu.add_cycles_c(bus);
}

/// Thumb `ADD Rd, Rs, Rn`.
pub fn t_add_reg_<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let a = cpu.state().r[((instr >> 3) & 7) as usize];
    let b = cpu.state().r[((instr >> 6) & 7) as usize];
    let res = a.wrapping_add(b);
    cpu.state_mut().r[(instr & 7) as usize] = res;
    cpu.state_mut().set_nzcv(
        (res & 0x8000_0000) != 0,
        res == 0,
        carry_add(a, b),
        overflow_add(a, b),
    );
    cpu.add_cycles_c(bus);
}

/// Thumb `SUB Rd, Rs, Rn`.
pub fn t_sub_reg_<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let a = cpu.state().r[((instr >> 3) & 7) as usize];
    let b = cpu.state().r[((instr >> 6) & 7) as usize];
    let res = a.wrapping_sub(b);
    cpu.state_mut().r[(instr & 7) as usize] = res;
    cpu.state_mut().set_nzcv(
        (res & 0x8000_0000) != 0,
        res == 0,
        carry_sub(a, b),
        overflow_sub(a, b),
    );
    cpu.add_cycles_c(bus);
}

/// Thumb `ADD Rd, Rs, #imm3`.
pub fn t_add_imm_<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let a = cpu.state().r[((instr >> 3) & 7) as usize];
    let b = (instr >> 6) & 7;
    let res = a.wrapping_add(b);
    cpu.state_mut().r[(instr & 7) as usize] = res;
    cpu.state_mut().set_nzcv(
        (res & 0x8000_0000) != 0,
        res == 0,
        carry_add(a, b),
        overflow_add(a, b),
    );
    cpu.add_cycles_c(bus);
}

/// Thumb `SUB Rd, Rs, #imm3`.
pub fn t_sub_imm_<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let a = cpu.state().r[((instr >> 3) & 7) as usize];
    let b = (instr >> 6) & 7;
    let res = a.wrapping_sub(b);
    cpu.state_mut().r[(instr & 7) as usize] = res;
    cpu.state_mut().set_nzcv(
        (res & 0x8000_0000) != 0,
        res == 0,
        carry_sub(a, b),
        overflow_sub(a, b),
    );
    cpu.add_cycles_c(bus);
}

/// Thumb `MOV Rd, #imm8`.
pub fn t_mov_imm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let b = instr & 0xFF;
    cpu.state_mut().r[((instr >> 8) & 7) as usize] = b;
    cpu.state_mut().set_nz(false, b == 0);
    cpu.add_cycles_c(bus);
}

/// Thumb `CMP Rd, #imm8`.
pub fn t_cmp_imm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let a = cpu.state().r[((instr >> 8) & 7) as usize];
    let b = instr & 0xFF;
    let res = a.wrapping_sub(b);
    cpu.state_mut().set_nzcv(
        (res & 0x8000_0000) != 0,
        res == 0,
        carry_sub(a, b),
        overflow_sub(a, b),
    );
    cpu.add_cycles_c(bus);
}

/// Thumb `ADD Rd, #imm8`.
pub fn t_add_imm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rd = ((instr >> 8) & 7) as usize;
    let a = cpu.state().r[rd];
    let b = instr & 0xFF;
    let res = a.wrapping_add(b);
    cpu.state_mut().r[rd] = res;
    cpu.state_mut().set_nzcv(
        (res & 0x8000_0000) != 0,
        res == 0,
        carry_add(a, b),
        overflow_add(a, b),
    );
    cpu.add_cycles_c(bus);
}

/// Thumb `SUB Rd, #imm8`.
pub fn t_sub_imm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rd = ((instr >> 8) & 7) as usize;
    let a = cpu.state().r[rd];
    let b = instr & 0xFF;
    let res = a.wrapping_sub(b);
    cpu.state_mut().r[rd] = res;
    cpu.state_mut().set_nzcv(
        (res & 0x8000_0000) != 0,
        res == 0,
        carry_sub(a, b),
        overflow_sub(a, b),
    );
    cpu.add_cycles_c(bus);
}

/// Specialized Thumb register ALU operation (`010000xxxx`).
pub fn t_alu_reg_op<C: ArmCore, B: ArmBus, const OP: u8>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rd = (instr & 7) as usize;
    let rs = ((instr >> 3) & 7) as usize;
    let a = cpu.state().r[rd];
    let b = cpu.state().r[rs];

    match OP {
        0 => {
            let res = a & b;
            cpu.state_mut().r[rd] = res;
            cpu.state_mut().set_nz((res & 0x8000_0000) != 0, res == 0);
            cpu.add_cycles_c(bus);
        }
        1 => {
            let res = a ^ b;
            cpu.state_mut().r[rd] = res;
            cpu.state_mut().set_nz((res & 0x8000_0000) != 0, res == 0);
            cpu.add_cycles_c(bus);
        }
        2 => {
            let s = b & 0xFF;
            let mut val = a;
            if s > 31 {
                cpu.state_mut().set_c(s == 32 && (val & 1) != 0);
                val = 0;
            } else if s > 0 {
                cpu.state_mut().set_c((val & (1u32 << (32 - s))) != 0);
                val <<= s;
            }
            cpu.state_mut().r[rd] = val;
            cpu.state_mut().set_nz((val & 0x8000_0000) != 0, val == 0);
            cpu.add_cycles_ci(bus, 1);
        }
        3 => {
            let s = b & 0xFF;
            let mut val = a;
            if s > 31 {
                cpu.state_mut().set_c(s == 32 && (val & 0x8000_0000) != 0);
                val = 0;
            } else if s > 0 {
                cpu.state_mut().set_c((val & (1u32 << (s - 1))) != 0);
                val >>= s;
            }
            cpu.state_mut().r[rd] = val;
            cpu.state_mut().set_nz((val & 0x8000_0000) != 0, val == 0);
            cpu.add_cycles_ci(bus, 1);
        }
        4 => {
            let s = b & 0xFF;
            let mut val = a;
            if s > 31 {
                cpu.state_mut().set_c((val & 0x8000_0000) != 0);
                val = ((val as i32) >> 31) as u32;
            } else if s > 0 {
                cpu.state_mut().set_c((val & (1u32 << (s - 1))) != 0);
                val = ((val as i32) >> s) as u32;
            }
            cpu.state_mut().r[rd] = val;
            cpu.state_mut().set_nz((val & 0x8000_0000) != 0, val == 0);
            cpu.add_cycles_ci(bus, 1);
        }
        5 => {
            let carry = u32::from((cpu.state().cpsr & 0x2000_0000) != 0);
            let tmp = a.wrapping_add(b);
            let res = tmp.wrapping_add(carry);
            cpu.state_mut().r[rd] = res;
            cpu.state_mut().set_nzcv(
                (res & 0x8000_0000) != 0,
                res == 0,
                carry_add(a, b) || carry_add(tmp, carry),
                overflow_adc(a, b, carry),
            );
            cpu.add_cycles_c(bus);
        }
        6 => {
            let borrow = u32::from((cpu.state().cpsr & 0x2000_0000) == 0);
            let tmp = a.wrapping_sub(b);
            let res = tmp.wrapping_sub(borrow);
            cpu.state_mut().r[rd] = res;
            cpu.state_mut().set_nzcv(
                (res & 0x8000_0000) != 0,
                res == 0,
                carry_sub(a, b) && carry_sub(tmp, borrow),
                overflow_sbc(a, b, borrow),
            );
            cpu.add_cycles_c(bus);
        }
        7 => {
            let s = b & 0xFF;
            if s > 0 {
                cpu.state_mut().set_c((a & (1u32 << ((s - 1) & 31))) != 0);
            }
            let val = a.rotate_right(s & 0x1F);
            cpu.state_mut().r[rd] = val;
            cpu.state_mut().set_nz((val & 0x8000_0000) != 0, val == 0);
            cpu.add_cycles_ci(bus, 1);
        }
        8 => {
            let res = a & b;
            cpu.state_mut().set_nz((res & 0x8000_0000) != 0, res == 0);
            cpu.add_cycles_c(bus);
        }
        9 => {
            let res = b.wrapping_neg();
            cpu.state_mut().r[rd] = res;
            cpu.state_mut().set_nzcv(
                (res & 0x8000_0000) != 0,
                res == 0,
                carry_sub(0, b),
                overflow_sub(0, b),
            );
            cpu.add_cycles_c(bus);
        }
        10 => {
            let res = a.wrapping_sub(b);
            cpu.state_mut().set_nzcv(
                (res & 0x8000_0000) != 0,
                res == 0,
                carry_sub(a, b),
                overflow_sub(a, b),
            );
            cpu.add_cycles_c(bus);
        }
        11 => {
            let res = a.wrapping_add(b);
            cpu.state_mut().set_nzcv(
                (res & 0x8000_0000) != 0,
                res == 0,
                carry_add(a, b),
                overflow_add(a, b),
            );
            cpu.add_cycles_c(bus);
        }
        12 => {
            let res = a | b;
            cpu.state_mut().r[rd] = res;
            cpu.state_mut().set_nz((res & 0x8000_0000) != 0, res == 0);
            cpu.add_cycles_c(bus);
        }
        13 => {
            let res = a.wrapping_mul(b);
            cpu.state_mut().r[rd] = res;
            cpu.state_mut().set_nz((res & 0x8000_0000) != 0, res == 0);
            let cycles = if cpu.is_arm9() {
                3
            } else {
                cpu.state_mut().set_c(false);
                if (a & 0xFF00_0000) != 0 {
                    4
                } else if (a & 0x00FF_0000) != 0 {
                    3
                } else if (a & 0x0000_FF00) != 0 {
                    2
                } else {
                    1
                }
            };
            cpu.add_cycles_ci(bus, cycles);
        }
        14 => {
            let res = a & !b;
            cpu.state_mut().r[rd] = res;
            cpu.state_mut().set_nz((res & 0x8000_0000) != 0, res == 0);
            cpu.add_cycles_c(bus);
        }
        _ => {
            let res = !b;
            cpu.state_mut().r[rd] = res;
            cpu.state_mut().set_nz((res & 0x8000_0000) != 0, res == 0);
            cpu.add_cycles_c(bus);
        }
    }
}

/// Thumb `ADD` (high registers).
pub fn t_add_hireg<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rd = ((instr & 7) | ((instr >> 4) & 8)) as usize;
    let rs = ((instr >> 3) & 0xF) as usize;
    let res = cpu.state().r[rd].wrapping_add(cpu.state().r[rs]);
    cpu.add_cycles_c(bus);
    if rd == 15 {
        cpu.jump_to(bus, res | 1, false);
    } else {
        cpu.state_mut().r[rd] = res;
    }
}

/// Thumb `CMP` (high registers).
pub fn t_cmp_hireg<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rd = ((instr & 7) | ((instr >> 4) & 8)) as usize;
    let rs = ((instr >> 3) & 0xF) as usize;
    let a = cpu.state().r[rd];
    let b = cpu.state().r[rs];
    let res = a.wrapping_sub(b);
    cpu.state_mut().set_nzcv(
        (res & 0x8000_0000) != 0,
        res == 0,
        carry_sub(a, b),
        overflow_sub(a, b),
    );
    cpu.add_cycles_c(bus);
}

/// Thumb `MOV` (high registers).
pub fn t_mov_hireg<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let rd = ((instr & 7) | ((instr >> 4) & 8)) as usize;
    let rs = ((instr >> 3) & 0xF) as usize;
    let val = cpu.state().r[rs];
    cpu.add_cycles_c(bus);
    if rd == 15 {
        cpu.jump_to(bus, val | 1, false);
    } else {
        cpu.state_mut().r[rd] = val;
    }
}

/// Thumb `ADD Rd, PC, #imm`.
pub fn t_add_pcrel<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let val = (cpu.state().r[15] & !2).wrapping_add((instr & 0xFF) << 2);
    cpu.state_mut().r[((instr >> 8) & 7) as usize] = val;
    cpu.add_cycles_c(bus);
}

/// Thumb `ADD Rd, SP, #imm`.
pub fn t_add_sprel<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let val = cpu.state().r[13].wrapping_add((instr & 0xFF) << 2);
    cpu.state_mut().r[((instr >> 8) & 7) as usize] = val;
    cpu.add_cycles_c(bus);
}

/// Thumb `ADD/SUB SP, #imm`.
pub fn t_add_sp<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let off = (instr & 0x7F) << 2;
    let sp = cpu.state().r[13];
    cpu.state_mut().r[13] =
        if (instr & (1 << 7)) != 0 { sp.wrapping_sub(off) } else { sp.wrapping_add(off) };
    cpu.add_cycles_c(bus);
}
