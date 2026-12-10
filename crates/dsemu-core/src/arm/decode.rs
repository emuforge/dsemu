//! Compile-time ARM (4096-entry) and Thumb (1024-entry) instruction dispatch tables
//! matching melonDS (`ARM_InstrTable.h`).

use core::marker::PhantomData;

use super::{ArmBus, ArmCore, alu, branch, load_store, system};

type Handler<C, B> = fn(&mut C, &mut B);

const fn arm_alu_imm_fn<C: ArmCore, B: ArmBus>(op: u32, s: bool) -> Handler<C, B> {
    macro_rules! sel {
        ($op:literal) => {
            if s { alu::a_alu_imm::<C, B, $op, true> } else { alu::a_alu_imm::<C, B, $op, false> }
        };
    }
    match op {
        0 => sel!(0),
        1 => sel!(1),
        2 => sel!(2),
        3 => sel!(3),
        4 => sel!(4),
        5 => sel!(5),
        6 => sel!(6),
        7 => sel!(7),
        8 => sel!(8),
        9 => sel!(9),
        10 => sel!(10),
        11 => sel!(11),
        12 => sel!(12),
        13 => sel!(13),
        14 => sel!(14),
        _ => sel!(15),
    }
}

const fn arm_alu_reg_imm_shift<C: ArmCore, B: ArmBus, const OP: u8, const S: bool>(
    shift: u32,
) -> Handler<C, B> {
    match shift {
        0 => alu::a_alu_reg_imm::<C, B, OP, S, 0>,
        1 => alu::a_alu_reg_imm::<C, B, OP, S, 1>,
        2 => alu::a_alu_reg_imm::<C, B, OP, S, 2>,
        _ => alu::a_alu_reg_imm::<C, B, OP, S, 3>,
    }
}

const fn arm_alu_reg_imm_fn<C: ArmCore, B: ArmBus>(op: u32, s: bool, shift: u32) -> Handler<C, B> {
    macro_rules! sel {
        ($op:literal) => {
            if s {
                arm_alu_reg_imm_shift::<C, B, $op, true>(shift)
            } else {
                arm_alu_reg_imm_shift::<C, B, $op, false>(shift)
            }
        };
    }
    match op {
        0 => sel!(0),
        1 => sel!(1),
        2 => sel!(2),
        3 => sel!(3),
        4 => sel!(4),
        5 => sel!(5),
        6 => sel!(6),
        7 => sel!(7),
        8 => sel!(8),
        9 => sel!(9),
        10 => sel!(10),
        11 => sel!(11),
        12 => sel!(12),
        13 => sel!(13),
        14 => sel!(14),
        _ => sel!(15),
    }
}

const fn arm_alu_reg_reg_fn<C: ArmCore, B: ArmBus>(op: u32, s: bool) -> Handler<C, B> {
    macro_rules! sel {
        ($op:literal) => {
            if s {
                alu::a_alu_reg_reg::<C, B, $op, true>
            } else {
                alu::a_alu_reg_reg::<C, B, $op, false>
            }
        };
    }
    match op {
        0 => sel!(0),
        1 => sel!(1),
        2 => sel!(2),
        3 => sel!(3),
        4 => sel!(4),
        5 => sel!(5),
        6 => sel!(6),
        7 => sel!(7),
        8 => sel!(8),
        9 => sel!(9),
        10 => sel!(10),
        11 => sel!(11),
        12 => sel!(12),
        13 => sel!(13),
        14 => sel!(14),
        _ => sel!(15),
    }
}

