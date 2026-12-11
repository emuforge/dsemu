//! Direct-mapped L1 + HashMap L2 block cache with 1 KB page-granularity invalidation.

use std::collections::HashMap;

use dsemu_core::arm::Arm9;
use dsemu_core::bus::Bus;

use crate::runtime::BlockPtr;

/// Size of the ARM9 direct-mapped L1 block cache (65,536 entries).
pub(crate) const ARM9_L1_BITS: usize = 16;
pub(crate) const ARM9_L1_SIZE: usize = 1 << ARM9_L1_BITS;
pub(crate) const ARM9_L1_MASK: usize = ARM9_L1_SIZE - 1;

/// Size of the ARM7 direct-mapped L1 block cache (32,768 entries).
pub(crate) const ARM7_L1_BITS: usize = 15;
pub(crate) const ARM7_L1_SIZE: usize = 1 << ARM7_L1_BITS;
pub(crate) const ARM7_L1_MASK: usize = ARM7_L1_SIZE - 1;

/// Number of 16 KB FastMem LUT pages covering `0x0000_0000..0x0FFF_FFFF` (256 MiB).
pub(crate) const FASTMEM_PAGES: usize = 16_384;

/// One 16 KB FastMem lookup entry (`#[repr(C)]`, 16 bytes for single-shift indexing from JIT code).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct FastMemPage {
    /// Base host pointer to this 16 KB page, or null to fall back to the slow Rust helper.
    pub ptr: *mut u8,
    /// Data access cycle cost (`d`) for 8-bit and 16-bit accesses on this page.
    pub cyc16: u16,
    /// Data access cycle cost (`d`) for 32-bit accesses on this page.
    pub cyc32: u16,
    /// Padding to 16-byte power-of-2 stride.
    pub _pad: u32,
}

impl Default for FastMemPage {
    #[inline]
    fn default() -> Self {
        Self { ptr: std::ptr::null_mut(), cyc16: 0, cyc32: 0, _pad: 0 }
    }
}

/// Which physical memory region a compiled block resides in (for 1 KB page invalidation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CodeRegion {
    /// 4 MB Main RAM (`0..4096` 1 KB pages).
    MainRam(usize),
    /// 32 KB ARM9 ITCM (`0..32` 1 KB pages).
    Itcm(usize),
    /// 32 KB Shared WRAM (`0..32` 1 KB pages).
    SharedWram(usize),
    /// 64 KB ARM7 private WRAM (`0..64` 1 KB pages).
    Arm7Wram(usize),
    /// Immutable BIOS (ARM9 4 KB / ARM7 16 KB).
    Bios,
}

/// One direct-mapped L1 lookup slot (`#[repr(C)]` for direct inline JIT tail-call chaining).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct L1Entry {
    /// Full block key (`0` = empty).
    pub tag: u64,
    /// Compiled `CallConv::Tail` block entry pointer (`null` = empty).
    pub func: BlockPtr,
}

impl Default for L1Entry {
    #[inline]
    fn default() -> Self {
        Self { tag: 0, func: std::ptr::null() }
    }
}

/// Encodes an ARM9 block lookup tag (`!= 0`).
///
/// Layout:
/// - bits 0..32: aligned virtual PC (`pc & !1`)
/// - bit 32: `thumb`
/// - bit 33: `is_itcm`
/// - bits 34..42: `region_code_cycles` (`0..=255`)
/// - bit 42: `main_ram_fast_rw`
/// - bits 43..47: `main_ram_t16` (4 bits)
/// - bits 47..51: `main_ram_t32` (4 bits)
/// - bit 63: always `1` (guarantees non-zero tag)
#[inline(always)]
pub(crate) fn arm9_tag(
    pc: u32,
    thumb: bool,
    is_itcm: bool,
    rcc: i32,
    fast_rw: bool,
    t16: u8,
    t32: u8,
) -> u64 {
    u64::from(pc & !1)
        | (u64::from(thumb) << 32)
        | (u64::from(is_itcm) << 33)
        | (u64::from((rcc & 0xFF) as u32) << 34)
        | (u64::from(fast_rw) << 42)
        | (u64::from(t16 & 0xF) << 43)
        | (u64::from(t32 & 0xF) << 47)
        | (1u64 << 63)
}

