//! ARM and Thumb branch instructions (`B`, `BL`, `BX`, `BLX`).

use super::{ArmBus, ArmCore, system};

/// ARM `B` (branch).
pub fn a_b<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let offset = ((cpu.state().cur_instr << 8) as i32) >> 6;
    let target = cpu.state().r[15].wrapping_add(offset as u32);
    cpu.jump_to(bus, target, false);
}

/// ARM `BL` (branch with link).
pub fn a_bl<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let offset = ((cpu.state().cur_instr << 8) as i32) >> 6;
    let pc = cpu.state().r[15];
    cpu.state_mut().r[14] = pc.wrapping_sub(4);
    let target = pc.wrapping_add(offset as u32);
    cpu.jump_to(bus, target, false);
}

/// ARMv5 `BLX <imm>` (unconditional branch with link and switch to Thumb).
pub fn a_blx_imm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let mut offset = ((instr << 8) as i32) >> 6;
    if (instr & 0x0100_0000) != 0 {
        offset += 2;
    }
    let pc = cpu.state().r[15];
    cpu.state_mut().r[14] = pc.wrapping_sub(4);
    let target = pc.wrapping_add(offset as u32).wrapping_add(1);
    cpu.jump_to(bus, target, false);
}

/// ARM `BX Rm`.
pub fn a_bx<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let target = cpu.state().r[(cpu.state().cur_instr & 0xF) as usize];
    cpu.jump_to(bus, target, false);
}

/// ARMv5 `BLX Rm`.
pub fn a_blx_reg<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let lr = cpu.state().r[15].wrapping_sub(4);
    let target = cpu.state().r[(cpu.state().cur_instr & 0xF) as usize];
    cpu.jump_to(bus, target, false);
    cpu.state_mut().r[14] = lr;
}

/// Thumb conditional branch `B<cond>`.
pub fn t_bcond<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    if cpu.state().check_condition((instr >> 8) & 0xF) {
        let offset = ((instr << 24) as i32) >> 23;
        let target = cpu.state().r[15].wrapping_add(offset as u32).wrapping_add(1);
        cpu.jump_to(bus, target, false);
    } else {
        cpu.add_cycles_c(bus);
    }
}

/// Thumb `BX Rm`.
pub fn t_bx<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let target = cpu.state().r[((cpu.state().cur_instr >> 3) & 0xF) as usize];
    cpu.jump_to(bus, target, false);
}

/// Thumb `BLX Rm` (ARM9 only).
pub fn t_blx_reg<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    if !cpu.is_arm9() {
        return;
    }
    let lr = cpu.state().r[15].wrapping_sub(1);
    let target = cpu.state().r[((cpu.state().cur_instr >> 3) & 0xF) as usize];
    cpu.jump_to(bus, target, false);
    cpu.state_mut().r[14] = lr;
}

/// Thumb unconditional branch `B`.
pub fn t_b<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let offset = (((cpu.state().cur_instr & 0x7FF) << 21) as i32) >> 20;
    let target = cpu.state().r[15].wrapping_add(offset as u32).wrapping_add(1);
    cpu.jump_to(bus, target, false);
}

/// Thumb `BL` / `BLX` prefix (first half).
pub fn t_bl_long_1<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let offset = (((cpu.state().cur_instr & 0x7FF) << 21) as i32) >> 9;
    let pc = cpu.state().r[15];
    cpu.state_mut().r[14] = pc.wrapping_add(offset as u32);
    cpu.add_cycles_c(bus);
}

/// Thumb `BL` / `BLX` suffix (second half).
pub fn t_bl_long_2<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let offset = (instr & 0x7FF) << 1;
    let mut pc = cpu.state().r[14].wrapping_add(offset);

    if !cpu.is_arm9() || (instr & (1 << 12)) != 0 {
        pc |= 1;
    } else {
        if (instr & 1) != 0 {
            system::t_unk(cpu, bus);
            return;
        }
        pc &= !1;
    }

    let lr = cpu.state().r[15].wrapping_sub(2) | 1;
    cpu.state_mut().r[14] = lr;
    cpu.jump_to(bus, pc, false);
}