const fn arm_wb_ldrstr_fn<C: ArmCore, B: ArmBus, const IS_REG: bool>(flags: u32) -> Handler<C, B> {
    macro_rules! pick {
        ($load:literal, $byte:literal, $pre:literal, $up:literal, $wb:literal) => {
            if IS_REG {
                load_store::a_wb_ldrstr_reg::<C, B, $load, $byte, $pre, $up, $wb>
            } else {
                load_store::a_wb_ldrstr_imm::<C, B, $load, $byte, $pre, $up, $wb>
            }
        };
    }
    // flags = (icode >> 4) & 0x1F = [P(4), U(3), B(2), W(1), L(0)]
    match flags {
        0x00 => pick!(false, false, false, false, false),
        0x01 => pick!(true, false, false, false, false),
        0x02 => pick!(false, false, false, false, true),
        0x03 => pick!(true, false, false, false, true),
        0x04 => pick!(false, true, false, false, false),
        0x05 => pick!(true, true, false, false, false),
        0x06 => pick!(false, true, false, false, true),
        0x07 => pick!(true, true, false, false, true),
        0x08 => pick!(false, false, false, true, false),
        0x09 => pick!(true, false, false, true, false),
        0x0A => pick!(false, false, false, true, true),
        0x0B => pick!(true, false, false, true, true),
        0x0C => pick!(false, true, false, true, false),
        0x0D => pick!(true, true, false, true, false),
        0x0E => pick!(false, true, false, true, true),
        0x0F => pick!(true, true, false, true, true),
        0x10 => pick!(false, false, true, false, false),
        0x11 => pick!(true, false, true, false, false),
        0x12 => pick!(false, false, true, false, true),
        0x13 => pick!(true, false, true, false, true),
        0x14 => pick!(false, true, true, false, false),
        0x15 => pick!(true, true, true, false, false),
        0x16 => pick!(false, true, true, false, true),
        0x17 => pick!(true, true, true, false, true),
        0x18 => pick!(false, false, true, true, false),
        0x19 => pick!(true, false, true, true, false),
        0x1A => pick!(false, false, true, true, true),
        0x1B => pick!(true, false, true, true, true),
        0x1C => pick!(false, true, true, true, false),
        0x1D => pick!(true, true, true, true, false),
        0x1E => pick!(false, true, true, true, true),
        _ => pick!(true, true, true, true, true),
    }
}

const fn arm_hd_ldrstr_fn<C: ArmCore, B: ArmBus>(
    is_load: bool,
    op2: u32,
    is_imm: bool,
) -> Handler<C, B> {
    match (is_load, op2, is_imm) {
        (false, 1, false) => load_store::a_hd_ldrstr_op::<C, B, false, 1, false>,
        (false, 1, true) => load_store::a_hd_ldrstr_op::<C, B, false, 1, true>,
        (false, 2, false) => load_store::a_hd_ldrstr_op::<C, B, false, 2, false>,
        (false, 2, true) => load_store::a_hd_ldrstr_op::<C, B, false, 2, true>,
        (false, 3, false) => load_store::a_hd_ldrstr_op::<C, B, false, 3, false>,
        (false, 3, true) => load_store::a_hd_ldrstr_op::<C, B, false, 3, true>,
        (true, 1, false) => load_store::a_hd_ldrstr_op::<C, B, true, 1, false>,
        (true, 1, true) => load_store::a_hd_ldrstr_op::<C, B, true, 1, true>,
        (true, 2, false) => load_store::a_hd_ldrstr_op::<C, B, true, 2, false>,
        (true, 2, true) => load_store::a_hd_ldrstr_op::<C, B, true, 2, true>,
        (true, 3, false) => load_store::a_hd_ldrstr_op::<C, B, true, 3, false>,
        _ => load_store::a_hd_ldrstr_op::<C, B, true, 3, true>,
    }
}