/// Encodes an ARM7 block lookup tag (`!= 0`).
///
/// Layout:
/// - bits 0..32: aligned virtual PC (`pc & !1`)
/// - bit 32: `thumb`
/// - bits 33..41: `code_timings[0]` (N16)
/// - bits 41..49: `code_timings[1]` (S16)
/// - bits 49..57: `code_timings[2]` (N32)
/// - bits 57..63: `code_timings[3] & 0x3F` (S32)
/// - bit 63: always `1` (guarantees non-zero tag)
#[inline(always)]
pub(crate) fn arm7_tag(pc: u32, thumb: bool, timings: [u8; 4]) -> u64 {
    u64::from(pc & !1)
        | (u64::from(thumb) << 32)
        | (u64::from(timings[0]) << 33)
        | (u64::from(timings[1]) << 41)
        | (u64::from(timings[2]) << 49)
        | (u64::from(timings[3] & 0x3F) << 57)
        | (1u64 << 63)
}

/// Computes the ARM9 L1 slot index for `pc` (XOR-folded so ARM code uses all 65,536 slots).
#[inline(always)]
pub(crate) fn arm9_l1_index(pc: u32) -> usize {
    (((pc >> 1) ^ (pc >> 17)) as usize) & ARM9_L1_MASK
}

/// Computes the ARM7 L1 slot index for `pc` (XOR-folded so ARM code uses all 32,768 slots).
#[inline(always)]
pub(crate) fn arm7_l1_index(pc: u32) -> usize {
    (((pc >> 1) ^ (pc >> 16)) as usize) & ARM7_L1_MASK
}

/// Block caches and 1 KB page invalidation tables for both ARM9 and ARM7.
pub(crate) struct BlockCache {
    pub arm9_l1: Box<[L1Entry; ARM9_L1_SIZE]>,
    pub arm7_l1: Box<[L1Entry; ARM7_L1_SIZE]>,
    pub arm9_hot: Box<[u8; ARM9_L1_SIZE]>,
    pub arm7_hot: Box<[u8; ARM7_L1_SIZE]>,
    pub arm9_l2: HashMap<u64, BlockPtr>,
    pub arm7_l2: HashMap<u64, BlockPtr>,

    /// Bitmask of 1 KB Main RAM pages containing at least one compiled block (`4096` bits).
    pub has_code_main: Box<[u64; 64]>,
    /// Bitmask of 1 KB Shared WRAM pages containing at least one compiled block (`32` bits).
    pub has_code_swram: u32,
    /// Bitmask of 1 KB ARM7 WRAM pages containing at least one compiled block (`64` bits).
    pub has_code_wram7: u64,

    /// Per-page lists of `(cpu: 0=ARM9|1=ARM7, tag)` for fast O(page_blocks) invalidation.
    page_main: Vec<Vec<(u8, u64)>>,
    page_itcm: Vec<Vec<u64>>,
    page_swram: Vec<Vec<(u8, u64)>>,
    page_wram7: Vec<Vec<u64>>,

    /// Last observed `bus.code_epoch` and `arm9.cp15_epoch`.
    pub last_bus_epoch: u64,
    pub last_cp15_epoch: u64,

    /// ARM9 16 KB FastMem read/write lookup tables (`FASTMEM_PAGES` entries + 1 null sentinel).
    pub arm9_rd_lut: Box<[FastMemPage; FASTMEM_PAGES + 1]>,
    pub arm9_wr_lut: Box<[FastMemPage; FASTMEM_PAGES + 1]>,
    lut_valid: bool,
    lut_main_ptr: *const u8,
    lut_swram_ptr: *const u8,
    lut_dtcm_ptr: *const u8,
    lut_itcm_ptr: *const u8,
    lut_wram_cnt: u8,
    lut_cp15_epoch: u64,
}

