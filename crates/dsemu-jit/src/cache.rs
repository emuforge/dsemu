//! Direct-mapped L1 + HashMap L2 block cache with 1 KB page-granularity invalidation.

use std::collections::HashMap;

use dsemu_core::arm::Arm9;
use dsemu_core::bus::Bus;

use crate::runtime::BlockFn;

/// Size of the ARM9 direct-mapped L1 block cache (65,536 entries).
pub(crate) const ARM9_L1_BITS: usize = 16;
pub(crate) const ARM9_L1_SIZE: usize = 1 << ARM9_L1_BITS;
pub(crate) const ARM9_L1_MASK: usize = ARM9_L1_SIZE - 1;

/// Size of the ARM7 direct-mapped L1 block cache (32,768 entries).
pub(crate) const ARM7_L1_BITS: usize = 15;
pub(crate) const ARM7_L1_SIZE: usize = 1 << ARM7_L1_BITS;
pub(crate) const ARM7_L1_MASK: usize = ARM7_L1_SIZE - 1;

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

/// One direct-mapped L1 lookup slot.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct L1Entry {
    /// Full block key (`0` = empty).
    pub tag: u64,
    /// Compiled block pointer (`None` = empty).
    pub func: Option<BlockFn>,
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

/// Computes the ARM9 L1 slot index for `pc`.
#[inline(always)]
pub(crate) fn arm9_l1_index(pc: u32) -> usize {
    ((pc >> 1) as usize) & ARM9_L1_MASK
}

/// Computes the ARM7 L1 slot index for `pc`.
#[inline(always)]
pub(crate) fn arm7_l1_index(pc: u32) -> usize {
    ((pc >> 1) as usize) & ARM7_L1_MASK
}

/// Block caches and 1 KB page invalidation tables for both ARM9 and ARM7.
pub(crate) struct BlockCache {
    pub arm9_l1: Box<[L1Entry; ARM9_L1_SIZE]>,
    pub arm7_l1: Box<[L1Entry; ARM7_L1_SIZE]>,
    pub arm9_l2: HashMap<u64, BlockFn>,
    pub arm7_l2: HashMap<u64, BlockFn>,

    /// Bitmask of 1 KB Main RAM pages containing at least one compiled block (`4096` bits).
    pub has_code_main: Box<[u64; 64]>,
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
}

impl BlockCache {
    pub(crate) fn new() -> Self {
        Self {
            arm9_l1: vec![L1Entry::default(); ARM9_L1_SIZE].into_boxed_slice().try_into().unwrap(),
            arm7_l1: vec![L1Entry::default(); ARM7_L1_SIZE].into_boxed_slice().try_into().unwrap(),
            arm9_l2: HashMap::with_capacity(4096),
            arm7_l2: HashMap::with_capacity(2048),
            has_code_main: Box::new([0u64; 64]),
            has_code_wram7: 0,
            page_main: vec![Vec::new(); 4096],
            page_itcm: vec![Vec::new(); 32],
            page_swram: vec![Vec::new(); 32],
            page_wram7: vec![Vec::new(); 64],
            last_bus_epoch: 0,
            last_cp15_epoch: 0,
        }
    }

    /// Clears all L1/L2 entries and page tracking tables.
    pub(crate) fn clear(&mut self) {
        self.arm9_l1.fill(L1Entry::default());
        self.arm7_l1.fill(L1Entry::default());
        self.arm9_l2.clear();
        self.arm7_l2.clear();
        self.has_code_main.fill(0);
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
    pub(crate) fn insert_arm9(&mut self, pc: u32, tag: u64, region: CodeRegion, func: BlockFn) {
        self.arm9_l2.insert(tag, func);
        self.arm9_l1[arm9_l1_index(pc)] = L1Entry { tag, func: Some(func) };
        match region {
            CodeRegion::MainRam(page) => {
                self.page_main[page].push((0, tag));
                self.has_code_main[page >> 6] |= 1u64 << (page & 63);
            }
            CodeRegion::Itcm(page) => {
                self.page_itcm[page].push(tag);
            }
            CodeRegion::SharedWram(page) => {
                self.page_swram[page].push((0, tag));
            }
            CodeRegion::Arm7Wram(_) | CodeRegion::Bios => {}
        }
    }

    /// Inserts a newly compiled ARM7 block into L1, L2, and its 1 KB page list.
    pub(crate) fn insert_arm7(&mut self, pc: u32, tag: u64, region: CodeRegion, func: BlockFn) {
        self.arm7_l2.insert(tag, func);
        self.arm7_l1[arm7_l1_index(pc)] = L1Entry { tag, func: Some(func) };
        match region {
            CodeRegion::MainRam(page) => {
                self.page_main[page].push((1, tag));
                self.has_code_main[page >> 6] |= 1u64 << (page & 63);
            }
            CodeRegion::SharedWram(page) => {
                self.page_swram[page].push((1, tag));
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
    pub(crate) fn sync_dirty(&mut self, bus: &mut Bus, arm9: Option<&mut Arm9>) {
        if bus.code_epoch != self.last_bus_epoch {
            self.clear();
            self.last_bus_epoch = bus.code_epoch;
            if let Some(a9) = arm9 {
                self.last_cp15_epoch = a9.cp15_epoch;
                a9.itcm_dirty = 0;
            }
            bus.code_dirty_regions = 0;
            bus.code_dirty_main.fill(0);
            bus.code_dirty_swram = 0;
            bus.code_dirty_wram7 = 0;
            return;
        }

        if let Some(a9) = arm9 {
            if a9.cp15_epoch != self.last_cp15_epoch {
                // ITCM size or PU mapping changed: flush caches cleanly so ITCM/Main RAM shadows
                // and `has_code_main` stay consistent.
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
                    }
                    self.page_itcm[page] = list;
                }
            }
        }

        let regions = bus.code_dirty_regions;
        if regions == 0 {
            return;
        }
        bus.code_dirty_regions = 0;

        if (regions & 1) != 0 {
            for wi in 0..64 {
                let dirty = bus.code_dirty_main[wi];
                if dirty == 0 {
                    continue;
                }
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
                    }
                    self.page_main[page] = list;
                }
            }
        }

        if (regions & 2) != 0 {
            let mut mask = bus.code_dirty_swram;
            bus.code_dirty_swram = 0;
            while mask != 0 {
                let page = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let mut list = std::mem::take(&mut self.page_swram[page]);
                for (cpu, tag) in list.drain(..) {
                    self.remove_entry(cpu, tag);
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
                }
                self.page_wram7[page] = list;
            }
        }
    }
}
