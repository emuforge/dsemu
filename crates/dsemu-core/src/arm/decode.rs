//! ARM and Thumb instruction decoders matching melonDS (`ARM_InstrTable.h`).

use super::{ArmBus, ArmCore, alu, branch, load_store, system};

/// Dispatches an ARM instruction from `icode = ((instr >> 4) & 0xF) | ((instr >> 16) & 0xFF0)`.
#[inline]
pub fn exec_arm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B, icode: u32) {
    let hi = icode >> 9; // bits 27..25
    match hi {
        0 => {
            // Data processing (reg), Multiply, SWP, Halfword/Doubleword, Misc
            let low4 = icode & 0xF;
            let op_hi = (icode >> 4) & 0x1F; // bits 24..20

            // Bits 7=1, 4=1 -> Multiply / SWP / Halfword / Doubleword
            if (low4 & 0x9) == 0x9 {
                let op2 = (low4 >> 1) & 0x3; // bits 6..5
                if op2 == 0 {
                    // Multiply or SWP
                    match op_hi {
                        0x00 | 0x01 => alu::a_mul(cpu, bus),
                        0x02 | 0x03 => alu::a_mla(cpu, bus),
                        0x08 | 0x09 => alu::a_umull(cpu, bus),
                        0x0A | 0x0B => alu::a_umlal(cpu, bus),
                        0x0C | 0x0D => alu::a_smull(cpu, bus),
                        0x0E | 0x0F => alu::a_smlal(cpu, bus),
                        0x10 => load_store::a_swp(cpu, bus),
                        0x14 => load_store::a_swpb(cpu, bus),
                        _ => system::a_unk(cpu, bus),
                    }
                } else {
                    // Halfword / Signed Byte / Doubleword load-store
                    // Post-indexed with W=1 is undefined in ARM_InstrTable.h.
                    let is_pre = (op_hi & 0x10) != 0;
                    let is_wb = (op_hi & 0x02) != 0;
                    if !is_pre && is_wb {
                        system::a_unk(cpu, bus);
                    } else {
                        load_store::a_hd_ldrstr(cpu, bus);
                    }
                }
                return;
            }

            // Miscellaneous instructions when bits 24..23 == 10 and bit 20 == 0
            if (op_hi & 0x19) == 0x10 {
                match (op_hi, low4) {
                    (0x10 | 0x14, 0x0) => system::a_mrs(cpu, bus),
                    (0x12 | 0x16, 0x0) => system::a_msr_reg(cpu, bus),
                    (0x12, 0x1) => branch::a_bx(cpu, bus),
                    (0x12, 0x3) => branch::a_blx_reg(cpu, bus),
                    (0x16, 0x1) => alu::a_clz(cpu, bus),
                    (0x10, 0x5) => alu::a_qadd(cpu, bus),
                    (0x12, 0x5) => alu::a_qsub(cpu, bus),
                    (0x14, 0x5) => alu::a_qdadd(cpu, bus),
                    (0x16, 0x5) => alu::a_qdsub(cpu, bus),
                    (0x10, 0x8 | 0xA | 0xC | 0xE) => alu::a_smlaxy(cpu, bus),
                    (0x12, 0x8 | 0xC) => alu::a_smlawy(cpu, bus),
                    (0x12, 0xA | 0xE) => alu::a_smulwy(cpu, bus),
                    (0x14, 0x8 | 0xA | 0xC | 0xE) => alu::a_smlalxy(cpu, bus),
                    (0x16, 0x8 | 0xA | 0xC | 0xE) => alu::a_smulxy(cpu, bus),
                    _ => system::a_unk(cpu, bus),
                }
                return;
            }

            // Standard register-shifted / immediate-shifted ALU op
            alu::a_alu(cpu, bus);
        }
        1 => {
            // Data processing (immediate) & MSR immediate
            let op_hi = (icode >> 4) & 0x1F;
            if op_hi == 0x12 || op_hi == 0x16 {
                system::a_msr_imm(cpu, bus);
            } else if op_hi == 0x10 || op_hi == 0x14 {
                system::a_unk(cpu, bus);
            } else {
                alu::a_alu(cpu, bus);
            }
        }
        2 => {
            // LDR / STR / LDRB / STRB (immediate)
            load_store::a_wb_ldrstr(cpu, bus);
        }
        3 => {
            // LDR / STR / LDRB / STRB (register) or Undefined (bit 4 == 1)
            if (icode & 1) != 0 {
                system::a_unk(cpu, bus);
            } else {
                load_store::a_wb_ldrstr(cpu, bus);
            }
        }
        4 => {
            // LDM / STM
            if (icode & (1 << 4)) != 0 {
                load_store::a_ldm(cpu, bus);
            } else {
                load_store::a_stm(cpu, bus);
            }
        }
        5 => {
            // B / BL
            if (icode & (1 << 8)) != 0 {
                branch::a_bl(cpu, bus);
            } else {
                branch::a_b(cpu, bus);
            }
        }
        6 => {
            // Coprocessor data transfer (unsupported on DS)
            system::a_unk(cpu, bus);
        }
        _ => {
            // Coprocessor register transfer (MCR/MRC) or SVC
            if (icode & (1 << 8)) != 0 {
                system::a_svc(cpu, bus);
            } else if (icode & 1) != 0 {
                if (icode & (1 << 4)) != 0 {
                    system::a_mrc(cpu, bus);
                } else {
                    system::a_mcr(cpu, bus);
                }
            } else {
                system::a_unk(cpu, bus);
            }
        }
    }
}