impl BlockCache {
    pub(crate) fn new() -> Self {
        Self {
            arm9_l1: vec![L1Entry::default(); ARM9_L1_SIZE].into_boxed_slice().try_into().unwrap(),
            arm7_l1: vec![L1Entry::default(); ARM7_L1_SIZE].into_boxed_slice().try_into().unwrap(),
            arm9_hot: vec![0u8; ARM9_L1_SIZE].into_boxed_slice().try_into().unwrap(),
            arm7_hot: vec![0u8; ARM7_L1_SIZE].into_boxed_slice().try_into().unwrap(),
            arm9_l2: HashMap::with_capacity(4096),
            arm7_l2: HashMap::with_capacity(2048),
            has_code_main: Box::new([0u64; 64]),
            has_code_swram: 0,
            has_code_wram7: 0,
            page_main: vec![Vec::new(); 4096],
            page_itcm: vec![Vec::new(); 32],
            page_swram: vec![Vec::new(); 32],
            page_wram7: vec![Vec::new(); 64],
            last_bus_epoch: 0,
            last_cp15_epoch: 0,
            arm9_rd_lut: vec![FastMemPage::default(); FASTMEM_PAGES + 1]
                .into_boxed_slice()
                .try_into()
                .unwrap(),
            arm9_wr_lut: vec![FastMemPage::default(); FASTMEM_PAGES + 1]
                .into_boxed_slice()
                .try_into()
                .unwrap(),
            lut_valid: false,
            lut_main_ptr: std::ptr::null(),
            lut_swram_ptr: std::ptr::null(),
            lut_dtcm_ptr: std::ptr::null(),
            lut_itcm_ptr: std::ptr::null(),
            lut_wram_cnt: 0xFF,
            lut_cp15_epoch: 0,
        }
    }

    /// Ensures the ARM9 16 KB FastMem read/write LUTs match current pointers, CP15, and `WRAMCNT`.
    #[inline]
    pub(crate) fn ensure_arm9_luts(&mut self, arm9: &mut Arm9, bus: &mut Bus) {
        let main_ptr = bus.main_ram.as_ptr();
        let swram_ptr = bus.shared_wram.as_ptr();
        let dtcm_ptr = arm9.dtcm.as_ptr();
        let itcm_ptr = arm9.itcm.as_ptr();
        if self.lut_valid
            && self.lut_cp15_epoch == arm9.cp15_epoch
            && self.lut_wram_cnt == bus.wram_cnt
            && self.lut_main_ptr == main_ptr
            && self.lut_swram_ptr == swram_ptr
            && self.lut_dtcm_ptr == dtcm_ptr
            && self.lut_itcm_ptr == itcm_ptr
        {
            return;
        }
        self.rebuild_arm9_luts(arm9, bus);
    }

