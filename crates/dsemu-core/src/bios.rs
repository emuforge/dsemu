//! Built-in Nintendo DS (NTR) ARM9 and ARM7 FreeBIOS generator.
//!
//! Pure-Rust ARM32 assembler emitting the NTR ARM9 (4 KB) and ARM7 (16 KB)
//! FreeBIOS images directly from the logic of Gilead Kutnick's BSD-2-Clause
//! `bios_common.s`, matching melonDS's compiled FreeBIOS byte-for-byte without
//! requiring an external `arm-none-eabi-gcc` toolchain.
//!
//! Original FreeBIOS notice (BSD-2-Clause):
//! Copyright (c) 2013, Gilead Kutnick. See `licenses/FreeBIOS.txt`.

/// Size of the NTR ARM9 BIOS image in bytes (4 KB).
pub const ARM9_BIOS_SIZE: usize = 0x1000;

/// Size of the NTR ARM7 BIOS image in bytes (16 KB).
pub const ARM7_BIOS_SIZE: usize = 0x4000;

// Condition codes.
const EQ: u32 = 0x0;
const NE: u32 = 0x1;
const CS: u32 = 0x2;
const CC: u32 = 0x3;
const MI: u32 = 0x4;
const PL: u32 = 0x5;
const LS: u32 = 0x9;
const GE: u32 = 0xA;
const GT: u32 = 0xC;
const AL: u32 = 0xE;

// Registers.
const R0: u32 = 0;
const R1: u32 = 1;
const R2: u32 = 2;
const R3: u32 = 3;
const R4: u32 = 4;
const R5: u32 = 5;
const R6: u32 = 6;
const R7: u32 = 7;
const R8: u32 = 8;
const R9: u32 = 9;
const R12: u32 = 12;
const SP: u32 = 13;
const LR: u32 = 14;
const PC: u32 = 15;

// Shift types.
const LSL: u32 = 0;
const LSR: u32 = 1;

// Data-processing opcodes.
const OP_AND: u32 = 0x0;
const OP_EOR: u32 = 0x1;
const OP_SUB: u32 = 0x2;
const OP_RSB: u32 = 0x3;
const OP_ADD: u32 = 0x4;
const OP_TST: u32 = 0x8;
const OP_CMP: u32 = 0xA;
const OP_ORR: u32 = 0xC;
const OP_MOV: u32 = 0xD;
const OP_BIC: u32 = 0xE;

/// Encodes a 32-bit constant as an ARM rotated 8-bit immediate (`rot << 8 | imm8`).
/// Matches GNU `as` canonical encoding (minimal immediate value / maximal even shift).
fn encode_imm(val: u32) -> u32 {
    if val <= 0xFF {
        return val;
    }
    let tz = val.trailing_zeros() & !1;
    let shifted = val >> tz;
    if shifted <= 0xFF {
        let rot = (32 - tz) / 2;
        return ((rot & 0xF) << 8) | shifted;
    }
    // General fallback for wrap-around rotated immediates.
    for rot in (1u32..16).rev() {
        let imm = val.rotate_left(rot * 2);
        if imm <= 0xFF {
            return (rot << 8) | imm;
        }
    }
    panic!("cannot encode ARM immediate 0x{val:08X}");
}

#[derive(Clone, Copy)]
enum FixupKind {
    Branch { cond: u32, link: bool },
    Word { base: u32 },
    Adr { rd: u32 },
    LdrPc { rd: u32 },
}

struct ArmAsm {
    buf: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<(usize, usize, FixupKind)>,
}

impl ArmAsm {
    fn new() -> Self {
        Self { buf: Vec::with_capacity(8192), labels: Vec::new(), fixups: Vec::new() }
    }

    fn label(&mut self) -> usize {
        let id = self.labels.len();
        self.labels.push(None);
        id
    }

    fn bind(&mut self, id: usize) {
        self.labels[id] = Some(self.buf.len());
    }

    fn emit_u32(&mut self, w: u32) {
        self.buf.extend_from_slice(&w.to_le_bytes());
    }

    fn emit_u16(&mut self, h: u16) {
        self.buf.extend_from_slice(&h.to_le_bytes());
    }

