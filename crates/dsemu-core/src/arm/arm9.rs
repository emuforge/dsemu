//! ARM946E-S (ARMv5TE) processor with CP15, ITCM (32 KB), DTCM (16 KB), and Protection Unit.

use super::{ArmBus, ArmCore, ArmState, branch, decode};

/// Physical size of ARM9 Instruction TCM (32 KB).
pub const ITCM_PHYSICAL_SIZE: usize = 0x8000;
/// Physical size of ARM9 Data TCM (16 KB).
pub const DTCM_PHYSICAL_SIZE: usize = 0x4000;

/// Average cache timing matching melonDS (`CP15.cpp`).
const DATA_CACHE_TIMING: u8 = 3;
const CODE_CACHE_TIMING: i32 = 3;

/// ARM946E-S processor state including CP15 and TCM memories.
#[derive(Clone)]
pub struct Arm9 {
    /// Core ARM registers and pipeline state.
    pub state: ArmState,
    /// CP15 Control register (`c1,c0,0`).
    pub cp15_control: u32,
    /// Pseudo-RNG seed for ICache replacement.
    pub rng_seed: u32,
    /// Trace Process ID (`c13,c0,1`).
    pub trace_process_id: u32,
    /// DTCM region register (`c9,c1,0`).
    pub dtcm_setting: u32,
    /// ITCM region register (`c9,c1,1`).
    pub itcm_setting: u32,
    /// Active ITCM mapped size (bytes; 0 when disabled).
    pub itcm_size: u32,
    /// Active DTCM base address (`0xFFFF_FFFF` when disabled).
    pub dtcm_base: u32,
    /// Active DTCM mask (`0` when disabled).
    pub dtcm_mask: u32,
    /// Cached code cycle cost for the current 4 KB page (`0xFF` = cacheable).
    pub region_code_cycles: i32,

    /// 32 KB Instruction TCM.
    pub itcm: Box<[u8; ITCM_PHYSICAL_SIZE]>,
    /// 16 KB Data TCM.
    pub dtcm: Box<[u8; DTCM_PHYSICAL_SIZE]>,

    /// PU code cacheable bitmask (8 regions).
    pub pu_code_cacheable: u32,
    /// PU data cacheable bitmask (8 regions).
    pub pu_data_cacheable: u32,
    /// PU data write-buffer bitmask (8 regions).
    pub pu_data_cache_write: u32,
    /// PU code access permissions (4 bits per region).
    pub pu_code_rw: u32,
    /// PU data access permissions (4 bits per region).
    pub pu_data_rw: u32,
    /// PU region base/size/enable registers (8 regions).
    pub pu_region: [u32; 8],

    /// Privileged-mode PU attributes per 4 KB page (1 MB).
    pub pu_priv_map: Box<[u8; 0x10_0000]>,
    /// User-mode PU attributes per 4 KB page (1 MB).
    pub pu_user_map: Box<[u8; 0x10_0000]>,
    /// Whether User-mode PU map is currently active (`(CPSR & 0x1F) == 0x10`).
    pub pu_use_user: bool,

    /// Cached per-4 KB page timings `[code, 16N, 32N, 32S]` (4 MB).
    pub mem_timings: Box<[[u8; 4]; 0x10_0000]>,
}