/// Dispatches a Thumb instruction from `icode = (instr >> 6) & 0x3FF`.
#[inline]
pub fn exec_thumb<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B, icode: u32) {
    match icode >> 4 {
        0x00 | 0x01 => alu::t_lsl_imm(cpu, bus),
        0x02 | 0x03 => alu::t_lsr_imm(cpu, bus),
        0x04 | 0x05 => alu::t_asr_imm(cpu, bus),
        0x06 => {
            if (icode & 8) == 0 {
                alu::t_add_reg_(cpu, bus);
            } else {
                alu::t_sub_reg_(cpu, bus);
            }
        }
        0x07 => {
            if (icode & 8) == 0 {
                alu::t_add_imm_(cpu, bus);
            } else {
                alu::t_sub_imm_(cpu, bus);
            }
        }
        0x08 | 0x09 => alu::t_mov_imm(cpu, bus),
        0x0A | 0x0B => alu::t_cmp_imm(cpu, bus),
        0x0C | 0x0D => alu::t_add_imm(cpu, bus),
        0x0E | 0x0F => alu::t_sub_imm(cpu, bus),
        0x10 => alu::t_alu_reg(cpu, bus),
        0x11 => match (icode >> 2) & 3 {
            0 => alu::t_add_hireg(cpu, bus),
            1 => alu::t_cmp_hireg(cpu, bus),
            2 => alu::t_mov_hireg(cpu, bus),
            _ => {
                if (icode & 2) == 0 {
                    branch::t_bx(cpu, bus);
                } else {
                    branch::t_blx_reg(cpu, bus);
                }
            }
        },
        0x12 | 0x13 => load_store::t_ldr_pcrel(cpu, bus),
        0x14 => {
            if (icode & 8) == 0 {
                load_store::t_str_reg(cpu, bus);
            } else {
                load_store::t_strh_reg(cpu, bus);
            }
        }
        0x15 => {
            if (icode & 8) == 0 {
                load_store::t_strb_reg(cpu, bus);
            } else {
                load_store::t_ldrsb_reg(cpu, bus);
            }
        }
        0x16 => {
            if (icode & 8) == 0 {
                load_store::t_ldr_reg(cpu, bus);
            } else {
                load_store::t_ldrh_reg(cpu, bus);
            }
        }
        0x17 => {
            if (icode & 8) == 0 {
                load_store::t_ldrb_reg(cpu, bus);
            } else {
                load_store::t_ldrsh_reg(cpu, bus);
            }
        }
        0x18 | 0x19 => load_store::t_str_imm(cpu, bus),
        0x1A | 0x1B => load_store::t_ldr_imm(cpu, bus),
        0x1C | 0x1D => load_store::t_strb_imm(cpu, bus),
        0x1E | 0x1F => load_store::t_ldrb_imm(cpu, bus),
        0x20 | 0x21 => load_store::t_strh_imm(cpu, bus),
        0x22 | 0x23 => load_store::t_ldrh_imm(cpu, bus),
        0x24 | 0x25 => load_store::t_str_sprel(cpu, bus),
        0x26 | 0x27 => load_store::t_ldr_sprel(cpu, bus),
        0x28 | 0x29 => alu::t_add_pcrel(cpu, bus),
        0x2A | 0x2B => alu::t_add_sprel(cpu, bus),
        0x2C => {
            if (icode & 0xC) == 0 {
                alu::t_add_sp(cpu, bus);
            } else {
                system::t_unk(cpu, bus);
            }
        }
        0x2D => {
            if (icode & 8) == 0 {
                load_store::t_push(cpu, bus);
            } else {
                system::t_unk(cpu, bus);
            }
        }
        0x2E => system::t_unk(cpu, bus),
        0x2F => {
            if (icode & 8) == 0 {
                load_store::t_pop(cpu, bus);
            } else {
                system::t_unk(cpu, bus);
            }
        }
        0x30 | 0x31 => load_store::t_stmia(cpu, bus),
        0x32 | 0x33 => load_store::t_ldmia(cpu, bus),
        0x34..=0x36 => branch::t_bcond(cpu, bus),
        0x37 => {
            let sub = (icode >> 2) & 3;
            match sub {
                0 | 1 => branch::t_bcond(cpu, bus),
                2 => system::t_unk(cpu, bus),
                _ => system::t_svc(cpu, bus),
            }
        }
        0x38 | 0x39 => branch::t_b(cpu, bus),
        0x3A | 0x3B => branch::t_bl_long_2(cpu, bus),
        0x3C | 0x3D => branch::t_bl_long_1(cpu, bus),
        _ => branch::t_bl_long_2(cpu, bus),
    }
}