    fn emit_bytes(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    fn fill_zero(&mut self, count: usize) {
        self.buf.resize(self.buf.len() + count, 0);
    }

    fn b(&mut self, cond: u32, target: usize) {
        let pos = self.buf.len();
        self.fixups.push((pos, target, FixupKind::Branch { cond, link: false }));
        self.emit_u32(0);
    }

    fn bl(&mut self, cond: u32, target: usize) {
        let pos = self.buf.len();
        self.fixups.push((pos, target, FixupKind::Branch { cond, link: true }));
        self.emit_u32(0);
    }

    fn word_label(&mut self, target: usize, base: u32) {
        let pos = self.buf.len();
        self.fixups.push((pos, target, FixupKind::Word { base }));
        self.emit_u32(0);
    }

    fn adr(&mut self, rd: u32, target: usize) {
        let pos = self.buf.len();
        self.fixups.push((pos, target, FixupKind::Adr { rd }));
        self.emit_u32(0);
    }

    fn ldr_pc(&mut self, rd: u32, target: usize) {
        let pos = self.buf.len();
        self.fixups.push((pos, target, FixupKind::LdrPc { rd }));
        self.emit_u32(0);
    }

    fn dp_imm(&mut self, cond: u32, op: u32, s: bool, rn: u32, rd: u32, imm: u32) {
        let enc = encode_imm(imm);
        let w = (cond << 28)
            | (1 << 25)
            | (op << 21)
            | (u32::from(s) << 20)
            | (rn << 16)
            | (rd << 12)
            | enc;
        self.emit_u32(w);
    }

    #[allow(clippy::too_many_arguments)]
    fn dp_reg(
        &mut self,
        cond: u32,
        op: u32,
        s: bool,
        rn: u32,
        rd: u32,
        rm: u32,
        shift_type: u32,
        shift_imm: u32,
    ) {
        let w = (cond << 28)
            | (op << 21)
            | (u32::from(s) << 20)
            | (rn << 16)
            | (rd << 12)
            | ((shift_imm & 0x1F) << 7)
            | (shift_type << 5)
            | rm;
        self.emit_u32(w);
    }

    #[allow(clippy::too_many_arguments)]
    fn dp_reg_rs(
        &mut self,
        cond: u32,
        op: u32,
        s: bool,
        rn: u32,
        rd: u32,
        rm: u32,
        shift_type: u32,
        rs: u32,
    ) {
        let w = (cond << 28)
            | (op << 21)
            | (u32::from(s) << 20)
            | (rn << 16)
            | (rd << 12)
            | (rs << 8)
            | (shift_type << 5)
            | (1 << 4)
            | rm;
        self.emit_u32(w);
    }

    fn mov_imm(&mut self, cond: u32, rd: u32, imm: u32) {
        self.dp_imm(cond, OP_MOV, false, 0, rd, imm);
    }

    fn mov_reg(&mut self, cond: u32, s: bool, rd: u32, rm: u32, shift_type: u32, shift_imm: u32) {
        self.dp_reg(cond, OP_MOV, s, 0, rd, rm, shift_type, shift_imm);
    }

    fn mov_reg_rs(&mut self, cond: u32, s: bool, rd: u32, rm: u32, shift_type: u32, rs: u32) {
        self.dp_reg_rs(cond, OP_MOV, s, 0, rd, rm, shift_type, rs);
    }

    fn cmp_imm(&mut self, cond: u32, rn: u32, imm: u32) {
        self.dp_imm(cond, OP_CMP, true, rn, 0, imm);
    }

    fn cmp_reg(&mut self, cond: u32, rn: u32, rm: u32) {
        self.dp_reg(cond, OP_CMP, true, rn, 0, rm, LSL, 0);
    }

    fn tst_imm(&mut self, cond: u32, rn: u32, imm: u32) {
        self.dp_imm(cond, OP_TST, true, rn, 0, imm);
    }

    fn tst_reg(&mut self, cond: u32, rn: u32, rm: u32) {
        self.dp_reg(cond, OP_TST, true, rn, 0, rm, LSL, 0);
    }

    fn nop(&mut self) {
        self.mov_reg(AL, false, R0, R0, LSL, 0);
    }

    fn bx(&mut self, cond: u32, rm: u32) {
        self.emit_u32((cond << 28) | 0x012F_FF10 | rm);
    }

    fn mrs(&mut self, cond: u32, spsr: bool, rd: u32) {
        self.emit_u32((cond << 28) | 0x010F_0000 | (u32::from(spsr) << 22) | (rd << 12));
    }

    fn msr_reg(&mut self, cond: u32, spsr: bool, field_mask: u32, rm: u32) {
        self.emit_u32(
            (cond << 28) | 0x0120_F000 | (u32::from(spsr) << 22) | (field_mask << 16) | rm,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn cp15(&mut self, cond: u32, load: bool, op1: u32, rd: u32, crn: u32, crm: u32, op2: u32) {
        let w = (cond << 28)
            | 0x0E00_0F10
            | (op1 << 21)
            | (u32::from(load) << 20)
            | (crn << 16)
            | (rd << 12)
            | (op2 << 5)
            | crm;
        self.emit_u32(w);
    }

    #[allow(clippy::too_many_arguments)]
    fn ldr_str_imm(
        &mut self,
        cond: u32,
        load: bool,
        byte: bool,
        pre: bool,
        up: bool,
        wb: bool,
        rn: u32,
        rd: u32,
        off: u32,
    ) {
        let w = (cond << 28)
            | (1 << 26)
            | (u32::from(pre) << 24)
            | (u32::from(up) << 23)
            | (u32::from(byte) << 22)
            | (u32::from(wb) << 21)
            | (u32::from(load) << 20)
            | (rn << 16)
            | (rd << 12)
            | (off & 0xFFF);
        self.emit_u32(w);
    }

    #[allow(clippy::too_many_arguments)]
    fn ldr_str_reg(
        &mut self,
        cond: u32,
        load: bool,
        byte: bool,
        pre: bool,
        up: bool,
        rn: u32,
        rd: u32,
        rm: u32,
        shift_type: u32,
        shift_imm: u32,
    ) {
        let w = (cond << 28)
            | (3 << 25)
            | (u32::from(pre) << 24)
            | (u32::from(up) << 23)
            | (u32::from(byte) << 22)
            | (u32::from(load) << 20)
            | (rn << 16)
            | (rd << 12)
            | ((shift_imm & 0x1F) << 7)
            | (shift_type << 5)
            | rm;
        self.emit_u32(w);
    }

    #[allow(clippy::too_many_arguments)]
    fn ldrh_strh_imm(
        &mut self,
        cond: u32,
        load: bool,
        pre: bool,
        up: bool,
        wb: bool,
        rn: u32,
        rd: u32,
        off: u32,
    ) {
        let w = (cond << 28)
            | (u32::from(pre) << 24)
            | (u32::from(up) << 23)
            | (1 << 22)
            | (u32::from(wb) << 21)
            | (u32::from(load) << 20)
            | (rn << 16)
            | (rd << 12)
            | (((off >> 4) & 0xF) << 8)
            | 0xB0
            | (off & 0xF);
        self.emit_u32(w);
    }

    fn ldrh_reg(&mut self, cond: u32, rn: u32, rd: u32, rm: u32) {
        let w =
            (cond << 28) | (1 << 24) | (1 << 23) | (1 << 20) | (rn << 16) | (rd << 12) | 0xB0 | rm;
        self.emit_u32(w);
    }

    fn stmdb(&mut self, cond: u32, wb: bool, rn: u32, mask: u32) {
        let w = (cond << 28)
            | (1 << 27)
            | (1 << 24)
            | (u32::from(wb) << 21)
            | (rn << 16)
            | (mask & 0xFFFF);
        self.emit_u32(w);
    }

    fn ldmia(&mut self, cond: u32, wb: bool, rn: u32, mask: u32) {
        let w = (cond << 28)
            | (1 << 27)
            | (1 << 23)
            | (u32::from(wb) << 21)
            | (1 << 20)
            | (rn << 16)
            | (mask & 0xFFFF);
        self.emit_u32(w);
    }

    fn finish(mut self, total_size: usize) -> Vec<u8> {
        for (pos, target_id, kind) in self.fixups {
            let target = self.labels[target_id].expect("unbound BIOS label");
            let word = match kind {
                FixupKind::Branch { cond, link } => {
                    let rel = ((target as isize) - (pos as isize) - 8) >> 2;
                    (cond << 28)
                        | (0xA << 24)
                        | (u32::from(link) << 24)
                        | ((rel as u32) & 0x00FF_FFFF)
                }
                FixupKind::Word { base } => base.wrapping_add(target as u32),
                FixupKind::Adr { rd } => {
                    let delta = (target as isize) - (pos as isize) - 8;
                    if delta >= 0 {
                        let enc = encode_imm(delta as u32);
                        (AL << 28) | (1 << 25) | (OP_ADD << 21) | (PC << 16) | (rd << 12) | enc
                    } else {
                        let enc = encode_imm((-delta) as u32);
                        (AL << 28) | (1 << 25) | (OP_SUB << 21) | (PC << 16) | (rd << 12) | enc
                    }
                }
                FixupKind::LdrPc { rd } => {
                    let delta = (target as isize) - (pos as isize) - 8;
                    let (up, off) =
                        if delta >= 0 { (1u32, delta as u32) } else { (0u32, (-delta) as u32) };
                    (AL << 28)
                        | (1 << 26)
                        | (1 << 24)
                        | (up << 23)
                        | (1 << 20)
                        | (PC << 16)
                        | (rd << 12)
                        | (off & 0xFFF)
                }
            };
            self.buf[pos..pos + 4].copy_from_slice(&word.to_le_bytes());
        }
        assert!(self.buf.len() <= total_size, "BIOS image overflow");
        self.buf.resize(total_size, 0);
        self.buf
    }
}

const CRC_TABLE: [u16; 16] = [
    0x0000, 0xCC01, 0xD801, 0x1400, 0xF001, 0x3C00, 0x2800, 0xE401, 0xA001, 0x6C00, 0x7800, 0xB401,
    0x5000, 0x9C01, 0x8801, 0x4400,
];

const SINE_TABLE: [u16; 64] = [
    0x0000, 0x0324, 0x0648, 0x096A, 0x0C8C, 0x0FAB, 0x12C8, 0x15E2, 0x18F9, 0x1C0B, 0x1F1A, 0x2223,
    0x2528, 0x2826, 0x2B1F, 0x2E11, 0x30FB, 0x33DF, 0x36BA, 0x398C, 0x3C56, 0x3F17, 0x41CE, 0x447A,
    0x471C, 0x49B4, 0x4C3F, 0x4EBF, 0x5133, 0x539B, 0x55F5, 0x5842, 0x5A82, 0x5CB3, 0x5ED7, 0x60EB,
    0x62F1, 0x64E8, 0x66CF, 0x68A6, 0x6A6D, 0x6C23, 0x6DC9, 0x6F5E, 0x70E2, 0x7254, 0x73B5, 0x7504,
    0x7641, 0x776B, 0x7884, 0x7989, 0x7A7C, 0x7B5C, 0x7C29, 0x7CE3, 0x7D89, 0x7E1D, 0x7E9C, 0x7F09,
    0x7F61, 0x7FA6, 0x7FD8, 0x7FF5,
];

const PITCH_TABLE: [u16; 768] = [
    0x0000, 0x003B, 0x0076, 0x00B2, 0x00ED, 0x0128, 0x0164, 0x019F, 0x01DB, 0x0217, 0x0252, 0x028E,
    0x02CA, 0x0305, 0x0341, 0x037D, 0x03B9, 0x03F5, 0x0431, 0x046E, 0x04AA, 0x04E6, 0x0522, 0x055F,
    0x059B, 0x05D8, 0x0614, 0x0651, 0x068D, 0x06CA, 0x0707, 0x0743, 0x0780, 0x07BD, 0x07FA, 0x0837,
    0x0874, 0x08B1, 0x08EF, 0x092C, 0x0969, 0x09A7, 0x09E4, 0x0A21, 0x0A5F, 0x0A9C, 0x0ADA, 0x0B18,
    0x0B56, 0x0B93, 0x0BD1, 0x0C0F, 0x0C4D, 0x0C8B, 0x0CC9, 0x0D07, 0x0D45, 0x0D84, 0x0DC2, 0x0E00,
    0x0E3F, 0x0E7D, 0x0EBC, 0x0EFA, 0x0F39, 0x0F78, 0x0FB6, 0x0FF5, 0x1034, 0x1073, 0x10B2, 0x10F1,
    0x1130, 0x116F, 0x11AE, 0x11EE, 0x122D, 0x126C, 0x12AC, 0x12EB, 0x132B, 0x136B, 0x13AA, 0x13EA,
    0x142A, 0x146A, 0x14A9, 0x14E9, 0x1529, 0x1569, 0x15AA, 0x15EA, 0x162A, 0x166A, 0x16AB, 0x16EB,
    0x172C, 0x176C, 0x17AD, 0x17ED, 0x182E, 0x186F, 0x18B0, 0x18F0, 0x1931, 0x1972, 0x19B3, 0x19F5,
    0x1A36, 0x1A77, 0x1AB8, 0x1AFA, 0x1B3B, 0x1B7D, 0x1BBE, 0x1C00, 0x1C41, 0x1C83, 0x1CC5, 0x1D07,
    0x1D48, 0x1D8A, 0x1DCC, 0x1E0E, 0x1E51, 0x1E93, 0x1ED5, 0x1F17, 0x1F5A, 0x1F9C, 0x1FDF, 0x2021,
    0x2064, 0x20A6, 0x20E9, 0x212C, 0x216F, 0x21B2, 0x21F5, 0x2238, 0x227B, 0x22BE, 0x2301, 0x2344,
    0x2388, 0x23CB, 0x240E, 0x2452, 0x2496, 0x24D9, 0x251D, 0x2561, 0x25A4, 0x25E8, 0x262C, 0x2670,
    0x26B4, 0x26F8, 0x273D, 0x2781, 0x27C5, 0x280A, 0x284E, 0x2892, 0x28D7, 0x291C, 0x2960, 0x29A5,
    0x29EA, 0x2A2F, 0x2A74, 0x2AB9, 0x2AFE, 0x2B43, 0x2B88, 0x2BCD, 0x2C13, 0x2C58, 0x2C9D, 0x2CE3,
    0x2D28, 0x2D6E, 0x2DB4, 0x2DF9, 0x2E3F, 0x2E85, 0x2ECB, 0x2F11, 0x2F57, 0x2F9D, 0x2FE3, 0x302A,
    0x3070, 0x30B6, 0x30FD, 0x3143, 0x318A, 0x31D0, 0x3217, 0x325E, 0x32A5, 0x32EC, 0x3332, 0x3379,
    0x33C1, 0x3408, 0x344F, 0x3496, 0x34DD, 0x3525, 0x356C, 0x35B4, 0x35FB, 0x3643, 0x368B, 0x36D3,
    0x371A, 0x3762, 0x37AA, 0x37F2, 0x383A, 0x3883, 0x38CB, 0x3913, 0x395C, 0x39A4, 0x39ED, 0x3A35,
    0x3A7E, 0x3AC6, 0x3B0F, 0x3B58, 0x3BA1, 0x3BEA, 0x3C33, 0x3C7C, 0x3CC5, 0x3D0E, 0x3D58, 0x3DA1,
    0x3DEA, 0x3E34, 0x3E7D, 0x3EC7, 0x3F11, 0x3F5A, 0x3FA4, 0x3FEE, 0x4038, 0x4082, 0x40CC, 0x4116,
    0x4161, 0x41AB, 0x41F5, 0x4240, 0x428A, 0x42D5, 0x431F, 0x436A, 0x43B5, 0x4400, 0x444B, 0x4495,
    0x44E1, 0x452C, 0x4577, 0x45C2, 0x460D, 0x4659, 0x46A4, 0x46F0, 0x473B, 0x4787, 0x47D3, 0x481E,
    0x486A, 0x48B6, 0x4902, 0x494E, 0x499A, 0x49E6, 0x4A33, 0x4A7F, 0x4ACB, 0x4B18, 0x4B64, 0x4BB1,
    0x4BFE, 0x4C4A, 0x4C97, 0x4CE4, 0x4D31, 0x4D7E, 0x4DCB, 0x4E18, 0x4E66, 0x4EB3, 0x4F00, 0x4F4E,
    0x4F9B, 0x4FE9, 0x5036, 0x5084, 0x50D2, 0x5120, 0x516E, 0x51BC, 0x520A, 0x5258, 0x52A6, 0x52F4,
    0x5343, 0x5391, 0x53E0, 0x542E, 0x547D, 0x54CC, 0x551A, 0x5569, 0x55B8, 0x5607, 0x5656, 0x56A5,
    0x56F4, 0x5744, 0x5793, 0x57E2, 0x5832, 0x5882, 0x58D1, 0x5921, 0x5971, 0x59C1, 0x5A10, 0x5A60,
    0x5AB0, 0x5B01, 0x5B51, 0x5BA1, 0x5BF1, 0x5C42, 0x5C92, 0x5CE3, 0x5D34, 0x5D84, 0x5DD5, 0x5E26,
    0x5E77, 0x5EC8, 0x5F19, 0x5F6A, 0x5FBB, 0x600D, 0x605E, 0x60B0, 0x6101, 0x6153, 0x61A4, 0x61F6,
    0x6248, 0x629A, 0x62EC, 0x633E, 0x6390, 0x63E2, 0x6434, 0x6487, 0x64D9, 0x652C, 0x657E, 0x65D1,
    0x6624, 0x6676, 0x66C9, 0x671C, 0x676F, 0x67C2, 0x6815, 0x6869, 0x68BC, 0x690F, 0x6963, 0x69B6,
    0x6A0A, 0x6A5E, 0x6AB1, 0x6B05, 0x6B59, 0x6BAD, 0x6C01, 0x6C55, 0x6CAA, 0x6CFE, 0x6D52, 0x6DA7,
    0x6DFB, 0x6E50, 0x6EA4, 0x6EF9, 0x6F4E, 0x6FA3, 0x6FF8, 0x704D, 0x70A2, 0x70F7, 0x714D, 0x71A2,
    0x71F7, 0x724D, 0x72A2, 0x72F8, 0x734E, 0x73A4, 0x73FA, 0x7450, 0x74A6, 0x74FC, 0x7552, 0x75A8,
    0x75FF, 0x7655, 0x76AC, 0x7702, 0x7759, 0x77B0, 0x7807, 0x785E, 0x78B4, 0x790C, 0x7963, 0x79BA,
    0x7A11, 0x7A69, 0x7AC0, 0x7B18, 0x7B6F, 0x7BC7, 0x7C1F, 0x7C77, 0x7CCF, 0x7D27, 0x7D7F, 0x7DD7,
    0x7E2F, 0x7E88, 0x7EE0, 0x7F38, 0x7F91, 0x7FEA, 0x8042, 0x809B, 0x80F4, 0x814D, 0x81A6, 0x81FF,
    0x8259, 0x82B2, 0x830B, 0x8365, 0x83BE, 0x8418, 0x8472, 0x84CB, 0x8525, 0x857F, 0x85D9, 0x8633,
    0x868E, 0x86E8, 0x8742, 0x879D, 0x87F7, 0x8852, 0x88AC, 0x8907, 0x8962, 0x89BD, 0x8A18, 0x8A73,
    0x8ACE, 0x8B2A, 0x8B85, 0x8BE0, 0x8C3C, 0x8C97, 0x8CF3, 0x8D4F, 0x8DAB, 0x8E07, 0x8E63, 0x8EBF,
    0x8F1B, 0x8F77, 0x8FD4, 0x9030, 0x908C, 0x90E9, 0x9146, 0x91A2, 0x91FF, 0x925C, 0x92B9, 0x9316,
    0x9373, 0x93D1, 0x942E, 0x948C, 0x94E9, 0x9547, 0x95A4, 0x9602, 0x9660, 0x96BE, 0x971C, 0x977A,
    0x97D8, 0x9836, 0x9895, 0x98F3, 0x9952, 0x99B0, 0x9A0F, 0x9A6E, 0x9ACD, 0x9B2C, 0x9B8B, 0x9BEA,
    0x9C49, 0x9CA8, 0x9D08, 0x9D67, 0x9DC7, 0x9E26, 0x9E86, 0x9EE6, 0x9F46, 0x9FA6, 0xA006, 0xA066,
    0xA0C6, 0xA127, 0xA187, 0xA1E8, 0xA248, 0xA2A9, 0xA30A, 0xA36B, 0xA3CC, 0xA42D, 0xA48E, 0xA4EF,
    0xA550, 0xA5B2, 0xA613, 0xA675, 0xA6D6, 0xA738, 0xA79A, 0xA7FC, 0xA85E, 0xA8C0, 0xA922, 0xA984,
    0xA9E7, 0xAA49, 0xAAAC, 0xAB0E, 0xAB71, 0xABD4, 0xAC37, 0xAC9A, 0xACFD, 0xAD60, 0xADC3, 0xAE27,
    0xAE8A, 0xAEED, 0xAF51, 0xAFB5, 0xB019, 0xB07C, 0xB0E0, 0xB145, 0xB1A9, 0xB20D, 0xB271, 0xB2D6,
    0xB33A, 0xB39F, 0xB403, 0xB468, 0xB4CD, 0xB532, 0xB597, 0xB5FC, 0xB662, 0xB6C7, 0xB72C, 0xB792,
    0xB7F7, 0xB85D, 0xB8C3, 0xB929, 0xB98F, 0xB9F5, 0xBA5B, 0xBAC1, 0xBB28, 0xBB8E, 0xBBF5, 0xBC5B,
    0xBCC2, 0xBD29, 0xBD90, 0xBDF7, 0xBE5E, 0xBEC5, 0xBF2C, 0xBF94, 0xBFFB, 0xC063, 0xC0CA, 0xC132,
    0xC19A, 0xC202, 0xC26A, 0xC2D2, 0xC33A, 0xC3A2, 0xC40B, 0xC473, 0xC4DC, 0xC544, 0xC5AD, 0xC616,
    0xC67F, 0xC6E8, 0xC751, 0xC7BB, 0xC824, 0xC88D, 0xC8F7, 0xC960, 0xC9CA, 0xCA34, 0xCA9E, 0xCB08,
    0xCB72, 0xCBDC, 0xCC47, 0xCCB1, 0xCD1B, 0xCD86, 0xCDF1, 0xCE5B, 0xCEC6, 0xCF31, 0xCF9C, 0xD008,
    0xD073, 0xD0DE, 0xD14A, 0xD1B5, 0xD221, 0xD28D, 0xD2F8, 0xD364, 0xD3D0, 0xD43D, 0xD4A9, 0xD515,
    0xD582, 0xD5EE, 0xD65B, 0xD6C7, 0xD734, 0xD7A1, 0xD80E, 0xD87B, 0xD8E9, 0xD956, 0xD9C3, 0xDA31,
    0xDA9E, 0xDB0C, 0xDB7A, 0xDBE8, 0xDC56, 0xDCC4, 0xDD32, 0xDDA0, 0xDE0F, 0xDE7D, 0xDEEC, 0xDF5B,
    0xDFC9, 0xE038, 0xE0A7, 0xE116, 0xE186, 0xE1F5, 0xE264, 0xE2D4, 0xE343, 0xE3B3, 0xE423, 0xE493,
    0xE503, 0xE573, 0xE5E3, 0xE654, 0xE6C4, 0xE735, 0xE7A5, 0xE816, 0xE887, 0xE8F8, 0xE969, 0xE9DA,
    0xEA4B, 0xEABC, 0xEB2E, 0xEB9F, 0xEC11, 0xEC83, 0xECF5, 0xED66, 0xEDD9, 0xEE4B, 0xEEBD, 0xEF2F,
    0xEFA2, 0xF014, 0xF087, 0xF0FA, 0xF16D, 0xF1E0, 0xF253, 0xF2C6, 0xF339, 0xF3AD, 0xF420, 0xF494,
    0xF507, 0xF57B, 0xF5EF, 0xF663, 0xF6D7, 0xF74C, 0xF7C0, 0xF834, 0xF8A9, 0xF91E, 0xF992, 0xFA07,
    0xFA7C, 0xFAF1, 0xFB66, 0xFBDC, 0xFC51, 0xFCC7, 0xFD3C, 0xFDB2, 0xFE28, 0xFE9E, 0xFF14, 0xFF8A,
];

const VOLUME_TABLE: [u8; 724] = [
    0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02,
    0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02,
    0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x03, 0x03, 0x03,
    0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03,
    0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x03, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04,
    0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04,
    0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05, 0x05,
    0x05, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06, 0x06,
    0x07, 0x07, 0x07, 0x07, 0x07, 0x07, 0x07, 0x07, 0x07, 0x07, 0x07, 0x07, 0x08, 0x08, 0x08, 0x08,
    0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x09, 0x09, 0x09, 0x09, 0x09, 0x09, 0x09, 0x09, 0x09,
    0x09, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0B, 0x0B, 0x0B, 0x0B, 0x0B, 0x0B, 0x0B,
    0x0B, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0D, 0x0D, 0x0D, 0x0D, 0x0D, 0x0D, 0x0E,
    0x0E, 0x0E, 0x0E, 0x0E, 0x0E, 0x0E, 0x0F, 0x0F, 0x0F, 0x0F, 0x0F, 0x10, 0x10, 0x10, 0x10, 0x10,
    0x10, 0x11, 0x11, 0x11, 0x11, 0x11, 0x12, 0x12, 0x12, 0x12, 0x12, 0x13, 0x13, 0x13, 0x13, 0x14,
    0x14, 0x14, 0x14, 0x14, 0x15, 0x15, 0x15, 0x15, 0x16, 0x16, 0x16, 0x16, 0x17, 0x17, 0x17, 0x18,
    0x18, 0x18, 0x18, 0x19, 0x19, 0x19, 0x19, 0x1A, 0x1A, 0x1A, 0x1B, 0x1B, 0x1B, 0x1C, 0x1C, 0x1C,
    0x1D, 0x1D, 0x1D, 0x1E, 0x1E, 0x1E, 0x1F, 0x1F, 0x1F, 0x20, 0x20, 0x20, 0x21, 0x21, 0x22, 0x22,
    0x22, 0x23, 0x23, 0x24, 0x24, 0x24, 0x25, 0x25, 0x26, 0x26, 0x27, 0x27, 0x27, 0x28, 0x28, 0x29,
    0x29, 0x2A, 0x2A, 0x2B, 0x2B, 0x2C, 0x2C, 0x2D, 0x2D, 0x2E, 0x2E, 0x2F, 0x2F, 0x30, 0x31, 0x31,
    0x32, 0x32, 0x33, 0x33, 0x34, 0x35, 0x35, 0x36, 0x36, 0x37, 0x38, 0x38, 0x39, 0x3A, 0x3A, 0x3B,
    0x3C, 0x3C, 0x3D, 0x3E, 0x3F, 0x3F, 0x40, 0x41, 0x42, 0x42, 0x43, 0x44, 0x45, 0x45, 0x46, 0x47,
    0x48, 0x49, 0x4A, 0x4A, 0x4B, 0x4C, 0x4D, 0x4E, 0x4F, 0x50, 0x51, 0x52, 0x52, 0x53, 0x54, 0x55,
    0x56, 0x57, 0x58, 0x59, 0x5A, 0x5B, 0x5D, 0x5E, 0x5F, 0x60, 0x61, 0x62, 0x63, 0x64, 0x65, 0x67,
    0x68, 0x69, 0x6A, 0x6B, 0x6D, 0x6E, 0x6F, 0x71, 0x72, 0x73, 0x75, 0x76, 0x77, 0x79, 0x7A, 0x7B,
    0x7D, 0x7E, 0x7F, 0x20, 0x21, 0x21, 0x21, 0x22, 0x22, 0x23, 0x23, 0x23, 0x24, 0x24, 0x25, 0x25,
    0x26, 0x26, 0x26, 0x27, 0x27, 0x28, 0x28, 0x29, 0x29, 0x2A, 0x2A, 0x2B, 0x2B, 0x2C, 0x2C, 0x2D,
    0x2D, 0x2E, 0x2E, 0x2F, 0x2F, 0x30, 0x30, 0x31, 0x31, 0x32, 0x33, 0x33, 0x34, 0x34, 0x35, 0x36,
    0x36, 0x37, 0x37, 0x38, 0x39, 0x39, 0x3A, 0x3B, 0x3B, 0x3C, 0x3D, 0x3E, 0x3E, 0x3F, 0x40, 0x40,
    0x41, 0x42, 0x43, 0x43, 0x44, 0x45, 0x46, 0x47, 0x47, 0x48, 0x49, 0x4A, 0x4B, 0x4C, 0x4D, 0x4D,
    0x4E, 0x4F, 0x50, 0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x5B, 0x5C, 0x5D,
    0x5E, 0x5F, 0x60, 0x62, 0x63, 0x64, 0x65, 0x66, 0x67, 0x69, 0x6A, 0x6B, 0x6C, 0x6D, 0x6F, 0x70,
    0x71, 0x73, 0x74, 0x75, 0x77, 0x78, 0x79, 0x7B, 0x7C, 0x7E, 0x7E, 0x40, 0x41, 0x42, 0x43, 0x43,
    0x44, 0x45, 0x46, 0x47, 0x47, 0x48, 0x49, 0x4A, 0x4B, 0x4C, 0x4C, 0x4D, 0x4E, 0x4F, 0x50, 0x51,
    0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x5B, 0x5C, 0x5D, 0x5E, 0x5F, 0x60, 0x61,
    0x62, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6B, 0x6C, 0x6D, 0x6E, 0x70, 0x71, 0x72, 0x74, 0x75,
    0x76, 0x78, 0x79, 0x7B, 0x7C, 0x7D, 0x7E, 0x40, 0x41, 0x42, 0x42, 0x43, 0x44, 0x45, 0x46, 0x46,
    0x47, 0x48, 0x49, 0x4A, 0x4B, 0x4B, 0x4C, 0x4D, 0x4E, 0x4F, 0x50, 0x51, 0x52, 0x53, 0x54, 0x55,
    0x56, 0x57, 0x58, 0x59, 0x5A, 0x5B, 0x5C, 0x5D, 0x5E, 0x5F, 0x60, 0x61, 0x62, 0x63, 0x65, 0x66,
    0x67, 0x68, 0x69, 0x6A, 0x6C, 0x6D, 0x6E, 0x6F, 0x71, 0x72, 0x73, 0x75, 0x76, 0x77, 0x79, 0x7A,
    0x7C, 0x7D, 0x7E, 0x7F,
];

fn assemble_bios(is_arm9: bool) -> Vec<u8> {
    let mut a = ArmAsm::new();
    let swi_base: u32 = if is_arm9 { 0xFFFF_0000 } else { 0x0000_0000 };

    // Forward labels.
    let boot_handler = a.label();
    let unhandled_exception = a.label();
    let swi_handler = a.label();
    let interrupt_handler = a.label();
    let swi_invalid = a.label();
    let swi_complete = a.label();
    let swi_soft_reset = a.label();
    let swi_wait_by_loop = a.label();
    let swi_interrupt_wait = a.label();
    let swi_vblank_interrupt_wait = a.label();
    let swi_halt = a.label();
    let swi_stop = a.label();
    let swi_sound_bias = a.label();
    let swi_divide = a.label();
    let swi_cpu_set = a.label();
    let swi_cpu_fast_set = a.label();
    let swi_sqrt = a.label();
    let swi_get_crc16 = a.label();
    let swi_is_debugger = a.label();
    let swi_bit_unpack = a.label();
    let swi_lz77_wram = a.label();
    let swi_lz77_vram = a.label();
    let swi_huffman = a.label();
    let swi_rle = a.label();
    let swi_diff_8bit = a.label();
    let swi_diff_16bit = a.label();
    let swi_get_sine = a.label();
    let swi_get_pitch = a.label();
    let swi_get_volume = a.label();
    let swi_get_boot_procs = a.label();
    let swi_custom_halt_post = a.label();

    // Exception vector table (0x00..0x20).
    a.b(AL, boot_handler);
    a.b(AL, unhandled_exception);
    a.b(AL, swi_handler);
    a.b(AL, unhandled_exception);
    a.b(AL, unhandled_exception);
    a.b(AL, unhandled_exception);
    a.b(AL, interrupt_handler);
    a.b(AL, unhandled_exception);

    // Reserved space for Nintendo logo (ARM9) or Blowfish tables (ARM7).
    if is_arm9 {
        a.fill_zero(0xE0);
    } else {
        a.fill_zero(0x1058);
    }

    // boot_handler / unhandled_exception: infinite loop.
    a.bind(boot_handler);
    a.b(AL, boot_handler);

    a.bind(unhandled_exception);
    a.b(AL, unhandled_exception);

    // SWI dispatcher.
    a.bind(swi_handler);
    a.stmdb(AL, true, SP, (1 << R4) | (1 << R12) | (1 << LR));
    a.mrs(AL, true, R4);
    a.stmdb(AL, true, SP, 1 << R4);
    a.dp_imm(AL, OP_AND, false, R4, R4, 0x80);
    a.dp_imm(AL, OP_ORR, false, R4, R4, 0x1F);
    a.ldr_str_imm(AL, true, true, true, false, false, LR, R12, 2);
    a.msr_reg(AL, false, 0x9, R4); // CPSR_fc
    a.stmdb(AL, true, SP, 1 << LR);
    a.cmp_imm(AL, R12, 0x20);
    a.mov_imm(GE, R12, 0x01);
    a.ldr_str_reg(AL, true, false, true, true, PC, PC, R12, LSL, 2);
    a.nop();

    // SWI vector table (31 entries: 0x00..0x1E in bios_common.s).
    let arm7_only = |lbl| if is_arm9 { swi_invalid } else { lbl };
    let arm9_only = |lbl| if is_arm9 { lbl } else { swi_invalid };
    let swi_table = [
        swi_soft_reset,                // 00
        swi_invalid,                   // 01
        swi_invalid,                   // 02
        swi_wait_by_loop,              // 03
        swi_interrupt_wait,            // 04
        swi_vblank_interrupt_wait,     // 05
        swi_halt,                      // 06
        arm7_only(swi_stop),           // 07
        arm7_only(swi_sound_bias),     // 08
        swi_divide,                    // 09
        swi_invalid,                   // 0A
        swi_cpu_set,                   // 0B
        swi_cpu_fast_set,              // 0C
        swi_sqrt,                      // 0D
        swi_get_crc16,                 // 0E
        swi_is_debugger,               // 0F
        swi_bit_unpack,                // 10
        swi_lz77_wram,                 // 11
        swi_lz77_vram,                 // 12
        swi_huffman,                   // 13
        swi_rle,                       // 14
        swi_rle,                       // 15
        arm9_only(swi_diff_8bit),      // 16
        swi_invalid,                   // 17
        arm9_only(swi_diff_16bit),     // 18
        swi_invalid,                   // 19
        arm7_only(swi_get_sine),       // 1A
        arm7_only(swi_get_pitch),      // 1B
        arm7_only(swi_get_volume),     // 1C
        arm7_only(swi_get_boot_procs), // 1D
        swi_custom_halt_post,          // 1E (labeled 1F in upstream comment)
    ];
    for lbl in swi_table {
        a.word_label(lbl, swi_base);
    }

    // swi_invalid / swi_complete
    a.bind(swi_invalid);
    a.bind(swi_complete);
    a.ldmia(AL, true, SP, 1 << LR);
    a.mov_imm(AL, R4, 0xD3);
    a.msr_reg(AL, false, 0x9, R4); // CPSR_fc
    a.ldmia(AL, true, SP, 1 << R4);
    a.msr_reg(AL, true, 0x9, R4); // SPSR_fc
    a.ldmia(AL, true, SP, (1 << R4) | (1 << R12) | (1 << LR));
    a.mov_reg(AL, true, PC, LR, LSL, 0);

    // padding_a
    a.emit_u32(0);

    // swi_halt
    a.bind(swi_halt);
    if is_arm9 {
        a.mov_imm(AL, R0, 0);
        a.cp15(AL, false, 0, R0, 7, 0, 4);
    } else {
        a.mov_imm(AL, R0, 0x0400_0000);
        a.mov_imm(AL, R2, 0x80);
        a.ldr_str_imm(AL, false, true, true, true, false, R0, R2, 0x301);
    }
    a.b(AL, swi_complete);

    // swi_wait_by_loop
    a.bind(swi_wait_by_loop);
    let wait_loop = a.label();
    a.bind(wait_loop);
    a.dp_imm(AL, OP_SUB, true, R0, R0, 1);
    a.b(GT, wait_loop);
    a.b(AL, swi_complete);

    // interrupt_check
    let interrupt_check = a.label();
    a.bind(interrupt_check);
    let irq_flag_base = if is_arm9 { R2 } else { R3 };
    if is_arm9 {
        a.cp15(AL, true, 0, R2, 9, 1, 0);
        a.dp_imm(AL, OP_BIC, false, R2, R2, 0xFF);
        a.dp_imm(AL, OP_ADD, false, R2, R2, 0x4000);
    }
    a.ldr_str_imm(AL, true, false, true, false, false, irq_flag_base, R0, 8);
    a.ldr_str_imm(AL, false, false, true, true, false, R3, R3, 0x208);
    a.tst_reg(AL, R1, R0);
    a.dp_reg(AL, OP_BIC, false, R0, R0, R1, LSL, 0);
    a.ldr_str_imm(AL, false, false, true, false, false, irq_flag_base, R0, 8);
    a.mov_imm(AL, R12, 1);
    a.ldr_str_imm(AL, false, false, true, true, false, R3, R12, 0x208);
    a.bx(AL, LR);

    // swi_vblank_interrupt_wait -> swi_interrupt_wait
    a.bind(swi_vblank_interrupt_wait);
    a.mov_imm(AL, R0, 1);
    a.mov_imm(AL, R1, 1);

    a.bind(swi_interrupt_wait);
    let intr_check_first = a.label();
    let intr_loop = a.label();
    a.mov_imm(AL, R3, 0x0400_0000);
    a.cmp_imm(AL, R0, 0);
    a.b(NE, intr_check_first);

    a.bind(intr_loop);
    if is_arm9 {
        a.mov_imm(AL, R0, 0);
        a.cp15(AL, false, 0, R0, 7, 0, 4);
    } else {
        a.mov_imm(AL, R0, 0x80);
        a.ldr_str_imm(AL, false, true, true, true, false, R3, R0, 0x301);
    }
    a.bl(AL, interrupt_check);
    a.b(EQ, intr_loop);
    a.b(AL, swi_complete);

    a.bind(intr_check_first);
    a.bl(AL, interrupt_check);
    a.b(AL, intr_loop);

    // ARM7-only: swi_stop, swi_sound_bias
    if !is_arm9 {
        a.bind(swi_stop);
        a.mov_imm(AL, R0, 0x0400_0000);
        a.mov_imm(AL, R1, 0xC0);
        a.ldr_str_imm(AL, false, true, true, true, false, R0, R1, 0x301);
        a.b(AL, swi_complete);

        a.bind(swi_sound_bias);
        a.mov_imm(AL, R0, 0x0400_0000);
        a.dp_imm(AL, OP_ADD, false, R0, R0, 0x500);
        a.ldr_str_imm(AL, true, false, true, true, false, R0, R1, 4);
        a.cmp_imm(AL, R1, 0);
        a.mov_imm(NE, R1, 0x200);
        a.ldr_str_imm(AL, false, false, true, true, false, R0, R1, 4);
        a.b(AL, swi_complete);
    }

    // swi_divide
    a.bind(swi_divide);
    let div_align = a.label();
    let div_loop = a.label();
    a.dp_imm(AL, OP_AND, true, R0, R12, 0x8000_0000);
    a.dp_imm(MI, OP_RSB, false, R0, R0, 0);
    a.dp_imm(AL, OP_AND, true, R1, R3, 0x8000_0000);
    a.dp_imm(MI, OP_RSB, false, R1, R1, 0);
    a.dp_reg(AL, OP_EOR, false, R12, R12, R3, LSL, 0);
    a.mov_imm(AL, R2, 0);
    a.mov_imm(AL, R3, 1);

    a.bind(div_align);
    a.cmp_reg(AL, R1, R0);
    a.mov_reg(LS, false, R1, R1, LSL, 1);
    a.mov_reg(LS, false, R3, R3, LSL, 1);
    a.b(LS, div_align);

    a.bind(div_loop);
    a.cmp_reg(AL, R0, R1);
    a.dp_reg(CS, OP_SUB, false, R0, R0, R1, LSL, 0);
    a.dp_reg(CS, OP_ORR, false, R2, R2, R3, LSL, 0);
    a.mov_reg(AL, true, R3, R3, LSR, 1);
    a.mov_reg(CC, false, R1, R1, LSR, 1);
    a.b(CC, div_loop);

    a.mov_reg(AL, false, R1, R0, LSL, 0);
    a.mov_reg(AL, false, R3, R2, LSL, 0);
    a.mov_reg(AL, false, R0, R2, LSL, 0);
    a.tst_imm(AL, R12, 0x8000_0000);
    a.dp_imm(MI, OP_RSB, false, R0, R0, 0);
    a.b(AL, swi_complete);

    // swi_cpu_set
    a.bind(swi_cpu_set);
    let copy_32 = a.label();
    let set_16 = a.label();
    let set_32 = a.label();
    a.dp_imm(AL, OP_BIC, false, R2, R12, 0xFF00_0000);
    a.dp_imm(AL, OP_BIC, false, R12, R12, 0x00E0_0000);
    a.tst_imm(AL, R2, 1 << 26);
    a.b(NE, copy_32);

    // copy_16bit
    a.tst_imm(AL, R2, 1 << 24);
    a.dp_imm(AL, OP_BIC, false, R0, R0, 1);
    a.dp_imm(AL, OP_BIC, false, R1, R1, 1);
    a.b(NE, set_16);
    let c16_loop = a.label();
    a.bind(c16_loop);
    a.ldrh_strh_imm(AL, true, false, true, false, R0, R3, 2);
    a.dp_imm(AL, OP_SUB, true, R12, R12, 1);
    a.ldrh_strh_imm(AL, false, false, true, false, R1, R3, 2);
    a.b(NE, c16_loop);
    a.b(AL, swi_complete);

    a.bind(set_16);
    a.ldrh_strh_imm(AL, true, true, true, false, R0, R3, 0);
    let s16_loop = a.label();
    a.bind(s16_loop);
    a.ldrh_strh_imm(AL, false, false, true, false, R1, R3, 2);
    a.dp_imm(AL, OP_SUB, true, R12, R12, 1);
    a.b(NE, s16_loop);
    a.b(AL, swi_complete);

    a.bind(copy_32);
    a.tst_imm(AL, R2, 1 << 24);
    a.dp_imm(AL, OP_BIC, false, R0, R0, 3);
    a.dp_imm(AL, OP_BIC, false, R1, R1, 3);
    a.b(NE, set_32);
    let c32_loop = a.label();
    a.bind(c32_loop);
    a.ldr_str_imm(AL, true, false, false, true, false, R0, R3, 4);
    a.dp_imm(AL, OP_SUB, true, R12, R12, 1);
    a.ldr_str_imm(AL, false, false, false, true, false, R1, R3, 4);
    a.b(NE, c32_loop);
    a.b(AL, swi_complete);

    a.bind(set_32);
    a.ldr_str_imm(AL, true, false, true, true, false, R0, R3, 0);
    let s32_loop = a.label();
    a.bind(s32_loop);
    a.ldr_str_imm(AL, false, false, false, true, false, R1, R3, 4);
    a.dp_imm(AL, OP_SUB, true, R12, R12, 1);
    a.b(NE, s32_loop);
    a.b(AL, swi_complete);

    // swi_cpu_fast_set
    a.bind(swi_cpu_fast_set);
    let fast_set_32 = a.label();
    a.dp_imm(AL, OP_BIC, false, R2, R12, 0xFF00_0000);
    a.dp_imm(AL, OP_BIC, false, R12, R12, 0x00E0_0000);
    a.tst_imm(AL, R2, 1 << 24);
    a.dp_imm(AL, OP_BIC, false, R0, R0, 3);
    a.dp_imm(AL, OP_BIC, false, R1, R1, 3);
    a.b(NE, fast_set_32);
    let fc32_loop = a.label();
    a.bind(fc32_loop);
    a.ldr_str_imm(AL, true, false, false, true, false, R0, R3, 4);
    a.dp_imm(AL, OP_SUB, true, R12, R12, 1);
    a.ldr_str_imm(AL, false, false, false, true, false, R1, R3, 4);
    a.b(NE, fc32_loop);
    a.b(AL, swi_complete);

    a.bind(fast_set_32);
    a.ldr_str_imm(AL, true, false, true, true, false, R0, R3, 0);
    let fs32_loop = a.label();
    a.bind(fs32_loop);
    a.ldr_str_imm(AL, false, false, false, true, false, R1, R3, 4);
    a.dp_imm(AL, OP_SUB, true, R12, R12, 1);
    a.b(NE, fs32_loop);
    a.b(AL, swi_complete);

    // swi_sqrt
    a.bind(swi_sqrt);
    a.mov_imm(AL, R1, 0x4000_0000);
    a.mov_imm(AL, R2, 0);
    let sqrt_loop = a.label();
    a.bind(sqrt_loop);
    a.dp_reg(AL, OP_ORR, false, R1, R3, R2, LSL, 0);
    a.cmp_reg(AL, R0, R3);
    a.dp_reg(GE, OP_SUB, false, R0, R0, R3, LSL, 0);
    a.mov_reg(AL, false, R2, R2, LSR, 1);
    a.dp_reg(GE, OP_ORR, false, R2, R2, R1, LSL, 0);
    a.mov_reg(AL, true, R1, R1, LSR, 2);
    a.b(NE, sqrt_loop);
    a.mov_reg(AL, false, R0, R2, LSL, 0);
    a.b(AL, swi_complete);

    // crc_table + swi_get_crc16
    let crc_table = a.label();
    a.bind(crc_table);
    for h in CRC_TABLE {
        a.emit_u16(h);
    }

    a.bind(swi_get_crc16);
    let crc_done = a.label();
    let crc_loop = a.label();
    a.stmdb(AL, true, SP, 1 << R5);
    a.mov_imm(AL, R4, 0x1E);
    a.adr(LR, crc_table);
    a.dp_imm(AL, OP_BIC, false, R0, R0, 0xFF00_0000);
    a.dp_imm(AL, OP_BIC, false, R0, R0, 0x00FF_0000);
    a.mov_reg(AL, true, R2, R2, LSR, 1);
    a.b(EQ, crc_done);

    a.bind(crc_loop);
    a.ldrh_strh_imm(AL, true, false, true, false, R1, R3, 2);
    for (st, si) in [(LSL, 1), (LSR, 3), (LSR, 7), (LSR, 11)] {
        a.dp_reg(AL, OP_AND, false, R4, R5, R0, LSL, 1);
        a.ldrh_reg(AL, LR, R12, R5);
        a.mov_reg(AL, false, R0, R0, LSR, 4);
        a.dp_reg(AL, OP_EOR, false, R0, R0, R12, LSL, 0);

        a.dp_reg(AL, OP_AND, false, R4, R5, R3, st, si);
        a.ldrh_reg(AL, LR, R12, R5);
        a.dp_reg(AL, OP_EOR, false, R0, R0, R12, LSL, 0);
    }
    a.dp_imm(AL, OP_SUB, true, R2, R2, 1);
    a.b(NE, crc_loop);

    a.bind(crc_done);
    a.ldmia(AL, true, SP, 1 << R5);
    a.b(AL, swi_complete);

    // swi_is_debugger
    a.bind(swi_is_debugger);
    a.mov_imm(AL, R0, 0);
    a.b(AL, swi_complete);

    // swi_bit_unpack
    a.bind(swi_bit_unpack);
    a.stmdb(AL, true, SP, (1 << R5) | (1 << R6) | (1 << R7) | (1 << R8) | (1 << R9));
    a.ldrh_strh_imm(AL, true, true, true, false, R2, R3, 0);
    a.ldr_str_imm(AL, true, true, true, true, false, R2, R12, 2);
    a.ldr_str_imm(AL, true, true, true, true, false, R2, LR, 3);
    a.ldr_str_imm(AL, true, false, true, true, false, R2, R4, 4);
    a.mov_reg(AL, false, R2, R4, LSR, 31);
    a.dp_imm(AL, OP_BIC, false, R4, R4, 0x8000_0000);
    a.mov_imm(AL, R5, 1);
    a.mov_reg_rs(AL, false, R5, R5, LSL, R12);
    a.dp_imm(AL, OP_SUB, false, R5, R5, 1);
    a.mov_imm(AL, R6, 1);
    a.mov_imm(AL, R7, 0);
    a.mov_imm(AL, R8, 0);
    a.cmp_imm(AL, R12, 1);
    a.mov_reg(EQ, false, R3, R3, LSL, 3);
    a.cmp_imm(AL, R12, 2);
    a.mov_reg(EQ, false, R3, R3, LSL, 2);
    a.cmp_imm(AL, R12, 4);
    a.mov_reg(EQ, false, R3, R3, LSL, 1);

    let bu_loop = a.label();
    a.bind(bu_loop);
    a.cmp_imm(AL, R6, 1);
    a.ldr_str_imm(EQ, true, true, false, true, false, R0, R6, 1);
    a.dp_imm(EQ, OP_ORR, false, R6, R6, 0x100);
    a.dp_reg(AL, OP_AND, false, R6, R9, R5, LSL, 0);
    a.mov_reg_rs(AL, false, R6, R6, LSR, R12);
    a.cmp_imm(AL, R9, 0);
    a.tst_imm(EQ, R2, 1);
    a.dp_reg(NE, OP_ADD, false, R9, R9, R4, LSL, 0);
    a.dp_reg_rs(AL, OP_ORR, false, R7, R7, R9, LSL, R8);
    a.dp_reg(AL, OP_ADD, false, R8, R8, LR, LSL, 0);
    a.cmp_imm(AL, R8, 32);
    a.ldr_str_imm(EQ, false, false, false, true, false, R1, R7, 4);
    a.mov_imm(EQ, R7, 0);
    a.mov_imm(EQ, R8, 0);
    a.dp_imm(AL, OP_SUB, true, R3, R3, 1);
    a.b(NE, bu_loop);
    a.ldmia(AL, true, SP, (1 << R5) | (1 << R6) | (1 << R7) | (1 << R8) | (1 << R9));
    a.b(AL, swi_complete);

    // swi_lz77_decompress_wram
    a.bind(swi_lz77_wram);
    a.ldr_str_imm(AL, true, false, false, true, false, R0, R3, 4);
    a.mov_reg(AL, true, R2, R3, LSR, 8);
    a.b(EQ, swi_complete);
    let lz_w0 = a.label();
    let lz_w1 = a.label();
    let lz_w2 = a.label();
    let lz_w3 = a.label();
    a.bind(lz_w0);
    a.ldr_str_imm(AL, true, true, false, true, false, R0, R3, 1);
    a.dp_imm(AL, OP_ORR, false, R3, R3, 1 << 23);
    a.bind(lz_w1);
    a.tst_imm(AL, R3, 0x80);
    a.b(EQ, lz_w2);
    a.ldr_str_imm(AL, true, true, false, true, false, R0, R4, 1);
    a.ldr_str_imm(AL, true, true, false, true, false, R0, LR, 1);
    a.dp_reg(AL, OP_ORR, false, LR, R4, R4, LSL, 8);
    a.mov_reg(AL, false, LR, R4, LSR, 12);
    a.dp_imm(AL, OP_BIC, false, R4, R12, 0xF000);
    a.dp_imm(AL, OP_ADD, false, LR, LR, 3);
    a.dp_reg(AL, OP_SUB, false, R1, R12, R12, LSL, 0);
    a.dp_imm(AL, OP_SUB, false, R12, R12, 1);
    a.bind(lz_w3);
    a.ldr_str_imm(AL, true, true, false, true, false, R12, R4, 1);
    a.dp_imm(AL, OP_SUB, true, R2, R2, 1);
    a.ldr_str_imm(AL, false, true, false, true, false, R1, R4, 1);
    a.b(EQ, swi_complete);
    a.dp_imm(AL, OP_SUB, true, LR, LR, 1);
    a.b(NE, lz_w3);
    a.mov_reg(AL, true, R3, R3, LSL, 1);
    a.b(PL, lz_w1);
    a.b(AL, lz_w0);
    a.bind(lz_w2);
    a.ldr_str_imm(AL, true, true, false, true, false, R0, R4, 1);
    a.dp_imm(AL, OP_SUB, true, R2, R2, 1);
    a.ldr_str_imm(AL, false, true, false, true, false, R1, R4, 1);
    a.b(EQ, swi_complete);
    a.mov_reg(AL, true, R3, R3, LSL, 1);
    a.b(PL, lz_w1);
    a.b(AL, lz_w0);

    // swi_lz77_decompress_vram
    a.bind(swi_lz77_vram);
    a.ldr_str_imm(AL, true, false, false, true, false, R0, R3, 4);
    a.mov_reg(AL, true, R2, R3, LSR, 8);
    a.b(EQ, swi_complete);
    a.stmdb(AL, true, SP, 1 << R5);
    a.mov_imm(AL, R5, 0);
    let lz_v0 = a.label();
    let lz_v1 = a.label();
    let lz_v2 = a.label();
    let lz_v3 = a.label();
    a.bind(lz_v0);
    a.ldr_str_imm(AL, true, true, false, true, false, R0, R3, 1);
    a.dp_imm(AL, OP_ORR, false, R3, R3, 1 << 23);
    a.bind(lz_v1);
    a.tst_imm(AL, R3, 0x80);
    a.b(EQ, lz_v2);
    a.ldr_str_imm(AL, true, true, false, true, false, R0, R4, 1);
    a.ldr_str_imm(AL, true, true, false, true, false, R0, LR, 1);
    a.dp_reg(AL, OP_ORR, false, LR, R4, R4, LSL, 8);
    a.mov_reg(AL, false, LR, R4, LSR, 12);
    a.dp_imm(AL, OP_BIC, false, R4, R12, 0xF000);
    a.dp_imm(AL, OP_ADD, false, LR, LR, 3);
    a.dp_reg(AL, OP_SUB, false, R1, R12, R12, LSL, 0);
    a.dp_imm(AL, OP_SUB, false, R12, R12, 1);
    a.bind(lz_v3);
    a.tst_imm(AL, R1, 1);
    a.ldr_str_imm(EQ, true, true, false, true, false, R12, R5, 1);
    a.ldr_str_imm(NE, true, true, false, true, false, R12, R4, 1);
    a.dp_reg(NE, OP_ORR, false, R5, R4, R4, LSL, 8);
    a.ldrh_strh_imm(NE, false, true, false, false, R1, R4, 1);
    a.dp_imm(AL, OP_ADD, false, R1, R1, 1);
    a.dp_imm(AL, OP_SUB, true, R2, R2, 1);
    a.ldmia(EQ, true, SP, 1 << R5);
    a.b(EQ, swi_complete);
    a.dp_imm(AL, OP_SUB, true, LR, LR, 1);
    a.b(NE, lz_v3);
    a.mov_reg(AL, true, R3, R3, LSL, 1);
    a.b(PL, lz_v1);
    a.b(AL, lz_v0);
    a.bind(lz_v2);
    a.tst_imm(AL, R1, 1);
    a.ldr_str_imm(EQ, true, true, false, true, false, R0, R5, 1);
    a.ldr_str_imm(NE, true, true, false, true, false, R0, R4, 1);
    a.dp_reg(NE, OP_ORR, false, R5, R4, R4, LSL, 8);
    a.ldrh_strh_imm(NE, false, true, false, false, R1, R4, 1);
    a.dp_imm(AL, OP_ADD, false, R1, R1, 1);
    a.dp_imm(AL, OP_SUB, true, R2, R2, 1);
    a.ldmia(EQ, true, SP, 1 << R5);
    a.b(EQ, swi_complete);
    a.mov_reg(AL, true, R3, R3, LSL, 1);
    a.b(PL, lz_v1);
    a.b(AL, lz_v0);

    // swi_huffman_decompress (stub matching FreeBIOS)
    a.bind(swi_huffman);
    a.b(AL, swi_complete);

    // swi_runlength_decompress_vram / wram
    a.bind(swi_rle);
    a.ldr_str_imm(AL, true, false, false, true, false, R0, R3, 4);
    a.mov_reg(AL, false, R2, R3, LSR, 8);
    let rle_0 = a.label();
    let rle_1 = a.label();
    let rle_2a = a.label();
    let rle_2b = a.label();
    a.bind(rle_0);
    a.ldr_str_imm(AL, true, true, false, true, false, R0, R3, 1);
    a.tst_imm(AL, R3, 0x80);
    a.dp_imm(AL, OP_AND, false, R3, R3, 0x7F);
    a.b(EQ, rle_1);
    a.ldr_str_imm(AL, true, true, false, true, false, R0, R12, 1);
    a.dp_imm(AL, OP_ADD, false, R3, R3, 3);
    a.bind(rle_2a);
    a.ldr_str_imm(AL, false, true, false, true, false, R1, R12, 1);
    a.dp_imm(AL, OP_SUB, true, R2, R2, 1);
    a.b(EQ, swi_complete);
    a.dp_imm(AL, OP_SUB, true, R3, R3, 1);
    a.b(NE, rle_2a);
    a.b(AL, rle_0);
    a.bind(rle_1);
    a.dp_imm(AL, OP_ADD, false, R3, R3, 1);
    a.bind(rle_2b);
    a.ldr_str_imm(AL, true, true, false, true, false, R0, R12, 1);
    a.dp_imm(AL, OP_SUB, true, R2, R2, 1);
    a.ldr_str_imm(AL, false, true, false, true, false, R1, R12, 1);
    a.b(EQ, swi_complete);
    a.dp_imm(AL, OP_SUB, true, R3, R3, 1);
    a.b(NE, rle_2b);
    a.b(AL, rle_0);

    // ARM9-only: diff unfilters.
    if is_arm9 {
        a.bind(swi_diff_8bit);
        a.ldr_str_imm(AL, true, false, false, true, false, R0, R3, 4);
        a.ldr_str_imm(AL, true, true, false, true, false, R0, R12, 1);
        a.mov_reg(AL, false, R2, R3, LSR, 8);
        a.ldr_str_imm(AL, false, true, false, true, false, R1, R12, 1);
        a.dp_imm(AL, OP_SUB, false, R2, R2, 1);
        let d8_loop = a.label();
        a.bind(d8_loop);
        a.ldr_str_imm(AL, true, true, false, true, false, R0, R3, 1);
        a.dp_imm(AL, OP_SUB, true, R2, R2, 1);
        a.dp_reg(AL, OP_ADD, false, R12, R12, R3, LSL, 0);
        a.ldr_str_imm(AL, false, true, false, true, false, R1, R12, 1);
        a.b(NE, d8_loop);
        a.b(AL, swi_complete);

        a.bind(swi_diff_16bit);
        a.ldr_str_imm(AL, true, false, false, true, false, R0, R3, 4);
        a.ldrh_strh_imm(AL, true, false, true, false, R0, R12, 2);
        a.mov_reg(AL, false, R2, R3, LSR, 8);
        a.ldrh_strh_imm(AL, false, false, true, false, R1, R12, 2);
        a.dp_imm(AL, OP_BIC, false, R2, R2, 1);
        a.dp_imm(AL, OP_SUB, false, R2, R2, 2);
        let d16_loop = a.label();
        a.bind(d16_loop);
        a.ldrh_strh_imm(AL, true, false, true, false, R0, R3, 2);
        a.dp_imm(AL, OP_SUB, true, R2, R2, 2);
        a.dp_reg(AL, OP_ADD, false, R12, R12, R3, LSL, 0);
        a.ldrh_strh_imm(AL, false, false, true, false, R1, R12, 2);
        a.b(NE, d16_loop);
        a.b(AL, swi_complete);
    }

    // ARM7-only: sine, pitch, volume tables + swi_get_boot_procs.
    let volume_table = a.label();
    if !is_arm9 {
        let sine_table = a.label();
        a.bind(sine_table);
        for h in SINE_TABLE {
            a.emit_u16(h);
        }
        a.bind(swi_get_sine);
        a.dp_reg(AL, OP_ADD, false, R0, R0, R0, LSL, 0);
        a.adr(R1, sine_table);
        a.ldrh_reg(AL, R1, R0, R0);
        a.b(AL, swi_complete);

        let pitch_table = a.label();
        a.bind(pitch_table);
        for h in PITCH_TABLE {
            a.emit_u16(h);
        }
        let pitch_table_ptr = a.label();
        a.bind(pitch_table_ptr);
        a.word_label(pitch_table, 0);

        a.bind(swi_get_pitch);
        a.dp_reg(AL, OP_ADD, false, R0, R0, R0, LSL, 0);
        a.ldr_pc(R1, pitch_table_ptr);
        a.ldrh_reg(AL, R1, R0, R0);
        a.b(AL, swi_complete);

        a.bind(volume_table);
        a.emit_bytes(&VOLUME_TABLE);
        // padding_b
        a.emit_u32(0);

        a.bind(swi_get_boot_procs);
        a.mov_imm(AL, R0, 0x2E);
        a.mov_imm(AL, R1, 0x3C);
        a.mov_imm(AL, R2, 0xFF);
        a.dp_imm(AL, OP_ORR, false, R0, R0, 0x0A00);
        a.dp_imm(AL, OP_ORR, false, R1, R1, 0x2C00);
        a.dp_imm(AL, OP_ORR, false, R2, R2, 0x0500);
        a.b(AL, swi_complete);
    }

    // swi_custom_halt_post
    a.bind(swi_custom_halt_post);
    a.mov_imm(AL, R1, 0x0400_0000);
    a.ldr_str_imm(AL, false, true, true, true, false, R1, R0, if is_arm9 { 0x300 } else { 0x301 });
    a.b(AL, swi_complete);

    // interrupt_handler
    a.bind(interrupt_handler);
    a.stmdb(AL, true, SP, (1 << R0) | (1 << R1) | (1 << R2) | (1 << R3) | (1 << R12) | (1 << LR));
    if is_arm9 {
        a.cp15(AL, true, 0, R0, 9, 1, 0);
        a.dp_imm(AL, OP_BIC, false, R0, R0, 0xFF);
        a.dp_imm(AL, OP_ADD, false, R0, R0, 0x4000);
    } else {
        a.mov_imm(AL, R0, 0x0400_0000);
    }
    a.mov_reg(AL, false, LR, PC, LSL, 0);
    a.ldr_str_imm(AL, true, false, true, false, false, R0, PC, 4);
    a.ldmia(AL, true, SP, (1 << R0) | (1 << R1) | (1 << R2) | (1 << R3) | (1 << R12) | (1 << LR));
    a.dp_imm(AL, OP_SUB, true, LR, PC, 4);

    if !is_arm9 {
        a.bind(swi_get_volume);
        a.adr(R1, volume_table);
        a.ldr_str_reg(AL, true, true, true, true, R1, R0, R0, LSL, 0);
        a.b(AL, swi_complete);
    }

    // stack_pointer_irq + swi_soft_reset
    let stack_pointer_irq = a.label();
    a.bind(stack_pointer_irq);
    a.emit_u32(0x0380_FFDC);

    a.bind(swi_soft_reset);
    a.mov_imm(AL, R0, 0x0400_0000);
    a.mov_imm(AL, R1, 0x80);
    a.mov_imm(AL, R2, 0);
    let sr_loop = a.label();
    a.bind(sr_loop);
    a.ldr_str_imm(AL, false, false, true, false, true, R0, R2, 4);
    a.dp_imm(AL, OP_SUB, true, R1, R1, 1);
    a.b(NE, sr_loop);
    a.ldr_pc(R1, stack_pointer_irq);
    a.mov_imm(AL, R3, 0xD3);
    a.msr_reg(AL, false, 0xF, R3); // CPSR_fsxc
    a.mov_reg(AL, false, SP, R1, LSL, 0);
    a.mov_reg(AL, false, LR, R2, LSL, 0);
    a.msr_reg(AL, true, 0xF, R2); // SPSR_fsxc
    a.mov_imm(AL, R3, 0xD2);
    a.msr_reg(AL, false, 0xF, R3);
    a.dp_imm(AL, OP_SUB, false, R1, SP, 0xDC - 0xB0);
    a.mov_reg(AL, false, LR, R2, LSL, 0);
    a.msr_reg(AL, true, 0xF, R2);
    a.mov_imm(AL, R3, 0x5F);
    a.msr_reg(AL, false, 0xF, R3);
    a.dp_imm(AL, OP_SUB, false, R1, SP, 0xDC);
    a.ldmia(AL, false, R0, 0x1FFF);
    a.mov_reg(AL, true, PC, LR, LSL, 0);

    a.finish(if is_arm9 { ARM9_BIOS_SIZE } else { ARM7_BIOS_SIZE })
}

/// Generates the 4 KB NTR ARM9 FreeBIOS image.
#[must_use]
pub fn free_bios_ntr_arm9() -> Box<[u8; ARM9_BIOS_SIZE]> {
    let data = assemble_bios(true);
    let mut out = Box::new([0u8; ARM9_BIOS_SIZE]);
    out.copy_from_slice(&data);
    out
}

/// Generates the 16 KB NTR ARM7 FreeBIOS image.
#[must_use]
pub fn free_bios_ntr_arm7() -> Box<[u8; ARM7_BIOS_SIZE]> {
    let data = assemble_bios(false);
    let mut out = Box::new([0u8; ARM7_BIOS_SIZE]);
    out.copy_from_slice(&data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simple self-contained SHA-256 for verifying exact byte parity with FreeBIOS_Data.h.
    fn sha256_hex(data: &[u8]) -> String {
        const K: [u32; 64] = [
            0x428a_2f98,
            0x7137_4491,
            0xb5c0_fbcf,
            0xe9b5_dba5,
            0x3956_c25b,
            0x59f1_11f1,
            0x923f_82a4,
            0xab1c_5ed5,
            0xd807_aa98,
            0x1283_5b01,
            0x2431_85be,
            0x550c_7dc3,
            0x72be_5d74,
            0x80de_b1fe,
            0x9bdc_06a7,
            0xc19b_f174,
            0xe49b_69c1,
            0xefbe_4786,
            0x0fc1_9dc6,
            0x240c_a1cc,
            0x2de9_2c6f,
            0x4a74_84aa,
            0x5cb0_a9dc,
            0x76f9_88da,
            0x983e_5152,
            0xa831_c66d,
            0xb003_27c8,
            0xbf59_7fc7,
            0xc6e0_0bf3,
            0xd5a7_9147,
            0x06ca_6351,
            0x1429_2967,
            0x27b7_0a85,
            0x2e1b_2138,
            0x4d2c_6dfc,
            0x5338_0d13,
            0x650a_7354,
            0x766a_0abb,
            0x81c2_c92e,
            0x9272_2c85,
            0xa2bf_e8a1,
            0xa81a_664b,
            0xc24b_8b70,
            0xc76c_51a3,
            0xd192_e819,
            0xd699_0624,
            0xf40e_3585,
            0x106a_a070,
            0x19a4_c116,
            0x1e37_6c08,
            0x2748_774c,
            0x34b0_bcb5,
            0x391c_0cb3,
            0x4ed8_aa4a,
            0x5b9c_ca4f,
            0x682e_6ff3,
            0x748f_82ee,
            0x78a5_636f,
            0x84c8_7814,
            0x8cc7_0208,
            0x90be_fffa,
            0xa450_6ceb,
            0xbef9_a3f7,
            0xc671_78f2,
        ];
        let mut h: [u32; 8] = [
            0x6a09_e667,
            0xbb67_ae85,
            0x3c6e_f372,
            0xa54f_f53a,
            0x510e_527f,
            0x9b05_688c,
            0x1f83_d9ab,
            0x5be0_cd19,
        ];
        let mut msg = data.to_vec();
        let bit_len = (data.len() as u64) * 8;
        msg.push(0x80);
        while (msg.len() % 64) != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_be_bytes());
        for chunk in msg.as_chunks::<64>().0 {
            let mut w = [0u32; 64];
            for i in 0..16 {
                w[i] = u32::from_be_bytes([
                    chunk[i * 4],
                    chunk[i * 4 + 1],
                    chunk[i * 4 + 2],
                    chunk[i * 4 + 3],
                ]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let t2 = s0.wrapping_add(maj);
                hh = g;
                g = f;
                f = e;
                e = d.wrapping_add(t1);
                d = c;
                c = b;
                b = a;
                a = t1.wrapping_add(t2);
            }
            for (dst, add) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
                *dst = dst.wrapping_add(add);
            }
        }
        h.iter().map(|x| format!("{x:08x}")).collect()
    }

    #[test]
    fn free_bios_matches_melonds_byte_for_byte() {
        let arm9 = free_bios_ntr_arm9();
        assert_eq!(
            sha256_hex(&arm9[..]),
            "e10e164e7d82c83cbf763388d0c3c8fb33e48451c39cbe3a052e589aa645de74"
        );
        let arm7 = free_bios_ntr_arm7();
        assert_eq!(
            sha256_hex(&arm7[..]),
            "a067b0e483fc16fbcb9294d6b7a1ac86f7dc41a4407654ec3bc554d0809ae76a"
        );
    }
}