    /// Rebuilds the ARM9 16 KB FastMem read/write LUTs from `arm9.mem_timings`, TCMs, and `WRAMCNT`.
    #[cold]
    fn rebuild_arm9_luts(&mut self, arm9: &mut Arm9, bus: &mut Bus) {
        self.arm9_rd_lut.fill(FastMemPage::default());
        self.arm9_wr_lut.fill(FastMemPage::default());

        let main_base = bus.main_ram.as_mut_ptr();
        let swram_base = bus.shared_wram.as_mut_ptr();
        let dtcm_base_ptr = arm9.dtcm.as_mut_ptr();
        let itcm_base_ptr = arm9.itcm.as_mut_ptr();
        let timings = &arm9.mem_timings;

        let uniform_rw = |p16: usize| -> Option<(u8, u8)> {
            let p4 = p16 << 2;
            let f = timings[p4];
            if timings[p4 + 1][1] == f[1]
                && timings[p4 + 1][2] == f[2]
                && timings[p4 + 2][1] == f[1]
                && timings[p4 + 2][2] == f[2]
                && timings[p4 + 3][1] == f[1]
                && timings[p4 + 3][2] == f[2]
            {
                Some((f[1], f[2]))
            } else {
                None
            }
        };

        // 1. Main RAM: 0x0200_0000..0x0300_0000 (4 MB mirrored 4x = 1024 pages of 16 KB).
        for p16 in 2048..3072usize {
            if let Some((t1, t2)) = uniform_rw(p16) {
                let ram_p16 = p16 & 0xFF;
                let ptr = main_base.wrapping_add(ram_p16 << 14);
                let cyc16 = u16::from(t1 & 0x7F);
                let cyc32 = u16::from(t2 & 0x7F);
                if (t1 & 0x80) != 0 {
                    self.arm9_rd_lut[p16] = FastMemPage { ptr, cyc16, cyc32, _pad: 0 };
                }
                if (t2 & 0x80) != 0 {
                    let p1k = ram_p16 << 4;
                    let code_bits = (self.has_code_main[p1k >> 6] >> (p1k & 63)) & 0xFFFF;
                    if code_bits == 0 {
                        self.arm9_wr_lut[p16] = FastMemPage { ptr, cyc16, cyc32, _pad: 0 };
                    }
                }
            }
        }

        // 2. Shared WRAM: 0x0300_0000..0x0400_0000 (1024 pages of 16 KB, mapped by WRAMCNT[1:0]).
        let wram_mode = bus.wram_cnt & 3;
        if wram_mode != 3 {
            for p16 in 3072..4096usize {
                if let Some((t1, t2)) = uniform_rw(p16) {
                    let half = match wram_mode {
                        0 => p16 & 1,
                        1 => 1,
                        _ => 0,
                    };
                    let ptr = swram_base.wrapping_add(half << 14);
                    let cyc16 = u16::from(t1 & 0x7F);
                    let cyc32 = u16::from(t2 & 0x7F);
                    if (t1 & 0x80) != 0 {
                        self.arm9_rd_lut[p16] = FastMemPage { ptr, cyc16, cyc32, _pad: 0 };
                    }
                    if (t2 & 0x80) != 0 && ((self.has_code_swram >> (half * 16)) & 0xFFFF) == 0 {
                        self.arm9_wr_lut[p16] = FastMemPage { ptr, cyc16, cyc32, _pad: 0 };
                    }
                }
            }
        }

        // 3. DTCM (overrides Main RAM and Shared WRAM when enabled).
        if arm9.dtcm_mask != 0 && arm9.dtcm_base < (FASTMEM_PAGES as u32) << 14 {
            let dtcm_size = (!arm9.dtcm_mask).wrapping_add(1);
            let start_p = (arm9.dtcm_base >> 14) as usize;
            if dtcm_size >= 0x4000 {
                let end_p = ((arm9.dtcm_base.saturating_add(dtcm_size - 1)) >> 14)
                    .min((FASTMEM_PAGES - 1) as u32) as usize;
                for p16 in start_p..=end_p {
                    let p4 = p16 << 2;
                    let rd_ok = (timings[p4][1]
                        & timings[p4 + 1][1]
                        & timings[p4 + 2][1]
                        & timings[p4 + 3][1]
                        & 0x80)
                        != 0;
                    let wr_ok = (timings[p4][2]
                        & timings[p4 + 1][2]
                        & timings[p4 + 2][2]
                        & timings[p4 + 3][2]
                        & 0x80)
                        != 0;
                    self.arm9_rd_lut[p16] = if rd_ok {
                        FastMemPage { ptr: dtcm_base_ptr, cyc16: 1, cyc32: 1, _pad: 0 }
                    } else {
                        FastMemPage::default()
                    };
                    self.arm9_wr_lut[p16] = if wr_ok {
                        FastMemPage { ptr: dtcm_base_ptr, cyc16: 1, cyc32: 1, _pad: 0 }
                    } else {
                        FastMemPage::default()
                    };
                }
            } else {
                // Sub-16 KB DTCM: fall back to slow helper for this 16 KB slot.
                self.arm9_rd_lut[start_p] = FastMemPage::default();
                self.arm9_wr_lut[start_p] = FastMemPage::default();
            }
        }

        // 4. ITCM (highest priority, reads only; writes go to slow helper to mark `itcm_dirty`).
        if arm9.itcm_size > 0 {
            let full_pages = ((arm9.itcm_size as usize) >> 14).min(FASTMEM_PAGES);
            for p16 in 0..full_pages {
                let p4 = p16 << 2;
                let rd_ok = (timings[p4][1]
                    & timings[p4 + 1][1]
                    & timings[p4 + 2][1]
                    & timings[p4 + 3][1]
                    & 0x80)
                    != 0;
                self.arm9_rd_lut[p16] = if rd_ok {
                    FastMemPage {
                        ptr: itcm_base_ptr.wrapping_add((p16 & 1) << 14),
                        cyc16: 1,
                        cyc32: 1,
                        _pad: 0,
                    }
                } else {
                    FastMemPage::default()
                };
                self.arm9_wr_lut[p16] = FastMemPage::default();
            }
            if (arm9.itcm_size & 0x3FFF) != 0 && full_pages < FASTMEM_PAGES {
                self.arm9_rd_lut[full_pages] = FastMemPage::default();
                self.arm9_wr_lut[full_pages] = FastMemPage::default();
            }
        }

        self.lut_main_ptr = main_base;
        self.lut_swram_ptr = swram_base;
        self.lut_dtcm_ptr = dtcm_base_ptr;
        self.lut_itcm_ptr = itcm_base_ptr;
        self.lut_wram_cnt = bus.wram_cnt;
        self.lut_cp15_epoch = arm9.cp15_epoch;
        self.lut_valid = true;
    }