#[inline(always)]
fn read_u16_pow2<const N: usize>(buf: &[u8; N], addr: u32) -> u16 {
    let off = (addr as usize) & (N - 2);
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline(always)]
fn read_u32_pow2<const N: usize>(buf: &[u8; N], addr: u32) -> u32 {
    let off = (addr as usize) & (N - 4);
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline(always)]
fn write_u16_pow2<const N: usize>(buf: &mut [u8; N], addr: u32, val: u16) {
    let off = (addr as usize) & (N - 2);
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

#[inline(always)]
fn write_u32_pow2<const N: usize>(buf: &mut [u8; N], addr: u32, val: u32) {
    let off = (addr as usize) & (N - 4);
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

impl Arm9 {
    /// Creates a new ARM946E-S processor (call `reset` with a bus before running).
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: ArmState::new(0),
            cp15_control: 0x2078,
            rng_seed: 44203,
            trace_process_id: 0,
            dtcm_setting: 0,
            itcm_setting: 0,
            itcm_size: 0,
            dtcm_base: 0xFFFF_FFFF,
            dtcm_mask: 0,
            region_code_cycles: 1,
            itcm: vec![0u8; ITCM_PHYSICAL_SIZE].into_boxed_slice().try_into().unwrap(),
            dtcm: vec![0u8; DTCM_PHYSICAL_SIZE].into_boxed_slice().try_into().unwrap(),
            pu_code_cacheable: 0,
            pu_data_cacheable: 0,
            pu_data_cache_write: 0,
            pu_code_rw: 0,
            pu_data_rw: 0,
            pu_region: [0; 8],
            pu_priv_map: vec![0u8; 0x10_0000].into_boxed_slice().try_into().unwrap(),
            pu_user_map: vec![0u8; 0x10_0000].into_boxed_slice().try_into().unwrap(),
            pu_use_user: false,
            mem_timings: vec![[1u8; 4]; 0x10_0000].into_boxed_slice().try_into().unwrap(),
        }
    }

    /// Resets CP15, TCMs, and PU maps.
    pub fn cp15_reset<B: ArmBus>(&mut self, bus: &B) {
        self.cp15_control = 0x2078;
        self.rng_seed = 44203;
        self.trace_process_id = 0;
        self.dtcm_setting = 0;
        self.itcm_setting = 0;
        self.itcm.fill(0);
        self.dtcm.fill(0);
        self.itcm_size = 0;
        self.dtcm_base = 0xFFFF_FFFF;
        self.dtcm_mask = 0;
        self.pu_code_cacheable = 0;
        self.pu_data_cacheable = 0;
        self.pu_data_cache_write = 0;
        self.pu_code_rw = 0;
        self.pu_data_rw = 0;
        self.pu_region = [0; 8];
        self.pu_use_user = false;
        self.update_pu_regions(bus, true);
    }

    /// Resets CPU registers and jumps to the reset exception vector (`0xFFFF_0000`).
    pub fn reset<B: ArmBus>(&mut self, bus: &mut B) {
        self.pu_use_user = false;
        self.state.reset_regs();
        let vec = self.state.exception_base;
        self.jump_to(bus, vec, false);
    }

    #[inline(always)]
    fn pu_attr(&self, page: usize) -> u8 {
        if self.pu_use_user {
            self.pu_user_map[page & 0xF_FFFF]
        } else {
            self.pu_priv_map[page & 0xF_FFFF]
        }
    }

    /// Updates DTCM base/mask from `cp15_control` and `dtcm_setting`.
    pub fn update_dtcm_setting(&mut self) {
        if (self.cp15_control & (1 << 16)) != 0 {
            let mut size = 0x200u32 << ((self.dtcm_setting >> 1) & 0x1F);
            if size < 0x1000 {
                size = 0x1000;
            }
            let mask = 0xFFFF_F000 & !size.wrapping_sub(1);
            let base = self.dtcm_setting & mask;
            self.dtcm_base = base;
            self.dtcm_mask = mask;
        } else {
            self.dtcm_base = 0xFFFF_FFFF;
            self.dtcm_mask = 0;
        }
    }

    /// Updates ITCM mapped size from `cp15_control` and `itcm_setting`.
    pub fn update_itcm_setting(&mut self) {
        if (self.cp15_control & (1 << 18)) != 0 {
            self.itcm_size = 0x200u32 << ((self.itcm_setting >> 1) & 0x1F);
        } else {
            self.itcm_size = 0;
        }
    }

    fn apply_pu_region_maps(&mut self, n: u32) -> Option<(u32, u32)> {
        if (self.cp15_control & 1) == 0 {
            return None;
        }
        let rgn = self.pu_region[n as usize];
        if (rgn & 1) == 0 {
            return None;
        }

        let coderw = (self.pu_code_rw >> (4 * n)) & 0xF;
        let datarw = (self.pu_data_rw >> (4 * n)) & 0xF;

        let codecache = if (self.cp15_control & (1 << 12)) != 0 {
            (self.pu_code_cacheable >> n) & 1
        } else {
            0
        };
        let (datacache, datawrite) = if (self.cp15_control & (1 << 2)) != 0 {
            ((self.pu_data_cacheable >> n) & 1, (self.pu_data_cache_write >> n) & 1)
        } else {
            (0, 0)
        };

        let size = (((rgn >> 1) & 0x1F) as i32 - 11).max(0) as u32;
        let start = ((rgn >> 12) >> size) << size;
        let end = (start + (1u32 << size)).min(0x10_0000);

        let mut usermask = 0u8;
        let mut privmask = 0u8;

        match datarw {
            1 => privmask |= 0x03,
            2 => {
                privmask |= 0x03;
                usermask |= 0x01;
            }
            3 => {
                privmask |= 0x03;
                usermask |= 0x03;
            }
            5 => privmask |= 0x01,
            6 => {
                privmask |= 0x01;
                usermask |= 0x01;
            }
            _ => {}
        }

        match coderw {
            1 | 5 => privmask |= 0x04,
            2 | 3 | 6 => {
                privmask |= 0x04;
                usermask |= 0x04;
            }
            _ => {}
        }

        if (datacache & 1) != 0 {
            privmask |= 0x10;
            usermask |= 0x10;
            if (datawrite & 1) != 0 {
                privmask |= 0x20;
                usermask |= 0x20;
            }
        }
        if (codecache & 1) != 0 {
            privmask |= 0x40;
            usermask |= 0x40;
        }

        let s = start as usize;
        let e = end as usize;
        self.pu_user_map[s..e].fill(usermask);
        self.pu_priv_map[s..e].fill(privmask);
        Some((start, end))
    }

    /// Updates a single PU region's permission/cache maps and timing entries.
    pub fn update_pu_region<B: ArmBus>(&mut self, bus: &B, n: u32) {
        if let Some((start, end)) = self.apply_pu_region_maps(n) {
            self.update_region_timings(bus, start, end);
        }
    }

    /// Recomputes all 8 PU regions (or sets default disabled-PU attributes).
    pub fn update_pu_regions<B: ArmBus>(&mut self, bus: &B, update_all: bool) {
        if (self.cp15_control & 1) == 0 {
            let mut mask = 0x07u8;
            if (self.cp15_control & (1 << 2)) != 0 {
                mask |= 0x30;
            }
            if (self.cp15_control & (1 << 12)) != 0 {
                mask |= 0x40;
            }
            self.pu_user_map.fill(mask);
            self.pu_priv_map.fill(mask);
            self.update_region_timings(bus, 0, 0x10_0000);
            return;
        }

        if update_all {
            self.pu_user_map.fill(0);
            self.pu_priv_map.fill(0);
            for n in 0..8 {
                let _ = self.apply_pu_region_maps(n);
            }
            self.update_region_timings(bus, 0, 0x10_0000);
        } else {
            for n in 0..8 {
                self.update_pu_region(bus, n);
            }
        }
    }

    /// Refreshes per-4 KB page timing entries from the bus timing table.
    pub fn update_region_timings<B: ArmBus>(&mut self, bus: &B, addr_start: u32, addr_end: u32) {
        let shift = u32::from(bus.arm9_clock_shift());
        let s = addr_start as usize;
        let e = (addr_end as usize).min(0x10_0000);
        if s >= e {
            return;
        }
        let pu_map: &[u8; 0x10_0000] =
            if self.pu_use_user { &self.pu_user_map } else { &self.pu_priv_map };

        #[inline(always)]
        fn make_row(pu: u8, bt: [u8; 4], shift: u32) -> [u8; 4] {
            let c = if (pu & 0x40) != 0 { 0xFF } else { bt[2].wrapping_shl(shift) };
            if (pu & 0x10) != 0 {
                [c, DATA_CACHE_TIMING, DATA_CACHE_TIMING, 1]
            } else {
                [c, bt[0].wrapping_shl(shift), bt[2].wrapping_shl(shift), bt[3].wrapping_shl(shift)]
            }
        }

        let mut i = s;
        while i < e && (i & 3) != 0 {
            let bt = bus.arm9_bus_timings(i >> 2);
            self.mem_timings[i] = make_row(pu_map[i], bt, shift);
            i += 1;
        }

        let aligned_end = e & !3;
        while i < aligned_end {
            let bt = bus.arm9_bus_timings(i >> 2);
            let p0 = pu_map[i];
            let p1 = pu_map[i + 1];
            let p2 = pu_map[i + 2];
            let p3 = pu_map[i + 3];
            if ((p0 ^ p1) | (p0 ^ p2) | (p0 ^ p3)) & 0x50 == 0 {
                let row = make_row(p0, bt, shift);
                self.mem_timings[i] = row;
                self.mem_timings[i + 1] = row;
                self.mem_timings[i + 2] = row;
                self.mem_timings[i + 3] = row;
            } else {
                self.mem_timings[i] = make_row(p0, bt, shift);
                self.mem_timings[i + 1] = make_row(p1, bt, shift);
                self.mem_timings[i + 2] = make_row(p2, bt, shift);
                self.mem_timings[i + 3] = make_row(p3, bt, shift);
            }
            i += 4;
        }

        while i < e {
            let bt = bus.arm9_bus_timings(i >> 2);
            self.mem_timings[i] = make_row(pu_map[i], bt, shift);
            i += 1;
        }
    }

    /// Fetches a 32-bit instruction word and sets `state.code_cycles`.
    #[inline(always)]
    pub fn code_read32<B: ArmBus>(&mut self, bus: &mut B, addr: u32, branch: bool) -> u32 {
        if addr < self.itcm_size {
            self.state.code_cycles = 1;
            return read_u32_pow2(&self.itcm, addr);
        }

        let mut cc = self.region_code_cycles;
        if cc == 0xFF {
            if branch || (addr & 0x1F) == 0 {
                cc = CODE_CACHE_TIMING;
            } else {
                cc = 1;
            }
        }
        self.state.code_cycles = cc;
        bus.arm9_read32(addr)
    }

    /// Triggers an ARM9 Prefetch Abort exception.
    pub fn prefetch_abort<B: ArmBus>(&mut self, bus: &mut B) {
        let old_cpsr = self.state.cpsr;
        let new_cpsr = (old_cpsr & !0xBF) | 0x97;
        self.state.cpsr = new_cpsr;
        self.update_mode(old_cpsr, new_cpsr, false);

        if (self.pu_attr((self.state.exception_base >> 12) as usize) & 0x04) == 0 {
            bus.stop_bad_exception_region();
            return;
        }
        self.state.r_abt[2] = old_cpsr;
        self.state.r[14] =
            self.state.r[15].wrapping_add(if (old_cpsr & 0x20) != 0 { 2 } else { 0 });
        let vec = self.state.exception_base.wrapping_add(0x0C);
        self.jump_to(bus, vec, false);
    }

    /// Triggers an ARM9 Data Abort exception.
    pub fn data_abort<B: ArmBus>(&mut self, bus: &mut B) {
        let old_cpsr = self.state.cpsr;
        let new_cpsr = (old_cpsr & !0xBF) | 0x97;
        self.state.cpsr = new_cpsr;
        self.update_mode(old_cpsr, new_cpsr, false);
        self.state.r_abt[2] = old_cpsr;
        self.state.r[14] =
            self.state.r[15].wrapping_add(if (old_cpsr & 0x20) != 0 { 4 } else { 0 });
        let vec = self.state.exception_base.wrapping_add(0x10);
        self.jump_to(bus, vec, false);
    }

    /// Executes ARM9 instructions until `bus.cpu_timestamp(0) >= bus.cpu_target(0)` or halted.
    pub fn execute<B: ArmBus>(&mut self, bus: &mut B) {
        let pending_halt = bus.take_halt_req(0);
        if pending_halt != 0 {
            self.state.halt(pending_halt);
        }

        if self.state.halted != 0 {
            if self.state.halted == 2 {
                self.state.halted = 0;
            } else if bus.halt_interrupted(0) {
                self.state.halted = 0;
                if bus.ime_enabled(0) {
                    self.trigger_irq(bus);
                }
            } else {
                let target = bus.cpu_target(0);
                bus.set_cpu_timestamp(0, target);
                return;
            }
        }

        while bus.cpu_timestamp(0) < bus.cpu_target(0) {
            if (self.state.cpsr & 0x20) != 0 {
                // THUMB
                self.state.r[15] = self.state.r[15].wrapping_add(2);
                self.state.cur_instr = self.state.next_instr[0];
                self.state.next_instr[0] = self.state.next_instr[1];
                if (self.state.r[15] & 0x2) != 0 {
                    self.state.next_instr[1] >>= 16;
                    self.state.code_cycles = 0;
                } else {
                    let pc = self.state.r[15];
                    self.state.next_instr[1] = self.code_read32(bus, pc, false);
                }

                let icode = (self.state.cur_instr >> 6) & 0x3FF;
                decode::exec_thumb(self, bus, icode);
            } else {
                // ARM
                self.state.r[15] = self.state.r[15].wrapping_add(4);
                self.state.cur_instr = self.state.next_instr[0];
                self.state.next_instr[0] = self.state.next_instr[1];
                let pc = self.state.r[15];
                self.state.next_instr[1] = self.code_read32(bus, pc, false);

                let instr = self.state.cur_instr;
                if self.state.check_condition(instr >> 28) {
                    let icode = ((instr >> 4) & 0xF) | ((instr >> 16) & 0xFF0);
                    decode::exec_arm(self, bus, icode);
                } else if (instr & 0xFE00_0000) == 0xFA00_0000 {
                    branch::a_blx_imm(self, bus);
                } else {
                    self.add_cycles_c(bus);
                }
            }

            let hreq = bus.take_halt_req(0);
            if (hreq | self.state.halted) != 0 {
                if hreq != 0 {
                    self.state.halt(hreq);
                }
                if self.state.halted != 0 {
                    if self.state.halted == 1 && bus.cpu_timestamp(0) < bus.cpu_target(0) {
                        let target = bus.cpu_target(0);
                        bus.set_cpu_timestamp(0, target);
                    }
                    break;
                }
            }
            if bus.irq_pending(0) {
                self.trigger_irq(bus);
            }

            let ts = bus.cpu_timestamp(0).wrapping_add(self.state.cycles as i64 as u64);
            bus.set_cpu_timestamp(0, ts);
            self.state.cycles = 0;
        }

        if self.state.halted == 2 {
            self.state.halted = 0;
        }
    }

    /// Re-populates the instruction pipeline from `R[15]` after state restore.
    pub fn fill_pipeline<B: ArmBus>(&mut self, bus: &mut B) {
        let pc = self.state.r[15];
        if (self.state.cpsr & 0x20) != 0 {
            if (pc.wrapping_sub(2) & 0x2) != 0 {
                self.state.next_instr[0] = self.code_read32(bus, pc.wrapping_sub(4), false) >> 16;
                self.state.next_instr[1] = self.code_read32(bus, pc, false);
            } else {
                let word = self.code_read32(bus, pc.wrapping_sub(2), false);
                self.state.next_instr[0] = word;
                self.state.next_instr[1] = word >> 16;
            }
        } else {
            self.state.next_instr[0] = self.code_read32(bus, pc.wrapping_sub(4), false);
            self.state.next_instr[1] = self.code_read32(bus, pc, false);
        }
    }
}