const fn decode_arm_entry<C: ArmCore, B: ArmBus>(icode: u32) -> Handler<C, B> {
    let hi = icode >> 9; // bits 27..25
    match hi {
        0 => {
            let low4 = icode & 0xF;
            let op_hi = (icode >> 4) & 0x1F; // bits 24..20

            if (low4 & 0x9) == 0x9 {
                let op2 = (low4 >> 1) & 0x3;
                if op2 == 0 {
                    match op_hi {
                        0x00 | 0x01 => alu::a_mul::<C, B>,
                        0x02 | 0x03 => alu::a_mla::<C, B>,
                        0x08 | 0x09 => alu::a_umull::<C, B>,
                        0x0A | 0x0B => alu::a_umlal::<C, B>,
                        0x0C | 0x0D => alu::a_smull::<C, B>,
                        0x0E | 0x0F => alu::a_smlal::<C, B>,
                        0x10 => load_store::a_swp::<C, B>,
                        0x14 => load_store::a_swpb::<C, B>,
                        _ => system::a_unk::<C, B>,
                    }
                } else {
                    let is_pre = (op_hi & 0x10) != 0;
                    let is_wb = (op_hi & 0x02) != 0;
                    if !is_pre && is_wb {
                        system::a_unk::<C, B>
                    } else {
                        let is_load = (op_hi & 0x01) != 0;
                        let is_imm = (op_hi & 0x04) != 0;
                        arm_hd_ldrstr_fn::<C, B>(is_load, op2, is_imm)
                    }
                }
            } else if (op_hi & 0x19) == 0x10 {
                match (op_hi, low4) {
                    (0x10 | 0x14, 0x0) => system::a_mrs::<C, B>,
                    (0x12 | 0x16, 0x0) => system::a_msr_reg::<C, B>,
                    (0x12, 0x1) => branch::a_bx::<C, B>,
                    (0x12, 0x3) => branch::a_blx_reg::<C, B>,
                    (0x16, 0x1) => alu::a_clz::<C, B>,
                    (0x10, 0x5) => alu::a_qadd::<C, B>,
                    (0x12, 0x5) => alu::a_qsub::<C, B>,
                    (0x14, 0x5) => alu::a_qdadd::<C, B>,
                    (0x16, 0x5) => alu::a_qdsub::<C, B>,
                    (0x10, 0x8 | 0xA | 0xC | 0xE) => alu::a_smlaxy::<C, B>,
                    (0x12, 0x8 | 0xC) => alu::a_smlawy::<C, B>,
                    (0x12, 0xA | 0xE) => alu::a_smulwy::<C, B>,
                    (0x14, 0x8 | 0xA | 0xC | 0xE) => alu::a_smlalxy::<C, B>,
                    (0x16, 0x8 | 0xA | 0xC | 0xE) => alu::a_smulxy::<C, B>,
                    _ => system::a_unk::<C, B>,
                }
            } else {
                let op = op_hi >> 1;
                let s = (op_hi & 1) != 0;
                if (low4 & 1) == 0 {
                    arm_alu_reg_imm_fn::<C, B>(op, s, (low4 >> 1) & 3)
                } else {
                    arm_alu_reg_reg_fn::<C, B>(op, s)
                }
            }
        }
        1 => {
            let op_hi = (icode >> 4) & 0x1F;
            if op_hi == 0x12 || op_hi == 0x16 {
                system::a_msr_imm::<C, B>
            } else if op_hi == 0x10 || op_hi == 0x14 {
                system::a_unk::<C, B>
            } else {
                arm_alu_imm_fn::<C, B>(op_hi >> 1, (op_hi & 1) != 0)
            }
        }
        2 => arm_wb_ldrstr_fn::<C, B, false>((icode >> 4) & 0x1F),
        3 => {
            if (icode & 1) != 0 {
                system::a_unk::<C, B>
            } else {
                arm_wb_ldrstr_fn::<C, B, true>((icode >> 4) & 0x1F)
            }
        }
        4 => {
            if (icode & (1 << 4)) != 0 {
                load_store::a_ldm::<C, B>
            } else {
                load_store::a_stm::<C, B>
            }
        }
        5 => {
            if (icode & (1 << 8)) != 0 {
                branch::a_bl::<C, B>
            } else {
                branch::a_b::<C, B>
            }
        }
        6 => system::a_unk::<C, B>,
        _ => {
            if (icode & (1 << 8)) != 0 {
                system::a_svc::<C, B>
            } else if (icode & 1) != 0 {
                if (icode & (1 << 4)) != 0 { system::a_mrc::<C, B> } else { system::a_mcr::<C, B> }
            } else {
                system::a_unk::<C, B>
            }
        }
    }
}

