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

    /// Whether User-mode PU permissions are currently active (`(CPSR & 0x1F) == 0x10`).
    pub pu_use_user: bool,

    /// Unified per-4 KB page table `[code, 16N|PU_R, 32N|PU_W, 32S|PU_X]` (4 MB).
    /// Bit 7 of bytes 1, 2, 3 encodes active-mode Read, Write, and Execute permission.
    pub mem_timings: Box<[[u8; 4]; 0x10_0000]>,

    /// Whether a JIT backend is currently active (enables ITCM dirty tracking).
    pub jit_active: bool,
    /// 1 KB dirty page bitmask for 32 KB ITCM (32 bits = 32 x 1 KB pages).
    pub itcm_dirty: u32,
    /// Monotonic counter bumped whenever ITCM size or PU/timing mappings change.
    pub cp15_epoch: u64,
    /// True when every 4 KB page of primary Main RAM (`0x0200_0000..0x0240_0000`) has uniform
    /// read+write PU permissions and identical data access timings.
    pub main_ram_fast_rw: bool,
    /// Uniform Main RAM 16-bit non-sequential data timing (valid when `main_ram_fast_rw`).
    pub main_ram_t16: u8,
    /// Uniform Main RAM 32-bit non-sequential data timing (valid when `main_ram_fast_rw`).
    pub main_ram_t32: u8,
    /// Uniform Main RAM 32-bit sequential data timing (valid when `main_ram_fast_rw`).
    pub main_ram_t32s: u8,
    /// True when every 4 KB page of primary Main RAM (`0x0200_0000..0x0240_0000`) has uniform
    /// execute permission (`entry[3] & 0x80 != 0`) and identical code fetch timing (`entry[0]`).
    pub main_ram_fast_exec: bool,
    /// Uniform Main RAM `region_code_cycles` (`entry[0]`, valid when `main_ram_fast_exec`).
    pub main_ram_rcc: u8,
    /// True when every 4 KB page of active ITCM (`0..itcm_size.min(32 KB)`) has PU read permission.
    pub itcm_fast_rd: bool,
    /// True when every 4 KB page of active ITCM (`0..itcm_size.min(32 KB)`) has uniform PU execute permission.
    pub itcm_fast_exec: bool,
    /// Uniform ITCM `region_code_cycles` (`mem_timings[0][0]`, valid when `itcm_fast_exec`).
    pub itcm_rcc: u8,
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

#[inline(always)]
fn arm9_seq_cycles(addr: u32, itcm_size: u32, rcc: i32) -> i32 {
    if addr < itcm_size {
        1
    } else if rcc == 0xFF {
        1 + (i32::from((addr & 0x1F) == 0) << 1)
    } else {
        rcc
    }
}