impl Default for Arm9 {
    fn default() -> Self {
        Self::new()
    }
}

impl ArmCore for Arm9 {
    #[inline]
    fn state(&self) -> &ArmState {
        &self.state
    }

    #[inline]
    fn state_mut(&mut self) -> &mut ArmState {
        &mut self.state
    }

    #[inline]
    fn is_arm9(&self) -> bool {
        true
    }

    fn update_mode(&mut self, old_mode: u32, new_mode: u32, phony: bool) {
        if (old_mode & 0x1F) == (new_mode & 0x1F) {
            return;
        }
        self.state.swap_banks(old_mode, new_mode);
        if !phony {
            self.pu_use_user = (new_mode & 0x1F) == 0x10;
        }
    }

    fn jump_to<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, restore_cpsr: bool) {
        if restore_cpsr {
            self.restore_cpsr();
            if (self.state.cpsr & 0x20) != 0 {
                addr |= 1;
            } else {
                addr &= !1;
            }
        }

        self.region_code_cycles = i32::from(self.mem_timings[(addr >> 12) as usize][0]);

        if (addr & 1) != 0 {
            addr &= !1;
            self.state.r[15] = addr.wrapping_add(2);
            if (addr & 2) != 0 {
                self.state.next_instr[0] = self.code_read32(bus, addr.wrapping_sub(2), true) >> 16;
                self.state.cycles += self.state.code_cycles;
                self.state.next_instr[1] = self.code_read32(bus, addr.wrapping_add(2), false);
                self.state.cycles += self.state.code_cycles;
            } else {
                let w = self.code_read32(bus, addr, true);
                self.state.next_instr[0] = w;
                self.state.next_instr[1] = w >> 16;
                self.state.cycles += self.state.code_cycles;
            }
            self.state.cpsr |= 0x20;
        } else {
            addr &= !3;
            self.state.r[15] = addr.wrapping_add(4);
            self.state.next_instr[0] = self.code_read32(bus, addr, true);
            self.state.cycles += self.state.code_cycles;
            self.state.next_instr[1] = self.code_read32(bus, addr.wrapping_add(4), false);
            self.state.cycles += self.state.code_cycles;
            self.state.cpsr &= !0x20;
        }

        if (self.pu_attr((addr >> 12) as usize) & 0x04) == 0 {
            self.prefetch_abort(bus);
        }
    }

    #[inline(always)]
    fn data_read8<B: ArmBus>(&mut self, bus: &mut B, addr: u32) -> u32 {
        let page = (addr >> 12) as usize;
        if (self.pu_attr(page) & 0x01) == 0 {
            self.data_abort(bus);
            return 0;
        }
        self.state.data_region = addr;
        if addr < self.itcm_size {
            self.state.data_cycles = 1;
            return u32::from(self.itcm[(addr as usize) & (ITCM_PHYSICAL_SIZE - 1)]);
        }
        if (addr & self.dtcm_mask) == self.dtcm_base {
            self.state.data_cycles = 1;
            return u32::from(self.dtcm[(addr as usize) & (DTCM_PHYSICAL_SIZE - 1)]);
        }
        let val = u32::from(bus.arm9_read8(addr));
        self.state.data_cycles = i32::from(self.mem_timings[page][1]);
        val
    }

    #[inline(always)]
    fn data_read16<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32) -> u32 {
        let page = (addr >> 12) as usize;
        if (self.pu_attr(page) & 0x01) == 0 {
            self.data_abort(bus);
            return 0;
        }
        self.state.data_region = addr;
        addr &= !1;
        if addr < self.itcm_size {
            self.state.data_cycles = 1;
            return u32::from(read_u16_pow2(&self.itcm, addr));
        }
        if (addr & self.dtcm_mask) == self.dtcm_base {
            self.state.data_cycles = 1;
            return u32::from(read_u16_pow2(&self.dtcm, addr));
        }
        let val = u32::from(bus.arm9_read16(addr));
        self.state.data_cycles = i32::from(self.mem_timings[page][1]);
        val
    }

    #[inline(always)]
    fn data_read32<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32) -> u32 {
        let page = (addr >> 12) as usize;
        if (self.pu_attr(page) & 0x01) == 0 {
            self.data_abort(bus);
            return 0;
        }
        self.state.data_region = addr;
        addr &= !3;
        if addr < self.itcm_size {
            self.state.data_cycles = 1;
            return read_u32_pow2(&self.itcm, addr);
        }
        if (addr & self.dtcm_mask) == self.dtcm_base {
            self.state.data_cycles = 1;
            return read_u32_pow2(&self.dtcm, addr);
        }
        let val = bus.arm9_read32(addr);
        self.state.data_cycles = i32::from(self.mem_timings[page][2]);
        val
    }

    #[inline(always)]
    fn data_read32_s<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32) -> u32 {
        addr &= !3;
        if addr < self.itcm_size {
            self.state.data_cycles += 1;
            return read_u32_pow2(&self.itcm, addr);
        }
        if (addr & self.dtcm_mask) == self.dtcm_base {
            self.state.data_cycles += 1;
            return read_u32_pow2(&self.dtcm, addr);
        }
        let val = bus.arm9_read32(addr);
        self.state.data_cycles += i32::from(self.mem_timings[(addr >> 12) as usize][3]);
        val
    }

    #[inline(always)]
    fn data_write8<B: ArmBus>(&mut self, bus: &mut B, addr: u32, val: u8) {
        let page = (addr >> 12) as usize;
        if (self.pu_attr(page) & 0x02) == 0 {
            self.data_abort(bus);
            return;
        }
        self.state.data_region = addr;
        if addr < self.itcm_size {
            self.state.data_cycles = 1;
            self.itcm[(addr as usize) & (ITCM_PHYSICAL_SIZE - 1)] = val;
            return;
        }
        if (addr & self.dtcm_mask) == self.dtcm_base {
            self.state.data_cycles = 1;
            self.dtcm[(addr as usize) & (DTCM_PHYSICAL_SIZE - 1)] = val;
            return;
        }
        bus.arm9_write8(addr, val);
        self.state.data_cycles = i32::from(self.mem_timings[page][1]);
    }

    #[inline(always)]
    fn data_write16<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, val: u16) {
        let page = (addr >> 12) as usize;
        if (self.pu_attr(page) & 0x02) == 0 {
            self.data_abort(bus);
            return;
        }
        self.state.data_region = addr;
        addr &= !1;
        if addr < self.itcm_size {
            self.state.data_cycles = 1;
            write_u16_pow2(&mut self.itcm, addr, val);
            return;
        }
        if (addr & self.dtcm_mask) == self.dtcm_base {
            self.state.data_cycles = 1;
            write_u16_pow2(&mut self.dtcm, addr, val);
            return;
        }
        bus.arm9_write16(addr, val);
        self.state.data_cycles = i32::from(self.mem_timings[page][1]);
    }

    #[inline(always)]
    fn data_write32<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, val: u32) {
        let page = (addr >> 12) as usize;
        if (self.pu_attr(page) & 0x02) == 0 {
            self.data_abort(bus);
            return;
        }
        self.state.data_region = addr;
        addr &= !3;
        if addr < self.itcm_size {
            self.state.data_cycles = 1;
            write_u32_pow2(&mut self.itcm, addr, val);
            return;
        }
        if (addr & self.dtcm_mask) == self.dtcm_base {
            self.state.data_cycles = 1;
            write_u32_pow2(&mut self.dtcm, addr, val);
            return;
        }
        bus.arm9_write32(addr, val);
        self.state.data_cycles = i32::from(self.mem_timings[page][2]);
    }

    #[inline(always)]
    fn data_write32_s<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, val: u32) {
        addr &= !3;
        if addr < self.itcm_size {
            self.state.data_cycles += 1;
            write_u32_pow2(&mut self.itcm, addr, val);
            return;
        }
        if (addr & self.dtcm_mask) == self.dtcm_base {
            self.state.data_cycles += 1;
            write_u32_pow2(&mut self.dtcm, addr, val);
            return;
        }
        bus.arm9_write32(addr, val);
        self.state.data_cycles += i32::from(self.mem_timings[(addr >> 12) as usize][3]);
    }

    #[inline(always)]
    fn add_cycles_c<B: ArmBus>(&mut self, _bus: &B) {
        let num_c = if (self.state.r[15] & 2) != 0 { 0 } else { self.state.code_cycles };
        self.state.cycles += num_c;
    }

    #[inline(always)]
    fn add_cycles_ci<B: ArmBus>(&mut self, _bus: &B, num_i: i32) {
        let num_c = if (self.state.r[15] & 2) != 0 { 0 } else { self.state.code_cycles };
        self.state.cycles += num_c + num_i;
    }

    #[inline(always)]
    fn add_cycles_cdi<B: ArmBus>(&mut self, _bus: &B) {
        let num_c = if (self.state.r[15] & 2) != 0 { 0 } else { self.state.code_cycles };
        let num_d = self.state.data_cycles;
        self.state.cycles += (num_c + num_d - 6).max(num_c.max(num_d));
    }

    #[inline(always)]
    fn add_cycles_cd<B: ArmBus>(&mut self, _bus: &B) {
        let num_c = if (self.state.r[15] & 2) != 0 { 0 } else { self.state.code_cycles };
        let num_d = self.state.data_cycles;
        self.state.cycles += (num_c + num_d - 6).max(num_c.max(num_d));
    }

    fn cp15_write<B: ArmBus>(&mut self, bus: &B, id: u32, mut val: u32) {
        match id {
            0x100 => {
                let old = self.cp15_control;
                val &= 0x000F_F085;
                self.cp15_control = (self.cp15_control & !0x000F_F085) | val;
                self.update_dtcm_setting();
                self.update_itcm_setting();
                if (old & 0x1005) != (val & 0x1005) {
                    self.update_pu_regions(bus, (old & 1) != (val & 1));
                }
                self.state.exception_base =
                    if (val & (1 << 13)) != 0 { 0xFFFF_0000 } else { 0x0000_0000 };
            }
            0x200 => {
                let diff = self.pu_data_cacheable ^ val;
                self.pu_data_cacheable = val;
                for i in 0..8 {
                    if (diff & (1 << i)) != 0 {
                        self.update_pu_region(bus, i);
                    }
                }
            }
            0x201 => {
                let diff = self.pu_code_cacheable ^ val;
                self.pu_code_cacheable = val;
                for i in 0..8 {
                    if (diff & (1 << i)) != 0 {
                        self.update_pu_region(bus, i);
                    }
                }
            }
            0x300 => {
                let diff = self.pu_data_cache_write ^ val;
                self.pu_data_cache_write = val;
                for i in 0..8 {
                    if (diff & (1 << i)) != 0 {
                        self.update_pu_region(bus, i);
                    }
                }
            }
            0x500 => {
                let old = self.pu_data_rw;
                self.pu_data_rw = unpack_legacy_pu_perms(val);
                let diff = old ^ self.pu_data_rw;
                for i in 0..8 {
                    if (diff & (0xF << (i * 4))) != 0 {
                        self.update_pu_region(bus, i);
                    }
                }
            }
            0x501 => {
                let old = self.pu_code_rw;
                self.pu_code_rw = unpack_legacy_pu_perms(val);
                let diff = old ^ self.pu_code_rw;
                for i in 0..8 {
                    if (diff & (0xF << (i * 4))) != 0 {
                        self.update_pu_region(bus, i);
                    }
                }
            }
            0x502 => {
                let diff = self.pu_data_rw ^ val;
                self.pu_data_rw = val;
                for i in 0..8 {
                    if (diff & (0xF << (i * 4))) != 0 {
                        self.update_pu_region(bus, i);
                    }
                }
            }
            0x503 => {
                let diff = self.pu_code_rw ^ val;
                self.pu_code_rw = val;
                for i in 0..8 {
                    if (diff & (0xF << (i * 4))) != 0 {
                        self.update_pu_region(bus, i);
                    }
                }
            }
            0x600 | 0x601 | 0x610 | 0x611 | 0x620 | 0x621 | 0x630 | 0x631 | 0x640 | 0x641
            | 0x650 | 0x651 | 0x660 | 0x661 | 0x670 | 0x671 => {
                let idx = ((id >> 4) & 0x7) as usize;
                if self.pu_region[idx] != val {
                    self.pu_region[idx] = val;
                    self.update_pu_regions(bus, true);
                }
            }
            0x704 | 0x782 => {
                self.state.halt(1);
            }
            0x910 => {
                self.dtcm_setting = val & 0xFFFF_F03E;
                self.update_dtcm_setting();
            }
            0x911 => {
                self.itcm_setting = val & 0x0000_003E;
                self.update_itcm_setting();
            }
            0xD01 => {
                self.trace_process_id = val;
            }
            _ => {}
        }
    }

    fn cp15_read(&self, id: u32) -> u32 {
        match id {
            0x000 | 0x003 | 0x004 | 0x005 | 0x006 | 0x007 => 0x4105_9461,
            0x001 => 0x0F0D_2112,
            0x002 => (6 << 6) | (5 << 18),
            0x100 => self.cp15_control,
            0x200 => self.pu_data_cacheable,
            0x201 => self.pu_code_cacheable,
            0x300 => self.pu_data_cache_write,
            0x500 => pack_legacy_pu_perms(self.pu_data_rw),
            0x501 => pack_legacy_pu_perms(self.pu_code_rw),
            0x502 => self.pu_data_rw,
            0x503 => self.pu_code_rw,
            0x600 | 0x601 | 0x610 | 0x611 | 0x620 | 0x621 | 0x630 | 0x631 | 0x640 | 0x641
            | 0x650 | 0x651 | 0x660 | 0x661 | 0x670 | 0x671 => {
                self.pu_region[((id >> 4) & 0x7) as usize]
            }
            0x910 => self.dtcm_setting,
            0x911 => self.itcm_setting,
            0xD01 => self.trace_process_id,
            _ => 0,
        }
    }
}

#[inline]
fn unpack_legacy_pu_perms(val: u32) -> u32 {
    (val & 0x0003)
        | ((val & 0x000C) << 2)
        | ((val & 0x0030) << 4)
        | ((val & 0x00C0) << 6)
        | ((val & 0x0300) << 8)
        | ((val & 0x0C00) << 10)
        | ((val & 0x3000) << 12)
        | ((val & 0xC000) << 14)
}

#[inline]
fn pack_legacy_pu_perms(val: u32) -> u32 {
    (val & 0x0000_0003)
        | ((val & 0x0000_0030) >> 2)
        | ((val & 0x0000_0300) >> 4)
        | ((val & 0x0000_3000) >> 6)
        | ((val & 0x0003_0000) >> 8)
        | ((val & 0x0030_0000) >> 10)
        | ((val & 0x0300_0000) >> 12)
        | ((val & 0x3000_0000) >> 14)
}