const fn thumb_alu_reg_fn<C: ArmCore, B: ArmBus>(op: u32) -> Handler<C, B> {
    match op {
        0 => alu::t_alu_reg_op::<C, B, 0>,
        1 => alu::t_alu_reg_op::<C, B, 1>,
        2 => alu::t_alu_reg_op::<C, B, 2>,
        3 => alu::t_alu_reg_op::<C, B, 3>,
        4 => alu::t_alu_reg_op::<C, B, 4>,
        5 => alu::t_alu_reg_op::<C, B, 5>,
        6 => alu::t_alu_reg_op::<C, B, 6>,
        7 => alu::t_alu_reg_op::<C, B, 7>,
        8 => alu::t_alu_reg_op::<C, B, 8>,
        9 => alu::t_alu_reg_op::<C, B, 9>,
        10 => alu::t_alu_reg_op::<C, B, 10>,
        11 => alu::t_alu_reg_op::<C, B, 11>,
        12 => alu::t_alu_reg_op::<C, B, 12>,
        13 => alu::t_alu_reg_op::<C, B, 13>,
        14 => alu::t_alu_reg_op::<C, B, 14>,
        _ => alu::t_alu_reg_op::<C, B, 15>,
    }
}

const fn decode_thumb_entry<C: ArmCore, B: ArmBus>(icode: u32) -> Handler<C, B> {
    match icode >> 4 {
        0x00 | 0x01 => alu::t_lsl_imm::<C, B>,
        0x02 | 0x03 => alu::t_lsr_imm::<C, B>,
        0x04 | 0x05 => alu::t_asr_imm::<C, B>,
        0x06 => {
            if (icode & 8) == 0 {
                alu::t_add_reg_::<C, B>
            } else {
                alu::t_sub_reg_::<C, B>
            }
        }
        0x07 => {
            if (icode & 8) == 0 {
                alu::t_add_imm_::<C, B>
            } else {
                alu::t_sub_imm_::<C, B>
            }
        }
        0x08 | 0x09 => alu::t_mov_imm::<C, B>,
        0x0A | 0x0B => alu::t_cmp_imm::<C, B>,
        0x0C | 0x0D => alu::t_add_imm::<C, B>,
        0x0E | 0x0F => alu::t_sub_imm::<C, B>,
        0x10 => thumb_alu_reg_fn::<C, B>(icode & 0xF),
        0x11 => match (icode >> 2) & 3 {
            0 => alu::t_add_hireg::<C, B>,
            1 => alu::t_cmp_hireg::<C, B>,
            2 => alu::t_mov_hireg::<C, B>,
            _ => {
                if (icode & 2) == 0 {
                    branch::t_bx::<C, B>
                } else {
                    branch::t_blx_reg::<C, B>
                }
            }
        },
        0x12 | 0x13 => load_store::t_ldr_pcrel::<C, B>,
        0x14 => {
            if (icode & 8) == 0 {
                load_store::t_str_reg::<C, B>
            } else {
                load_store::t_strh_reg::<C, B>
            }
        }
        0x15 => {
            if (icode & 8) == 0 {
                load_store::t_strb_reg::<C, B>
            } else {
                load_store::t_ldrsb_reg::<C, B>
            }
        }
        0x16 => {
            if (icode & 8) == 0 {
                load_store::t_ldr_reg::<C, B>
            } else {
                load_store::t_ldrh_reg::<C, B>
            }
        }
        0x17 => {
            if (icode & 8) == 0 {
                load_store::t_ldrb_reg::<C, B>
            } else {
                load_store::t_ldrsh_reg::<C, B>
            }
        }
        0x18 | 0x19 => load_store::t_str_imm::<C, B>,
        0x1A | 0x1B => load_store::t_ldr_imm::<C, B>,
        0x1C | 0x1D => load_store::t_strb_imm::<C, B>,
        0x1E | 0x1F => load_store::t_ldrb_imm::<C, B>,
        0x20 | 0x21 => load_store::t_strh_imm::<C, B>,
        0x22 | 0x23 => load_store::t_ldrh_imm::<C, B>,
        0x24 | 0x25 => load_store::t_str_sprel::<C, B>,
        0x26 | 0x27 => load_store::t_ldr_sprel::<C, B>,
        0x28 | 0x29 => alu::t_add_pcrel::<C, B>,
        0x2A | 0x2B => alu::t_add_sprel::<C, B>,
        0x2C => {
            if (icode & 0xC) == 0 {
                alu::t_add_sp::<C, B>
            } else {
                system::t_unk::<C, B>
            }
        }
        0x2D => {
            if (icode & 8) == 0 {
                load_store::t_push::<C, B>
            } else {
                system::t_unk::<C, B>
            }
        }
        0x2E => system::t_unk::<C, B>,
        0x2F => {
            if (icode & 8) == 0 {
                load_store::t_pop::<C, B>
            } else {
                system::t_unk::<C, B>
            }
        }
        0x30 | 0x31 => load_store::t_stmia::<C, B>,
        0x32 | 0x33 => load_store::t_ldmia::<C, B>,
        0x34..=0x36 => branch::t_bcond::<C, B>,
        0x37 => match (icode >> 2) & 3 {
            0 | 1 => branch::t_bcond::<C, B>,
            2 => system::t_unk::<C, B>,
            _ => system::t_svc::<C, B>,
        },
        0x38 | 0x39 => branch::t_b::<C, B>,
        0x3A | 0x3B => branch::t_bl_long_2::<C, B>,
        0x3C | 0x3D => branch::t_bl_long_1::<C, B>,
        _ => branch::t_bl_long_2::<C, B>,
    }
}

