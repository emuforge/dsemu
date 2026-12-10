//! ARM/Thumb system instructions (`MSR`, `MRS`, `MCR`, `MRC`, `SVC`, `UNK`).

use super::{ArmBus, ArmCore};

/// Undefined ARM instruction exception.
pub fn a_unk<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let old_cpsr = cpu.state().cpsr;
    let new_cpsr = (old_cpsr & !0xBF) | 0x9B;
    cpu.state_mut().cpsr = new_cpsr;
    cpu.update_mode(old_cpsr, new_cpsr, false);
    cpu.state_mut().r_und[2] = old_cpsr;
    let lr = cpu.state().r[15].wrapping_sub(4);
    cpu.state_mut().r[14] = lr;
    let vec = cpu.state().exception_base.wrapping_add(0x04);
    cpu.jump_to(bus, vec, false);
}

/// Undefined Thumb instruction exception.
pub fn t_unk<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let old_cpsr = cpu.state().cpsr;
    let new_cpsr = (old_cpsr & !0xBF) | 0x9B;
    cpu.state_mut().cpsr = new_cpsr;
    cpu.update_mode(old_cpsr, new_cpsr, false);
    cpu.state_mut().r_und[2] = old_cpsr;
    let lr = cpu.state().r[15].wrapping_sub(2);
    cpu.state_mut().r[14] = lr;
    let vec = cpu.state().exception_base.wrapping_add(0x04);
    cpu.jump_to(bus, vec, false);
}

fn msr_common<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &B, mut val: u32) {
    let instr = cpu.state().cur_instr;
    let write_spsr = (instr & (1 << 22)) != 0;

    let mut mask = 0u32;
    if (instr & (1 << 16)) != 0 {
        mask |= 0x0000_00FF;
    }
    if (instr & (1 << 17)) != 0 {
        mask |= 0x0000_FF00;
    }
    if (instr & (1 << 18)) != 0 {
        mask |= 0x00FF_0000;
    }
    if (instr & (1 << 19)) != 0 {
        mask |= 0xFF00_0000;
    }
    if !write_spsr {
        mask &= 0xFFFF_FFDF;
    }
    if (cpu.state().cpsr & 0x1F) == 0x10 {
        mask &= 0xFFFF_FF00;
    }
    val |= 0x0000_0010;

    if write_spsr {
        if let Some(spsr) = cpu.state_mut().spsr_mut() {
            *spsr = (*spsr & !mask) | (val & mask);
        }
    } else {
        let old = cpu.state().cpsr;
        let new = (old & !mask) | (val & mask);
        cpu.state_mut().cpsr = new;
        cpu.update_mode(old, new, false);
    }
    cpu.add_cycles_c(bus);
}

/// ARM `MSR` (immediate).
pub fn a_msr_imm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let val = (instr & 0xFF).rotate_right((instr >> 7) & 0x1E);
    msr_common(cpu, bus, val);
}

/// ARM `MSR` (register).
pub fn a_msr_reg<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let val = cpu.state().r[(instr & 0xF) as usize];
    msr_common(cpu, bus, val);
}

/// ARM `MRS`.
pub fn a_mrs<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let instr = cpu.state().cur_instr;
    let psr = if (instr & (1 << 22)) != 0 {
        cpu.state().spsr().unwrap_or(cpu.state().cpsr)
    } else {
        cpu.state().cpsr
    };
    let rd = ((instr >> 12) & 0xF) as usize;
    cpu.state_mut().r[rd] = psr;
    cpu.add_cycles_c(bus);
}

/// ARM `MCR` (coprocessor write).
pub fn a_mcr<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    if (cpu.state().cpsr & 0x1F) == 0x10 {
        a_unk(cpu, bus);
        return;
    }
    let instr = cpu.state().cur_instr;
    let cp = (instr >> 8) & 0xF;
    let cn = (instr >> 16) & 0xF;
    let cm = instr & 0xF;
    let cpinfo = (instr >> 5) & 0x7;

    if cpu.is_arm9() && cp == 15 {
        let val = cpu.state().r[((instr >> 12) & 0xF) as usize];
        cpu.cp15_write(bus, (cn << 8) | (cm << 4) | cpinfo, val);
    } else if !cpu.is_arm9() && cp == 14 {
        // ARM7 debug coprocessor p14: ignored.
    } else {
        a_unk(cpu, bus);
        return;
    }
    cpu.add_cycles_ci(bus, 2);
}

/// ARM `MRC` (coprocessor read).
pub fn a_mrc<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    if (cpu.state().cpsr & 0x1F) == 0x10 {
        a_unk(cpu, bus);
        return;
    }
    let instr = cpu.state().cur_instr;
    let cp = (instr >> 8) & 0xF;
    let cn = (instr >> 16) & 0xF;
    let cm = instr & 0xF;
    let cpinfo = (instr >> 5) & 0x7;

    if cpu.is_arm9() && cp == 15 {
        let val = cpu.cp15_read((cn << 8) | (cm << 4) | cpinfo);
        let rd = ((instr >> 12) & 0xF) as usize;
        cpu.state_mut().r[rd] = val;
    } else if !cpu.is_arm9() && cp == 14 {
        // ARM7 debug coprocessor p14: ignored.
    } else {
        a_unk(cpu, bus);
        return;
    }
    cpu.add_cycles_ci(bus, 3);
}

/// ARM `SVC` / `SWI`.
pub fn a_svc<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let old_cpsr = cpu.state().cpsr;
    let new_cpsr = (old_cpsr & !0xBF) | 0x93;
    cpu.state_mut().cpsr = new_cpsr;
    cpu.update_mode(old_cpsr, new_cpsr, false);
    cpu.state_mut().r_svc[2] = old_cpsr;
    let lr = cpu.state().r[15].wrapping_sub(4);
    cpu.state_mut().r[14] = lr;
    let vec = cpu.state().exception_base.wrapping_add(0x08);
    cpu.jump_to(bus, vec, false);
}

/// Thumb `SVC` / `SWI`.
pub fn t_svc<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B) {
    let old_cpsr = cpu.state().cpsr;
    let new_cpsr = (old_cpsr & !0xBF) | 0x93;
    cpu.state_mut().cpsr = new_cpsr;
    cpu.update_mode(old_cpsr, new_cpsr, false);
    cpu.state_mut().r_svc[2] = old_cpsr;
    let lr = cpu.state().r[15].wrapping_sub(2);
    cpu.state_mut().r[14] = lr;
    let vec = cpu.state().exception_base.wrapping_add(0x08);
    cpu.jump_to(bus, vec, false);
}