#[inline(always)]
fn arm9_branch_cycles(addr: u32, itcm_size: u32, rcc: i32) -> i32 {
    if addr < itcm_size {
        1
    } else if rcc == 0xFF {
        CODE_CACHE_TIMING
    } else {
        rcc
    }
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
            pu_use_user: false,
            mem_timings: vec![[1u8; 4]; 0x10_0000].into_boxed_slice().try_into().unwrap(),
            jit_active: false,
            itcm_dirty: 0,
            cp15_epoch: 1,
            main_ram_fast_rw: false,
            main_ram_t16: 3,
            main_ram_t32: 3,
            main_ram_t32s: 1,
            main_ram_fast_exec: false,
            main_ram_rcc: 1,
            itcm_fast_rd: false,
            itcm_fast_exec: false,
            itcm_rcc: 1,
        }
    }

    /// Recomputes whether primary Main RAM (`0x0200_0000..0x0240_0000`) and ITCM have uniform timings.
    fn refresh_main_ram_fast_info(&mut self) {
        self.cp15_epoch = self.cp15_epoch.wrapping_add(1);
        let first = self.mem_timings[0x02000];
        let mut uniform_rw = (first[1] & 0x80) != 0 && (first[2] & 0x80) != 0;
        let mut uniform_exec = (first[3] & 0x80) != 0;
        if uniform_rw || uniform_exec {
            for entry in &self.mem_timings[0x02001..0x02400] {
                if uniform_rw
                    && (entry[1] != first[1] || entry[2] != first[2] || entry[3] != first[3])
                {
                    uniform_rw = false;
                }
                if uniform_exec && (entry[0] != first[0] || (entry[3] & 0x80) == 0) {
                    uniform_exec = false;
                }
                if !uniform_rw && !uniform_exec {
                    break;
                }
            }
        }
        self.main_ram_fast_rw = uniform_rw;
        self.main_ram_t16 = first[1] & 0x7F;
        self.main_ram_t32 = first[2] & 0x7F;
        self.main_ram_t32s = first[3] & 0x7F;
        self.main_ram_fast_exec = uniform_exec;
        self.main_ram_rcc = first[0];

        let itcm_pages = ((self.itcm_size as usize) >> 12).min(0x02000);
        if itcm_pages > 0 {
            let f0 = self.mem_timings[0];
            let mut rd_ok = (f0[1] & 0x80) != 0;
            let mut ex_ok = (f0[3] & 0x80) != 0;
            if rd_ok || ex_ok {
                for entry in &self.mem_timings[1..itcm_pages] {
                    if rd_ok && (entry[1] & 0x80) == 0 {
                        rd_ok = false;
                    }
                    if ex_ok && (entry[0] != f0[0] || (entry[3] & 0x80) == 0) {
                        ex_ok = false;
                    }
                    if !rd_ok && !ex_ok {
                        break;
                    }
                }
            }
            self.itcm_fast_rd = rd_ok;
            self.itcm_fast_exec = ex_ok;
            self.itcm_rcc = f0[0];
        } else {
            self.itcm_fast_rd = false;
            self.itcm_fast_exec = false;
            self.itcm_rcc = 1;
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
    fn make_timing_row(pu: u8, bt: [u8; 4], shift: u32) -> [u8; 4] {
        let r_bit = if (pu & 0x01) != 0 { 0x80 } else { 0 };
        let w_bit = if (pu & 0x02) != 0 { 0x80 } else { 0 };
        let x_bit = if (pu & 0x04) != 0 { 0x80 } else { 0 };
        let c = if (pu & 0x40) != 0 { 0xFF } else { bt[2].wrapping_shl(shift) };
        if (pu & 0x10) != 0 {
            [c, DATA_CACHE_TIMING | r_bit, DATA_CACHE_TIMING | w_bit, 1 | x_bit]
        } else {
            [
                c,
                (bt[0].wrapping_shl(shift) & 0x7F) | r_bit,
                (bt[2].wrapping_shl(shift) & 0x7F) | w_bit,
                (bt[3].wrapping_shl(shift) & 0x7F) | x_bit,
            ]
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
        self.cp15_epoch = self.cp15_epoch.wrapping_add(1);
    }

    /// Updates ITCM mapped size from `cp15_control` and `itcm_setting`.
    pub fn update_itcm_setting(&mut self) {
        if (self.cp15_control & (1 << 18)) != 0 {
            self.itcm_size = 0x200u32 << ((self.itcm_setting >> 1) & 0x1F);
        } else {
            self.itcm_size = 0;
        }
        self.refresh_main_ram_fast_info();
    }

    fn pu_region_span_and_mask(&self, n: u32) -> Option<(usize, usize, u8)> {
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
        let start = (((rgn >> 12) >> size) << size) as usize;
        let end = (start + (1usize << size)).min(0x10_0000);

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

        let mut mask = if self.pu_use_user { usermask } else { privmask };
        if (datacache & 1) != 0 {
            mask |= 0x10;
            if (datawrite & 1) != 0 {
                mask |= 0x20;
            }
        }
        if (codecache & 1) != 0 {
            mask |= 0x40;
        }
        Some((start, end, mask))
    }

    fn fill_timings_range<B: ArmBus>(&mut self, bus: &B, s: usize, e: usize, pu_mask: u8) {
        const BUS_BOUNDS: [usize; 11] = [
            0x00000, 0x02000, 0x03000, 0x04000, 0x05000, 0x06000, 0x07000, 0x08000, 0x0A000,
            0x0B000, 0x10_0000,
        ];
        if s >= e {
            return;
        }
        let shift = u32::from(bus.arm9_clock_shift());
        for w in BUS_BOUNDS.windows(2) {
            let rs = s.max(w[0]);
            let re = e.min(w[1]);
            if rs < re {
                let bt = bus.arm9_bus_timings(rs >> 2);
                let row = Self::make_timing_row(pu_mask, bt, shift);
                self.mem_timings[rs..re].fill(row);
            }
        }
    }

    fn update_pu_perms_only(&mut self) {
        if (self.cp15_control & 1) == 0 {
            for e in self.mem_timings.iter_mut() {
                e[1] |= 0x80;
                e[2] |= 0x80;
                e[3] |= 0x80;
            }
            self.refresh_main_ram_fast_info();
            return;
        }
        for e in self.mem_timings.iter_mut() {
            e[1] &= 0x7F;
            e[2] &= 0x7F;
            e[3] &= 0x7F;
        }
        for n in 0..8 {
            if let Some((s, e, mask)) = self.pu_region_span_and_mask(n) {
                let r = if (mask & 0x01) != 0 { 0x80 } else { 0 };
                let w = if (mask & 0x02) != 0 { 0x80 } else { 0 };
                let x = if (mask & 0x04) != 0 { 0x80 } else { 0 };
                for entry in &mut self.mem_timings[s..e] {
                    entry[1] = (entry[1] & 0x7F) | r;
                    entry[2] = (entry[2] & 0x7F) | w;
                    entry[3] = (entry[3] & 0x7F) | x;
                }
            }
        }
        self.refresh_main_ram_fast_info();
    }

    /// Updates a single PU region's permission/cache maps and timing entries.
    pub fn update_pu_region<B: ArmBus>(&mut self, bus: &B, n: u32) {
        if let Some((start, end, mask)) = self.pu_region_span_and_mask(n) {
            self.fill_timings_range(bus, start, end, mask);
        }
        self.refresh_main_ram_fast_info();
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
            self.fill_timings_range(bus, 0, 0x10_0000, mask);
            self.refresh_main_ram_fast_info();
            return;
        }

        if update_all {
            self.fill_timings_range(bus, 0, 0x10_0000, 0);
        }
        for n in 0..8 {
            if let Some((start, end, mask)) = self.pu_region_span_and_mask(n) {
                self.fill_timings_range(bus, start, end, mask);
            }
        }
        self.refresh_main_ram_fast_info();
    }

    /// Refreshes per-4 KB page timing entries from the bus timing table.
    pub fn update_region_timings<B: ArmBus>(&mut self, bus: &B, addr_start: u32, addr_end: u32) {
        let s = addr_start as usize;
        let e = (addr_end as usize).min(0x10_0000);
        if s >= e {
            return;
        }
        if (self.cp15_control & 1) == 0 {
            let mut mask = 0x07u8;
            if (self.cp15_control & (1 << 2)) != 0 {
                mask |= 0x30;
            }
            if (self.cp15_control & (1 << 12)) != 0 {
                mask |= 0x40;
            }
            self.fill_timings_range(bus, s, e, mask);
            self.refresh_main_ram_fast_info();
            return;
        }
        self.fill_timings_range(bus, s, e, 0);
        for n in 0..8 {
            if let Some((rs, re, mask)) = self.pu_region_span_and_mask(n) {
                let os = rs.max(s);
                let oe = re.min(e);
                if os < oe {
                    self.fill_timings_range(bus, os, oe, mask);
                }
            }
        }
        self.refresh_main_ram_fast_info();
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

        if (self.mem_timings[(self.state.exception_base >> 12) as usize][3] & 0x80) == 0 {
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

    /// Processes pending ARM9 halt/IRQ/target events (returns `true` if halted for the slice).
    #[cold]
    #[inline(never)]
    pub fn handle_events<B: ArmBus>(
        &mut self,
        bus: &mut B,
        ts: &mut u64,
        target: &mut u64,
    ) -> bool {
        let hreq = bus.take_halt_req(0);
        if (hreq | self.state.halted) != 0 {
            if hreq != 0 {
                self.state.halt(hreq);
            }
            if self.state.halted != 0 {
                *target = bus.cpu_target(0);
                if self.state.halted == 1 && *ts < *target {
                    *ts = *target;
                    bus.set_cpu_timestamp(0, *ts);
                }
                return true;
            }
        }
        if bus.irq_pending(0) {
            self.trigger_irq(bus);
        }
        bus.clear_target_event(0);
        *target = bus.cpu_target(0);
        *ts = ts.wrapping_add(self.state.cycles as i64 as u64);
        bus.set_cpu_timestamp(0, *ts);
        self.state.cycles = 0;
        false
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

        let mut ts = bus.cpu_timestamp(0);
        let mut target = bus.cpu_target(0);

        while ts < target {
            if self.state.thumb {
                // THUMB (lazy pipeline)
                let cur_pc = self.state.r[15].wrapping_sub(2);
                let pf = cur_pc.wrapping_add(4);
                self.state.r[15] = pf;
                let instr = if cur_pc < self.itcm_size {
                    u32::from(read_u16_pow2(&self.itcm, cur_pc))
                } else {
                    u32::from(bus.arm9_read16(cur_pc))
                };
                self.state.cur_instr = instr;
                self.state.code_cycles = if (pf & 0x2) != 0 {
                    0
                } else {
                    arm9_seq_cycles(pf, self.itcm_size, self.region_code_cycles)
                };
                let top5 = instr >> 11;
                if top5 == 28 {
                    let offset = (((instr & 0x7FF) << 21) as i32) >> 20;
                    self.jump_to(bus, pf.wrapping_add(offset as u32).wrapping_add(1), false);
                } else if (top5 & 0x1E) == 26 && ((instr >> 8) & 0xF) < 14 {
                    if self.state.check_condition((instr >> 8) & 0xF) {
                        let offset = ((instr << 24) as i32) >> 23;
                        self.jump_to(bus, pf.wrapping_add(offset as u32).wrapping_add(1), false);
                    } else {
                        self.add_cycles_c(bus);
                    }
                } else {
                    decode::exec_thumb(self, bus, (instr >> 6) & 0x3FF);
                }
            } else {
                // ARM (lazy pipeline)
                let cur_pc = self.state.r[15].wrapping_sub(4);
                let pf = cur_pc.wrapping_add(8);
                self.state.r[15] = pf;
                let instr = if cur_pc < self.itcm_size {
                    read_u32_pow2(&self.itcm, cur_pc)
                } else {
                    bus.arm9_read32(cur_pc)
                };
                self.state.cur_instr = instr;
                let seq_c = arm9_seq_cycles(pf, self.itcm_size, self.region_code_cycles);
                self.state.code_cycles = seq_c;

                if (instr & 0xF000_0000) == 0xE000_0000 || self.state.check_condition(instr >> 28) {
                    match (instr >> 25) & 7 {
                        5 => {
                            if (instr & 0x0100_0000) != 0 {
                                self.state.r[14] = pf.wrapping_sub(4);
                            }
                            let offset = ((instr << 8) as i32) >> 6;
                            self.jump_to(bus, pf.wrapping_add(offset as u32), false);
                        }
                        2 if (instr & 0x01E0_0000) == 0x0180_0000
                            && ((instr >> 12) & 0xF) != 15 =>
                        {
                            let rd = ((instr >> 12) & 0xF) as usize;
                            let rn = ((instr >> 16) & 0xF) as usize;
                            let addr = self.state.r[rn].wrapping_add(instr & 0xFFF);
                            if (instr & (1 << 20)) != 0 {
                                let raw = self.data_read32(bus, addr);
                                self.add_cycles_cdi(bus);
                                self.state.r[rd] = raw.rotate_right((addr & 3) << 3);
                            } else {
                                let val = self.state.r[rd];
                                self.data_write32(bus, addr, val);
                                self.add_cycles_cd(bus);
                            }
                        }
                        1 => {
                            let op5 = (instr >> 20) & 0x1F;
                            let rd = ((instr >> 12) & 0xF) as usize;
                            let rot = (instr >> 7) & 0x1E;
                            let imm = (instr & 0xFF).rotate_right(rot);
                            match op5 {
                                0x1A if rd != 15 => {
                                    // MOV Rd, #imm
                                    self.state.r[rd] = imm;
                                    self.state.cycles += seq_c;
                                }
                                0x08 if rd != 15 => {
                                    // ADD Rd, Rn, #imm
                                    let rn = ((instr >> 16) & 0xF) as usize;
                                    self.state.r[rd] = self.state.r[rn].wrapping_add(imm);
                                    self.state.cycles += seq_c;
                                }
                                0x04 if rd != 15 => {
                                    // SUB Rd, Rn, #imm
                                    let rn = ((instr >> 16) & 0xF) as usize;
                                    self.state.r[rd] = self.state.r[rn].wrapping_sub(imm);
                                    self.state.cycles += seq_c;
                                }
                                0x05 if rd != 15 => {
                                    // SUBS Rd, Rn, #imm
                                    let rn = ((instr >> 16) & 0xF) as usize;
                                    let a = self.state.r[rn];
                                    let r = a.wrapping_sub(imm);
                                    let ov = ((a ^ imm) & (a ^ r) & 0x8000_0000) != 0;
                                    self.state.set_nzcv(
                                        (r & 0x8000_0000) != 0,
                                        r == 0,
                                        a >= imm,
                                        ov,
                                    );
                                    self.state.r[rd] = r;
                                    self.state.cycles += seq_c;
                                }
                                0x15 => {
                                    // CMP Rn, #imm
                                    let rn = ((instr >> 16) & 0xF) as usize;
                                    let a = self.state.r[rn];
                                    let r = a.wrapping_sub(imm);
                                    let ov = ((a ^ imm) & (a ^ r) & 0x8000_0000) != 0;
                                    self.state.set_nzcv(
                                        (r & 0x8000_0000) != 0,
                                        r == 0,
                                        a >= imm,
                                        ov,
                                    );
                                    self.state.cycles += seq_c;
                                }
                                0x01 if rd != 15 => {
                                    // ANDS Rd, Rn, #imm
                                    let rn = ((instr >> 16) & 0xF) as usize;
                                    let r = self.state.r[rn] & imm;
                                    if rot != 0 {
                                        self.state.set_c((imm & 0x8000_0000) != 0);
                                    }
                                    self.state.set_nz((r & 0x8000_0000) != 0, r == 0);
                                    self.state.r[rd] = r;
                                    self.state.cycles += seq_c;
                                }
                                0x11 => {
                                    // TST Rn, #imm
                                    let rn = ((instr >> 16) & 0xF) as usize;
                                    let r = self.state.r[rn] & imm;
                                    if rot != 0 {
                                        self.state.set_c((imm & 0x8000_0000) != 0);
                                    }
                                    self.state.set_nz((r & 0x8000_0000) != 0, r == 0);
                                    self.state.cycles += seq_c;
                                }
                                _ => {
                                    let icode = ((instr >> 4) & 0xF) | ((instr >> 16) & 0xFF0);
                                    decode::exec_arm(self, bus, icode);
                                }
                            }
                        }
                        _ => {
                            let icode = ((instr >> 4) & 0xF) | ((instr >> 16) & 0xFF0);
                            decode::exec_arm(self, bus, icode);
                        }
                    }
                } else if (instr & 0xFE00_0000) == 0xFA00_0000 {
                    branch::a_blx_imm(self, bus);
                } else {
                    self.state.cycles += seq_c;
                }
            }

            if (bus.cpu_event_mask(0) | self.state.halted) != 0 {
                if self.handle_events(bus, &mut ts, &mut target) {
                    break;
                }
                continue;
            }

            ts = ts.wrapping_add(self.state.cycles as i64 as u64);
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
            let new_user = (new_mode & 0x1F) == 0x10;
            if new_user != self.pu_use_user {
                self.pu_use_user = new_user;
                self.update_pu_perms_only();
            }
        }
    }

    #[inline(always)]
    fn jump_to<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, restore_cpsr: bool) {
        if restore_cpsr {
            self.restore_cpsr();
            if (self.state.cpsr & 0x20) != 0 {
                addr |= 1;
            } else {
                addr &= !1;
            }
        }

        let timing_entry = self.mem_timings[(addr >> 12) as usize];
        let rcc = i32::from(timing_entry[0]);
        self.region_code_cycles = rcc;
        let itcm_size = self.itcm_size;

        if (addr & 1) != 0 {
            addr &= !1;
            self.state.r[15] = addr.wrapping_add(2);
            if (addr & 2) != 0 {
                let c0 = arm9_branch_cycles(addr.wrapping_sub(2), itcm_size, rcc);
                let c1 = arm9_seq_cycles(addr.wrapping_add(2), itcm_size, rcc);
                self.state.code_cycles = c1;
                self.state.cycles += c0 + c1;
            } else {
                let c0 = arm9_branch_cycles(addr, itcm_size, rcc);
                self.state.code_cycles = c0;
                self.state.cycles += c0;
            }
            self.state.cpsr |= 0x20;
            self.state.thumb = true;
        } else {
            addr &= !3;
            self.state.r[15] = addr.wrapping_add(4);
            let c0 = arm9_branch_cycles(addr, itcm_size, rcc);
            let c1 = arm9_seq_cycles(addr.wrapping_add(4), itcm_size, rcc);
            self.state.code_cycles = c1;
            self.state.cycles += c0 + c1;
            self.state.cpsr &= !0x20;
            self.state.thumb = false;
        }

        if (timing_entry[3] & 0x80) == 0 {
            self.prefetch_abort(bus);
        }
    }

    #[inline(always)]
    fn data_read8<B: ArmBus>(&mut self, bus: &mut B, addr: u32) -> u32 {
        let t = self.mem_timings[(addr >> 12) as usize];
        if (t[1] & 0x80) == 0 {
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
        self.state.data_cycles = i32::from(t[1] & 0x7F);
        val
    }

    #[inline(always)]
    fn data_read16<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32) -> u32 {
        let t = self.mem_timings[(addr >> 12) as usize];
        if (t[1] & 0x80) == 0 {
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
        self.state.data_cycles = i32::from(t[1] & 0x7F);
        val
    }

    #[inline(always)]
    fn data_read32<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32) -> u32 {
        let t = self.mem_timings[(addr >> 12) as usize];
        if (t[1] & 0x80) == 0 {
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
        self.state.data_cycles = i32::from(t[2] & 0x7F);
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
        self.state.data_cycles += i32::from(self.mem_timings[(addr >> 12) as usize][3] & 0x7F);
        val
    }

    #[inline(always)]
    fn data_write8<B: ArmBus>(&mut self, bus: &mut B, addr: u32, val: u8) {
        let t = self.mem_timings[(addr >> 12) as usize];
        if (t[2] & 0x80) == 0 {
            self.data_abort(bus);
            return;
        }
        self.state.data_region = addr;
        if addr < self.itcm_size {
            self.state.data_cycles = 1;
            self.itcm[(addr as usize) & (ITCM_PHYSICAL_SIZE - 1)] = val;
            if self.jit_active {
                self.itcm_dirty |= 1u32 << (((addr as usize) & (ITCM_PHYSICAL_SIZE - 1)) >> 10);
            }
            return;
        }
        if (addr & self.dtcm_mask) == self.dtcm_base {
            self.state.data_cycles = 1;
            self.dtcm[(addr as usize) & (DTCM_PHYSICAL_SIZE - 1)] = val;
            return;
        }
        bus.arm9_write8(addr, val);
        self.state.data_cycles = i32::from(t[1] & 0x7F);
    }

    #[inline(always)]
    fn data_write16<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, val: u16) {
        let t = self.mem_timings[(addr >> 12) as usize];
        if (t[2] & 0x80) == 0 {
            self.data_abort(bus);
            return;
        }
        self.state.data_region = addr;
        addr &= !1;
        if addr < self.itcm_size {
            self.state.data_cycles = 1;
            write_u16_pow2(&mut self.itcm, addr, val);
            if self.jit_active {
                self.itcm_dirty |= 1u32 << (((addr as usize) & (ITCM_PHYSICAL_SIZE - 1)) >> 10);
            }
            return;
        }
        if (addr & self.dtcm_mask) == self.dtcm_base {
            self.state.data_cycles = 1;
            write_u16_pow2(&mut self.dtcm, addr, val);
            return;
        }
        bus.arm9_write16(addr, val);
        self.state.data_cycles = i32::from(t[1] & 0x7F);
    }

    #[inline(always)]
    fn data_write32<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, val: u32) {
        let t = self.mem_timings[(addr >> 12) as usize];
        if (t[2] & 0x80) == 0 {
            self.data_abort(bus);
            return;
        }
        self.state.data_region = addr;
        addr &= !3;
        if addr < self.itcm_size {
            self.state.data_cycles = 1;
            write_u32_pow2(&mut self.itcm, addr, val);
            if self.jit_active {
                self.itcm_dirty |= 1u32 << (((addr as usize) & (ITCM_PHYSICAL_SIZE - 1)) >> 10);
            }
            return;
        }
        if (addr & self.dtcm_mask) == self.dtcm_base {
            self.state.data_cycles = 1;
            write_u32_pow2(&mut self.dtcm, addr, val);
            return;
        }
        bus.arm9_write32(addr, val);
        self.state.data_cycles = i32::from(t[2] & 0x7F);
    }

    #[inline(always)]
    fn data_write32_s<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, val: u32) {
        addr &= !3;
        if addr < self.itcm_size {
            self.state.data_cycles += 1;
            write_u32_pow2(&mut self.itcm, addr, val);
            if self.jit_active {
                self.itcm_dirty |= 1u32 << (((addr as usize) & (ITCM_PHYSICAL_SIZE - 1)) >> 10);
            }
            return;
        }
        if (addr & self.dtcm_mask) == self.dtcm_base {
            self.state.data_cycles += 1;
            write_u32_pow2(&mut self.dtcm, addr, val);
            return;
        }
        bus.arm9_write32(addr, val);
        self.state.data_cycles += i32::from(self.mem_timings[(addr >> 12) as usize][3] & 0x7F);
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

    #[inline(always)]
    fn try_burst_read32<B: ArmBus>(&mut self, bus: &mut B, addr: u32, mut mask: u32) -> bool {
        let count = mask.count_ones();
        let start = addr & !3;
        let end = start.wrapping_add((count - 1) << 2);
        if (start ^ end) >= 0x1000 || start < self.itcm_size {
            return false;
        }
        let t = self.mem_timings[(start >> 12) as usize];
        if (t[1] & 0x80) == 0 {
            return false;
        }
        if (start & self.dtcm_mask) == self.dtcm_base {
            self.state.data_region = addr;
            self.state.data_cycles = count as i32;
            let mut cur = start;
            while mask != 0 {
                let reg = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                self.state.r[reg] = read_u32_pow2(&self.dtcm, cur);
                cur = cur.wrapping_add(4);
            }
            return true;
        }
        if (start & 0xFF00_0000) == 0x0200_0000 {
            let Some(mram) = bus.main_ram() else {
                return false;
            };
            self.state.data_region = addr;
            self.state.data_cycles =
                i32::from(t[2] & 0x7F) + (count as i32 - 1) * i32::from(t[3] & 0x7F);
            let mut cur = start;
            while mask != 0 {
                let reg = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let off = (cur as usize) & 0x003F_FFFC;
                self.state.r[reg] =
                    u32::from_le_bytes([mram[off], mram[off + 1], mram[off + 2], mram[off + 3]]);
                cur = cur.wrapping_add(4);
            }
            return true;
        }
        false
    }

    #[inline(always)]
    fn try_burst_write32<B: ArmBus>(&mut self, bus: &mut B, addr: u32, mut mask: u32) -> bool {
        let count = mask.count_ones();
        let start = addr & !3;
        let end = start.wrapping_add((count - 1) << 2);
        if (start ^ end) >= 0x1000 || start < self.itcm_size {
            return false;
        }
        let t = self.mem_timings[(start >> 12) as usize];
        if (t[2] & 0x80) == 0 {
            return false;
        }
        if (start & self.dtcm_mask) == self.dtcm_base {
            self.state.data_region = addr;
            self.state.data_cycles = count as i32;
            let mut cur = start;
            while mask != 0 {
                let reg = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                write_u32_pow2(&mut self.dtcm, cur, self.state.r[reg]);
                cur = cur.wrapping_add(4);
            }
            return true;
        }
        if (start & 0xFF00_0000) == 0x0200_0000 {
            let Some(mram) = bus.main_ram_mut() else {
                return false;
            };
            self.state.data_region = addr;
            self.state.data_cycles =
                i32::from(t[2] & 0x7F) + (count as i32 - 1) * i32::from(t[3] & 0x7F);
            let mut cur = start;
            while mask != 0 {
                let reg = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let off = (cur as usize) & 0x003F_FFFC;
                mram[off..off + 4].copy_from_slice(&self.state.r[reg].to_le_bytes());
                cur = cur.wrapping_add(4);
            }
            if self.jit_active {
                bus.mark_main_ram_dirty(start);
                bus.mark_main_ram_dirty(end);
            }
            return true;
        }
        false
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