    #[inline]
    fn write_protect_main_1k(&mut self, page_1k: usize) {
        if !self.lut_valid {
            return;
        }
        let ram_p16 = page_1k >> 4;
        for mirror in 0..4usize {
            let p16 = 2048 + (mirror << 8) + ram_p16;
            if self.arm9_wr_lut[p16].ptr.cast_const() != self.lut_dtcm_ptr {
                self.arm9_wr_lut[p16] = FastMemPage::default();
            }
        }
    }

    #[inline]
    fn write_protect_swram_1k(&mut self, page_1k: usize) {
        if !self.lut_valid {
            return;
        }
        let half = page_1k >> 4;
        let target_ptr = self.lut_swram_ptr.wrapping_add(half << 14);
        for p16 in 3072..4096usize {
            if std::ptr::eq(self.arm9_wr_lut[p16].ptr, target_ptr) {
                self.arm9_wr_lut[p16] = FastMemPage::default();
            }
        }
    }

    /// Clears all L1/L2 entries and page tracking tables.
    pub(crate) fn clear(&mut self) {
        self.lut_valid = false;
        self.arm9_l1.fill(L1Entry::default());
        self.arm7_l1.fill(L1Entry::default());
        self.arm9_hot.fill(0);
        self.arm7_hot.fill(0);
        self.arm9_l2.clear();
        self.arm7_l2.clear();
        self.has_code_main.fill(0);
        self.has_code_swram = 0;
        self.has_code_wram7 = 0;
        for v in &mut self.page_main {
            v.clear();
        }
        for v in &mut self.page_itcm {
            v.clear();
        }
        for v in &mut self.page_swram {
            v.clear();
        }
        for v in &mut self.page_wram7 {
            v.clear();
        }
    }

    /// Inserts a newly compiled ARM9 block into L1, L2, and its 1 KB page list.
    pub(crate) fn insert_arm9(&mut self, pc: u32, tag: u64, region: CodeRegion, func: BlockPtr) {
        self.arm9_l2.insert(tag, func);
        self.arm9_l1[arm9_l1_index(pc)] = L1Entry { tag, func };
        match region {
            CodeRegion::MainRam(page) => {
                self.page_main[page].push((0, tag));
                self.has_code_main[page >> 6] |= 1u64 << (page & 63);
                self.write_protect_main_1k(page);
            }
            CodeRegion::Itcm(page) => {
                self.page_itcm[page].push(tag);
            }
            CodeRegion::SharedWram(page) => {
                self.page_swram[page].push((0, tag));
                self.has_code_swram |= 1u32 << page;
                self.write_protect_swram_1k(page);
            }
            CodeRegion::Arm7Wram(_) | CodeRegion::Bios => {}
        }
    }

    /// Inserts a newly compiled ARM7 block into L1, L2, and its 1 KB page list.
    pub(crate) fn insert_arm7(&mut self, pc: u32, tag: u64, region: CodeRegion, func: BlockPtr) {
        self.arm7_l2.insert(tag, func);
        self.arm7_l1[arm7_l1_index(pc)] = L1Entry { tag, func };
        match region {
            CodeRegion::MainRam(page) => {
                self.page_main[page].push((1, tag));
                self.has_code_main[page >> 6] |= 1u64 << (page & 63);
                self.write_protect_main_1k(page);
            }
            CodeRegion::SharedWram(page) => {
                self.page_swram[page].push((1, tag));
                self.has_code_swram |= 1u32 << page;
                self.write_protect_swram_1k(page);
            }
            CodeRegion::Arm7Wram(page) => {
                self.page_wram7[page].push(tag);
                self.has_code_wram7 |= 1u64 << page;
            }
            CodeRegion::Itcm(_) | CodeRegion::Bios => {}
        }
    }