const fn build_arm_table<C: ArmCore, B: ArmBus>() -> [Handler<C, B>; 4096] {
    let mut table: [Handler<C, B>; 4096] = [system::a_unk::<C, B>; 4096];
    let mut i = 0usize;
    while i < 4096 {
        table[i] = decode_arm_entry::<C, B>(i as u32);
        i += 1;
    }
    table
}

const fn build_thumb_table<C: ArmCore, B: ArmBus>() -> [Handler<C, B>; 1024] {
    let mut table: [Handler<C, B>; 1024] = [system::t_unk::<C, B>; 1024];
    let mut i = 0usize;
    while i < 1024 {
        table[i] = decode_thumb_entry::<C, B>(i as u32);
        i += 1;
    }
    table
}

struct DispatchTable<C: ArmCore, B: ArmBus>(PhantomData<(C, B)>);

impl<C: ArmCore, B: ArmBus> DispatchTable<C, B> {
    const ARM: [Handler<C, B>; 4096] = build_arm_table::<C, B>();
    const THUMB: [Handler<C, B>; 1024] = build_thumb_table::<C, B>();
}

/// Dispatches an ARM instruction from `icode = ((instr >> 4) & 0xF) | ((instr >> 16) & 0xFF0)`.
#[inline(always)]
pub fn exec_arm<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B, icode: u32) {
    (DispatchTable::<C, B>::ARM[(icode & 0xFFF) as usize])(cpu, bus);
}

/// Dispatches a Thumb instruction from `icode = (instr >> 6) & 0x3FF`.
#[inline(always)]
pub fn exec_thumb<C: ArmCore, B: ArmBus>(cpu: &mut C, bus: &mut B, icode: u32) {
    (DispatchTable::<C, B>::THUMB[(icode & 0x3FF) as usize])(cpu, bus);
}