    #[inline]
    fn remove_entry(&mut self, cpu: u8, tag: u64) {
        let pc = tag as u32;
        if cpu == 0 {
            self.arm9_l2.remove(&tag);
            let idx = arm9_l1_index(pc);
            if self.arm9_l1[idx].tag == tag {
                self.arm9_l1[idx] = L1Entry::default();
            }
        } else {
            self.arm7_l2.remove(&tag);
            let idx = arm7_l1_index(pc);
            if self.arm7_l1[idx].tag == tag {
                self.arm7_l1[idx] = L1Entry::default();
            }
        }
    }

    /// Checks `bus.code_epoch` and dirty 1 KB page bitmasks, invalidating any modified code pages.
    pub(crate) fn sync_dirty(&mut self, bus: &mut Bus, arm9: Option<&mut Arm9>) -> u64 {
        let mut inval = 0u64;
        if bus.code_epoch != self.last_bus_epoch {
            inval += (self.arm9_l2.len() + self.arm7_l2.len()) as u64;
            self.clear();
            self.last_bus_epoch = bus.code_epoch;
            if let Some(a9) = arm9 {
                self.last_cp15_epoch = a9.cp15_epoch;
                a9.itcm_dirty = 0;
            }
            bus.code_dirty_regions = 0;
            bus.code_dirty_main_summary = 0;
            bus.code_dirty_main.fill(0);
            bus.code_dirty_swram = 0;
            bus.code_dirty_wram7 = 0;
            return inval;
        }

        if let Some(a9) = arm9 {
            if a9.cp15_epoch != self.last_cp15_epoch {
                // ITCM size or PU mapping changed: flush caches cleanly so ITCM/Main RAM shadows
                // and `has_code_main` stay consistent.
                inval += (self.arm9_l2.len() + self.arm7_l2.len()) as u64;
                self.clear();
                self.last_cp15_epoch = a9.cp15_epoch;
                a9.itcm_dirty = 0;
            } else if a9.itcm_dirty != 0 {
                let mut mask = a9.itcm_dirty;
                a9.itcm_dirty = 0;
                while mask != 0 {
                    let page = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    let mut list = std::mem::take(&mut self.page_itcm[page]);
                    for tag in list.drain(..) {
                        self.remove_entry(0, tag);
                        inval += 1;
                    }
                    self.page_itcm[page] = list;
                }
            }
        }

        let regions = bus.code_dirty_regions;
        if regions == 0 {
            return inval;
        }
        bus.code_dirty_regions = 0;

        if (regions & 1) != 0 {
            let mut summary = bus.code_dirty_main_summary;
            bus.code_dirty_main_summary = 0;
            while summary != 0 {
                let wi = summary.trailing_zeros() as usize;
                summary &= summary - 1;
                let dirty = bus.code_dirty_main[wi];
                bus.code_dirty_main[wi] = 0;
                let mut hit = dirty & self.has_code_main[wi];
                if hit == 0 {
                    continue;
                }
                self.has_code_main[wi] &= !hit;
                while hit != 0 {
                    let bit = hit.trailing_zeros() as usize;
                    hit &= hit - 1;
                    let page = (wi << 6) | bit;
                    let mut list = std::mem::take(&mut self.page_main[page]);
                    for (cpu, tag) in list.drain(..) {
                        self.remove_entry(cpu, tag);
                        inval += 1;
                    }
                    self.page_main[page] = list;
                }
            }
        }

        if (regions & 2) != 0 {
            let dirty = bus.code_dirty_swram;
            bus.code_dirty_swram = 0;
            let mut hit = dirty & self.has_code_swram;
            self.has_code_swram &= !hit;
            while hit != 0 {
                let page = hit.trailing_zeros() as usize;
                hit &= hit - 1;
                let mut list = std::mem::take(&mut self.page_swram[page]);
                for (cpu, tag) in list.drain(..) {
                    self.remove_entry(cpu, tag);
                    inval += 1;
                }
                self.page_swram[page] = list;
            }
        }

        if (regions & 4) != 0 {
            let dirty = bus.code_dirty_wram7;
            bus.code_dirty_wram7 = 0;
            let mut hit = dirty & self.has_code_wram7;
            self.has_code_wram7 &= !hit;
            while hit != 0 {
                let page = hit.trailing_zeros() as usize;
                hit &= hit - 1;
                let mut list = std::mem::take(&mut self.page_wram7[page]);
                for tag in list.drain(..) {
                    self.remove_entry(1, tag);
                    inval += 1;
                }
                self.page_wram7[page] = list;
            }
        }
        inval
    }
}
