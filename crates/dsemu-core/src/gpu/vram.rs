//! Nintendo DS VRAM banks A-I (656 KB), Palette (2 KB), OAM (2 KB), bank mapping,
//! and coherent flat caches for fast 2D/3D software rendering.
//!
//! Ported from melonDS `GPU.h` and `GPU.cpp` (GPL-3.0-or-later).

/// Dirty-tracking granularity in bytes (matches melonDS `VRAMDirtyGranularity`).
pub const VRAM_DIRTY_GRANULARITY: usize = 512;

/// Bank masks for VRAM banks A..I.
pub const VRAM_MASKS: [usize; 9] =
    [0x1FFFF, 0x1FFFF, 0x1FFFF, 0x1FFFF, 0xFFFF, 0x3FFF, 0x3FFF, 0x7FFF, 0x3FFF];

/// Sizes in bytes for VRAM banks A..I.
pub const VRAM_SIZES: [usize; 9] = [
    128 * 1024,
    128 * 1024,
    128 * 1024,
    128 * 1024,
    64 * 1024,
    16 * 1024,
    16 * 1024,
    32 * 1024,
    16 * 1024,
];

/// Converts a 15-bit DS palette color (with bit 15 as green LSB) to 18-bit `R | G<<8 | B<<16`.
#[inline(always)]
pub(crate) const fn rgb15_to_18(color: u16) -> u32 {
    let c = color as u32;
    let r = (c & 0x001F) << 1;
    let g = ((c & 0x03E0) << 4) | ((c & 0x8000) >> 7);
    let b = (c & 0x7C00) << 7;
    r | g | b
}

#[inline]
fn convert_pal_bytes_to_rgb18(src: &[u8], dst: &mut [u32]) {
    for (d, &pair) in dst.iter_mut().zip(src.as_chunks::<2>().0) {
        *d = rgb15_to_18(u16::from_le_bytes(pair));
    }
}

/// All VRAM banks, Palette RAM, OAM, bank mappings, and flat software-renderer caches.
#[derive(Clone)]
pub struct Vram {
    /// Palette RAM (2 KB: `0x000..0x200` BG A, `0x200..0x400` OBJ A, `0x400..0x600` BG B, `0x600..0x800` OBJ B).
    pub palette: Box<[u8; 2 * 1024]>,
    /// Pre-converted 18-bit RGB palette cache (1024 entries matching `palette`).
    pub palette_rgb18: Box<[u32; 1024]>,
    /// Object Attribute Memory (2 KB: `0x000..0x400` Engine A, `0x400..0x800` Engine B).
    pub oam: Box<[u8; 2 * 1024]>,
    /// Monotonic generation counters for Engine A/B OAM writes.
    pub(crate) oam_gen: [u32; 2],

    /// Raw VRAM banks A..I (heap-allocated to avoid stack overflow).
    pub banks: [Box<[u8]>; 9],

    /// `VRAMCNT_A..I` control registers.
    pub vram_cnt: [u8; 9],
    /// `VRAMSTAT` register (bit 0 = Bank C mapped to ARM7, bit 1 = Bank D mapped to ARM7).
    pub vram_stat: u8,

    /// Bitmask of banks mapped to LCDC (`0x06800000..`).
    pub map_lcdc: u32,
    /// Monotonic generation counters incremented on CPU/DMA writes to VRAM banks A..D (`0..=3`),
    /// but not on `DISPCAPCNT` captures. Used by hardware renderers to invalidate cached GPU captures.
    pub bank_cpu_gen: [u32; 4],
    pub(crate) map_abg: [u32; 0x20],
    pub(crate) map_aobj: [u32; 0x10],
    pub(crate) map_bbg: [u32; 0x8],
    pub(crate) map_bobj: [u32; 0x8],
    pub(crate) map_abg_ext_pal: [u32; 4],
    pub(crate) map_aobj_ext_pal: [u32; 1],
    pub(crate) map_bbg_ext_pal: [u32; 4],
    pub(crate) map_bobj_ext_pal: [u32; 1],
    pub(crate) map_texture: [u32; 4],
    pub(crate) map_tex_pal: [u32; 8],
    pub(crate) map_arm7: [u32; 2],

    // Per-bank dirty bitfield (256 bits = 128 KB / 512 B).
    dirty_bank: [[u64; 4]; 9],
    // Bitmask of banks that have any non-zero dirty bit (bits 0..9).
    dirty_any: u16,

    // Cached mappings for each flat view.
    cached_abg: [u32; 0x20],
    cached_bbg: [u32; 0x8],
    cached_aobj: [u32; 0x10],
    cached_bobj: [u32; 0x8],
    cached_abg_ext_pal: [u32; 4],
    cached_bbg_ext_pal: [u32; 4],
    cached_aobj_ext_pal: [u32; 1],
    cached_bobj_ext_pal: [u32; 1],
    cached_texture: [u32; 4],
    cached_tex_pal: [u32; 8],

    /// Flat coherent VRAM mirror for Engine A BG (512 KB).
    pub flat_abg: Box<[u8; 512 * 1024]>,
    /// Flat coherent VRAM mirror for Engine B BG (128 KB).
    pub flat_bbg: Box<[u8; 128 * 1024]>,
    /// Flat coherent VRAM mirror for Engine A OBJ (256 KB).
    pub flat_aobj: Box<[u8; 256 * 1024]>,
    /// Flat coherent VRAM mirror for Engine B OBJ (128 KB).
    pub flat_bobj: Box<[u8; 128 * 1024]>,
    /// Flat coherent VRAM mirror for Engine A BG extended palettes (32 KB).
    pub flat_abg_ext_pal: Box<[u8; 32 * 1024]>,
    /// Flat coherent VRAM mirror for Engine B BG extended palettes (32 KB).
    pub flat_bbg_ext_pal: Box<[u8; 32 * 1024]>,
    /// Flat coherent VRAM mirror for Engine A OBJ extended palette (8 KB).
    pub flat_aobj_ext_pal: Box<[u8; 8 * 1024]>,
    /// Flat coherent VRAM mirror for Engine B OBJ extended palette (8 KB).
    pub flat_bobj_ext_pal: Box<[u8; 8 * 1024]>,
    /// Pre-converted 18-bit RGB cache for Engine A BG extended palettes.
    pub flat_abg_ext_pal_rgb18: Box<[u32; 16 * 1024]>,
    /// Pre-converted 18-bit RGB cache for Engine B BG extended palettes.
    pub flat_bbg_ext_pal_rgb18: Box<[u32; 16 * 1024]>,
    /// Pre-converted 18-bit RGB cache for Engine A OBJ extended palette.
    pub flat_aobj_ext_pal_rgb18: Box<[u32; 4 * 1024]>,
    /// Pre-converted 18-bit RGB cache for Engine B OBJ extended palette.
    pub flat_bobj_ext_pal_rgb18: Box<[u32; 4 * 1024]>,
    /// Flat coherent VRAM mirror for 3D textures (512 KB).
    pub flat_texture: Box<[u8; 512 * 1024]>,
    /// Flat coherent VRAM mirror for 3D texture palettes (128 KB).
    pub flat_tex_pal: Box<[u8; 128 * 1024]>,
    /// 512-byte dirty block mask for `flat_texture` (`1024` blocks = 16 x 64 bits), populated by `make_texture_coherent`.
    pub dirty_tex_blocks: [u64; 16],
    /// 512-byte dirty block mask for `flat_tex_pal` (`256` blocks = 4 x 64 bits), populated by `make_texture_coherent`.
    pub dirty_tex_pal_blocks: [u64; 4],
}

impl Default for Vram {
    fn default() -> Self {
        Self::new()
    }
}

impl Vram {
    /// Allocates and zeroes all VRAM banks, Palette, OAM, and flat mirrors.
    #[must_use]
    pub fn new() -> Self {
        let mut vram = Self {
            palette: Box::new([0u8; 2 * 1024]),
            palette_rgb18: vec![0u32; 1024].into_boxed_slice().try_into().unwrap(),
            oam: Box::new([0u8; 2 * 1024]),
            oam_gen: [1; 2],
            banks: core::array::from_fn(|i| vec![0u8; VRAM_SIZES[i]].into_boxed_slice()),
            vram_cnt: [0; 9],
            vram_stat: 0,
            map_lcdc: 0,
            bank_cpu_gen: [1; 4],
            map_abg: [0; 0x20],
            map_aobj: [0; 0x10],
            map_bbg: [0; 0x8],
            map_bobj: [0; 0x8],
            map_abg_ext_pal: [0; 4],
            map_aobj_ext_pal: [0; 1],
            map_bbg_ext_pal: [0; 4],
            map_bobj_ext_pal: [0; 1],
            map_texture: [0; 4],
            map_tex_pal: [0; 8],
            map_arm7: [0; 2],
            dirty_bank: [[0; 4]; 9],
            dirty_any: 0,
            cached_abg: [0x8000; 0x20],
            cached_bbg: [0x8000; 0x8],
            cached_aobj: [0x8000; 0x10],
            cached_bobj: [0x8000; 0x8],
            cached_abg_ext_pal: [0x8000; 4],
            cached_bbg_ext_pal: [0x8000; 4],
            cached_aobj_ext_pal: [0x8000; 1],
            cached_bobj_ext_pal: [0x8000; 1],
            cached_texture: [0x8000; 4],
            cached_tex_pal: [0x8000; 8],
            flat_abg: vec![0u8; 512 * 1024].into_boxed_slice().try_into().unwrap(),
            flat_bbg: vec![0u8; 128 * 1024].into_boxed_slice().try_into().unwrap(),
            flat_aobj: vec![0u8; 256 * 1024].into_boxed_slice().try_into().unwrap(),
            flat_bobj: vec![0u8; 128 * 1024].into_boxed_slice().try_into().unwrap(),
            flat_abg_ext_pal: vec![0u8; 32 * 1024].into_boxed_slice().try_into().unwrap(),
            flat_bbg_ext_pal: vec![0u8; 32 * 1024].into_boxed_slice().try_into().unwrap(),
            flat_aobj_ext_pal: vec![0u8; 8 * 1024].into_boxed_slice().try_into().unwrap(),
            flat_bobj_ext_pal: vec![0u8; 8 * 1024].into_boxed_slice().try_into().unwrap(),
            flat_abg_ext_pal_rgb18: vec![0u32; 16 * 1024].into_boxed_slice().try_into().unwrap(),
            flat_bbg_ext_pal_rgb18: vec![0u32; 16 * 1024].into_boxed_slice().try_into().unwrap(),
            flat_aobj_ext_pal_rgb18: vec![0u32; 4 * 1024].into_boxed_slice().try_into().unwrap(),
            flat_bobj_ext_pal_rgb18: vec![0u32; 4 * 1024].into_boxed_slice().try_into().unwrap(),
            flat_texture: vec![0u8; 512 * 1024].into_boxed_slice().try_into().unwrap(),
            flat_tex_pal: vec![0u8; 128 * 1024].into_boxed_slice().try_into().unwrap(),
            dirty_tex_blocks: [u64::MAX; 16],
            dirty_tex_pal_blocks: [u64::MAX; 4],
        };
        vram.reset();
        vram
    }

    /// Resets all VRAM banks, Palette, OAM, mappings, and dirty caches.
    pub fn reset(&mut self) {
        self.palette.fill(0);
        self.palette_rgb18.fill(0);
        self.oam.fill(0);
        self.oam_gen[0] = self.oam_gen[0].wrapping_add(1);
        self.oam_gen[1] = self.oam_gen[1].wrapping_add(1);
        for bank in &mut self.banks {
            bank.fill(0);
        }
        self.vram_cnt = [0; 9];
        self.vram_stat = 0;
        self.map_lcdc = 0;
        self.map_abg = [0; 0x20];
        self.map_aobj = [0; 0x10];
        self.map_bbg = [0; 0x8];
        self.map_bobj = [0; 0x8];
        self.map_abg_ext_pal = [0; 4];
        self.map_aobj_ext_pal = [0; 1];
        self.map_bbg_ext_pal = [0; 4];
        self.map_bobj_ext_pal = [0; 1];
        self.map_texture = [0; 4];
        self.map_tex_pal = [0; 8];
        self.map_arm7 = [0; 2];
        self.reset_cache();
    }

    /// Rebuilds all derived VRAM mappings and invalidates flat mirrors after savestate load.
    pub(crate) fn rebuild_after_load(&mut self) {
        let saved = self.vram_cnt;
        self.vram_cnt = [0; 9];
        self.vram_stat = 0;
        self.map_lcdc = 0;
        self.map_abg = [0; 0x20];
        self.map_aobj = [0; 0x10];
        self.map_bbg = [0; 0x8];
        self.map_bobj = [0; 0x8];
        self.map_abg_ext_pal = [0; 4];
        self.map_aobj_ext_pal = [0; 1];
        self.map_bbg_ext_pal = [0; 4];
        self.map_bobj_ext_pal = [0; 1];
        self.map_texture = [0; 4];
        self.map_tex_pal = [0; 8];
        self.map_arm7 = [0; 2];
        self.map_vram_ab(0, saved[0]);
        self.map_vram_ab(1, saved[1]);
        self.map_vram_cd(2, saved[2]);
        self.map_vram_cd(3, saved[3]);
        self.map_vram_e(saved[4]);
        self.map_vram_fg(5, saved[5]);
        self.map_vram_fg(6, saved[6]);
        self.map_vram_h(saved[7]);
        self.map_vram_i(saved[8]);
        self.reset_cache();
        convert_pal_bytes_to_rgb18(&self.palette[..], &mut self.palette_rgb18[..]);
        self.oam_gen[0] = self.oam_gen[0].wrapping_add(1);
        self.oam_gen[1] = self.oam_gen[1].wrapping_add(1);
        self.dirty_bank = [[u64::MAX; 4]; 9];
        self.dirty_any = 0x1FF;
        for g in &mut self.bank_cpu_gen {
            *g = g.wrapping_add(1);
        }
    }

    /// Invalidates all flat VRAM caches (used on reset and savestate load).
    pub fn reset_cache(&mut self) {
        for g in &mut self.bank_cpu_gen {
            *g = g.wrapping_add(1);
        }
        self.dirty_bank = [[0; 4]; 9];
        self.dirty_any = 0;
        self.cached_abg.fill(0x8000);
        self.cached_bbg.fill(0x8000);
        self.cached_aobj.fill(0x8000);
        self.cached_bobj.fill(0x8000);
        self.cached_abg_ext_pal.fill(0x8000);
        self.cached_bbg_ext_pal.fill(0x8000);
        self.cached_aobj_ext_pal.fill(0x8000);
        self.cached_bobj_ext_pal.fill(0x8000);
        self.cached_texture.fill(0x8000);
        self.cached_tex_pal.fill(0x8000);
        self.flat_abg.fill(0);
        self.flat_bbg.fill(0);
        self.flat_aobj.fill(0);
        self.flat_bobj.fill(0);
        self.flat_abg_ext_pal.fill(0);
        self.flat_bbg_ext_pal.fill(0);
        self.flat_aobj_ext_pal.fill(0);
        self.flat_bobj_ext_pal.fill(0);
        self.flat_abg_ext_pal_rgb18.fill(0);
        self.flat_bbg_ext_pal_rgb18.fill(0);
        self.flat_aobj_ext_pal_rgb18.fill(0);
        self.flat_bobj_ext_pal_rgb18.fill(0);
        self.flat_texture.fill(0);
        self.flat_tex_pal.fill(0);
        self.dirty_tex_blocks = [u64::MAX; 16];
        self.dirty_tex_pal_blocks = [u64::MAX; 4];
    }

    /// Clears the texture/palette dirty masks after a hardware renderer consumes them.
    #[inline]
    pub fn clear_tex_dirty(&mut self) {
        self.dirty_tex_blocks = [0; 16];
        self.dirty_tex_pal_blocks = [0; 4];
    }

    #[inline(always)]
    pub(crate) fn mark_dirty(&mut self, bank: usize, offset: usize) {
        let blk = offset >> 9;
        self.dirty_bank[bank][blk >> 6] |= 1u64 << (blk & 63);
        self.dirty_any |= 1u16 << bank;
    }

    #[inline(always)]
    fn mark_cpu_dirty(&mut self, bank: usize, offset: usize) {
        self.mark_dirty(bank, offset);
        if bank < 4 {
            self.bank_cpu_gen[bank] = self.bank_cpu_gen[bank].wrapping_add(1);
        }
    }

    /// Returns the single VRAM bank (`0..=3`, banks A..D) backing Engine B BG slots
    /// covering `[base_addr .. base_addr + byte_len)`, if all slots map cleanly to
    /// that one bank. Used to detect Bank C capture displays on Engine B.
    #[must_use]
    pub fn engine_b_bg_capture_bank(&self, base_addr: usize, byte_len: usize) -> Option<u8> {
        let first_slot = (base_addr >> 14) & 7;
        let last_slot = ((base_addr + byte_len.saturating_sub(1)) >> 14) & 7;
        if last_slot < first_slot {
            return None;
        }
        let mask0 = self.map_bbg[first_slot];
        if mask0 == 0 || !mask0.is_power_of_two() {
            return None;
        }
        let bank = mask0.trailing_zeros() as u8;
        if bank >= 4 {
            return None;
        }
        if self.map_bbg[(first_slot + 1)..=last_slot].iter().any(|&m| m != mask0) {
            return None;
        }
        Some(bank)
    }

    /// Returns the single VRAM bank (`0..=3`) mapped to 3D texture slot `slot` (`0..4`), if any.
    #[must_use]
    pub fn texture_slot_bank(&self, slot: usize) -> Option<u8> {
        if slot >= 4 {
            return None;
        }
        let mask = self.map_texture[slot];
        if mask != 0 && mask.is_power_of_two() {
            let bank = mask.trailing_zeros() as u8;
            if bank < 4 {
                return Some(bank);
            }
        }
        None
    }

    /// Maps `VRAMCNT_A` (bank 0) or `VRAMCNT_B` (bank 1).
    pub fn map_vram_ab(&mut self, bank: usize, cnt: u8) {
        let cnt = cnt & 0x9B;
        let old = self.vram_cnt[bank];
        self.vram_cnt[bank] = cnt;
        if old == cnt {
            return;
        }
        let old_ofs = usize::from((old >> 3) & 0x3);
        let ofs = usize::from((cnt >> 3) & 0x3);
        let bmask = 1u32 << bank;

        if (old & 0x80) != 0 {
            match old & 0x3 {
                0 => self.map_lcdc &= !bmask,
                1 => {
                    for i in 0..8 {
                        self.map_abg[(old_ofs << 3) + i] &= !bmask;
                    }
                }
                2 => {
                    let base = (old_ofs & 1) << 3;
                    for i in 0..8 {
                        self.map_aobj[base + i] &= !bmask;
                    }
                }
                3 => self.map_texture[old_ofs] &= !bmask,
                _ => {}
            }
        }
        if (cnt & 0x80) != 0 {
            match cnt & 0x3 {
                0 => self.map_lcdc |= bmask,
                1 => {
                    for i in 0..8 {
                        self.map_abg[(ofs << 3) + i] |= bmask;
                    }
                }
                2 => {
                    let base = (ofs & 1) << 3;
                    for i in 0..8 {
                        self.map_aobj[base + i] |= bmask;
                    }
                }
                3 => self.map_texture[ofs] |= bmask,
                _ => {}
            }
        }
    }

    /// Maps `VRAMCNT_C` (bank 2) or `VRAMCNT_D` (bank 3).
    pub fn map_vram_cd(&mut self, bank: usize, cnt: u8) {
        let cnt = cnt & 0x9F;
        let old = self.vram_cnt[bank];
        self.vram_cnt[bank] = cnt;
        if old == cnt {
            return;
        }
        self.vram_stat &= !(1 << (bank - 2));
        let old_ofs = usize::from((old >> 3) & 0x7);
        let ofs = usize::from((cnt >> 3) & 0x7);
        let bmask = 1u32 << bank;

        if (old & 0x80) != 0 {
            match old & 0x7 {
                0 => self.map_lcdc &= !bmask,
                1 => {
                    for i in 0..8 {
                        self.map_abg[((old_ofs & 3) << 3) + i] &= !bmask;
                    }
                }
                2 => self.map_arm7[old_ofs & 1] &= !bmask,
                3 => self.map_texture[old_ofs & 3] &= !bmask,
                4 => {
                    if bank == 2 {
                        for slot in &mut self.map_bbg {
                            *slot &= !bmask;
                        }
                    } else {
                        for slot in &mut self.map_bobj {
                            *slot &= !bmask;
                        }
                    }
                }
                _ => {}
            }
        }
        if (cnt & 0x80) != 0 {
            match cnt & 0x7 {
                0 => self.map_lcdc |= bmask,
                1 => {
                    for i in 0..8 {
                        self.map_abg[((ofs & 3) << 3) + i] |= bmask;
                    }
                }
                2 => {
                    self.map_arm7[ofs & 1] |= bmask;
                    self.dirty_bank[bank] = [u64::MAX; 4];
                    self.vram_stat |= 1 << (bank - 2);
                }
                3 => self.map_texture[ofs & 3] |= bmask,
                4 => {
                    if bank == 2 {
                        for slot in &mut self.map_bbg {
                            *slot |= bmask;
                        }
                    } else {
                        for slot in &mut self.map_bobj {
                            *slot |= bmask;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Maps `VRAMCNT_E` (bank 4).
    pub fn map_vram_e(&mut self, cnt: u8) {
        let bank = 4;
        let cnt = cnt & 0x87;
        let old = self.vram_cnt[bank];
        self.vram_cnt[bank] = cnt;
        if old == cnt {
            return;
        }
        let bmask = 1u32 << bank;

        if (old & 0x80) != 0 {
            match old & 0x7 {
                0 => self.map_lcdc &= !bmask,
                1 => {
                    for slot in &mut self.map_abg[..4] {
                        *slot &= !bmask;
                    }
                }
                2 => {
                    for slot in &mut self.map_aobj[..4] {
                        *slot &= !bmask;
                    }
                }
                3 => {
                    for slot in &mut self.map_tex_pal[..4] {
                        *slot &= !bmask;
                    }
                }
                4 => {
                    for slot in &mut self.map_abg_ext_pal {
                        *slot &= !bmask;
                    }
                }
                _ => {}
            }
        }
        if (cnt & 0x80) != 0 {
            match cnt & 0x7 {
                0 => self.map_lcdc |= bmask,
                1 => {
                    for slot in &mut self.map_abg[..4] {
                        *slot |= bmask;
                    }
                }
                2 => {
                    for slot in &mut self.map_aobj[..4] {
                        *slot |= bmask;
                    }
                }
                3 => {
                    for slot in &mut self.map_tex_pal[..4] {
                        *slot |= bmask;
                    }
                }
                4 => {
                    for slot in &mut self.map_abg_ext_pal {
                        *slot |= bmask;
                    }
                }
                _ => {}
            }
        }
    }

    /// Maps `VRAMCNT_F` (bank 5) or `VRAMCNT_G` (bank 6).
    pub fn map_vram_fg(&mut self, bank: usize, cnt: u8) {
        let cnt = cnt & 0x9F;
        let old = self.vram_cnt[bank];
        self.vram_cnt[bank] = cnt;
        if old == cnt {
            return;
        }
        let old_ofs = usize::from((old >> 3) & 0x7);
        let ofs = usize::from((cnt >> 3) & 0x7);
        let bmask = 1u32 << bank;

        if (old & 0x80) != 0 {
            match old & 0x7 {
                0 => self.map_lcdc &= !bmask,
                1 => {
                    let base = (old_ofs & 1) + ((old_ofs & 2) << 1);
                    self.map_abg[base] &= !bmask;
                    self.map_abg[base + 2] &= !bmask;
                }
                2 => {
                    let base = (old_ofs & 1) + ((old_ofs & 2) << 1);
                    self.map_aobj[base] &= !bmask;
                    self.map_aobj[base + 2] &= !bmask;
                }
                3 => {
                    let idx = (old_ofs & 1) + ((old_ofs & 2) << 1);
                    self.map_tex_pal[idx] &= !bmask;
                }
                4 => {
                    let base = (old_ofs & 1) << 1;
                    self.map_abg_ext_pal[base] &= !bmask;
                    self.map_abg_ext_pal[base + 1] &= !bmask;
                }
                5 => self.map_aobj_ext_pal[0] &= !bmask,
                _ => {}
            }
        }
        if (cnt & 0x80) != 0 {
            match cnt & 0x7 {
                0 => self.map_lcdc |= bmask,
                1 => {
                    let base = (ofs & 1) + ((ofs & 2) << 1);
                    self.map_abg[base] |= bmask;
                    self.map_abg[base + 2] |= bmask;
                }
                2 => {
                    let base = (ofs & 1) + ((ofs & 2) << 1);
                    self.map_aobj[base] |= bmask;
                    self.map_aobj[base + 2] |= bmask;
                }
                3 => {
                    let idx = (ofs & 1) + ((ofs & 2) << 1);
                    self.map_tex_pal[idx] |= bmask;
                }
                4 => {
                    let base = (ofs & 1) << 1;
                    self.map_abg_ext_pal[base] |= bmask;
                    self.map_abg_ext_pal[base + 1] |= bmask;
                }
                5 => self.map_aobj_ext_pal[0] |= bmask,
                _ => {}
            }
        }
    }

    /// Maps `VRAMCNT_H` (bank 7).
    pub fn map_vram_h(&mut self, cnt: u8) {
        let bank = 7;
        let cnt = cnt & 0x83;
        let old = self.vram_cnt[bank];
        self.vram_cnt[bank] = cnt;
        if old == cnt {
            return;
        }
        let bmask = 1u32 << bank;

        if (old & 0x80) != 0 {
            match old & 0x3 {
                0 => self.map_lcdc &= !bmask,
                1 => {
                    for i in [0, 1, 4, 5] {
                        self.map_bbg[i] &= !bmask;
                    }
                }
                2 => {
                    for slot in &mut self.map_bbg_ext_pal {
                        *slot &= !bmask;
                    }
                }
                _ => {}
            }
        }
        if (cnt & 0x80) != 0 {
            match cnt & 0x3 {
                0 => self.map_lcdc |= bmask,
                1 => {
                    for i in [0, 1, 4, 5] {
                        self.map_bbg[i] |= bmask;
                    }
                }
                2 => {
                    for slot in &mut self.map_bbg_ext_pal {
                        *slot |= bmask;
                    }
                }
                _ => {}
            }
        }
    }

    /// Maps `VRAMCNT_I` (bank 8).
    pub fn map_vram_i(&mut self, cnt: u8) {
        let bank = 8;
        let cnt = cnt & 0x83;
        let old = self.vram_cnt[bank];
        self.vram_cnt[bank] = cnt;
        if old == cnt {
            return;
        }
        let bmask = 1u32 << bank;

        if (old & 0x80) != 0 {
            match old & 0x3 {
                0 => self.map_lcdc &= !bmask,
                1 => {
                    for i in [2, 3, 6, 7] {
                        self.map_bbg[i] &= !bmask;
                    }
                }
                2 => {
                    for slot in &mut self.map_bobj {
                        *slot &= !bmask;
                    }
                }
                3 => self.map_bobj_ext_pal[0] &= !bmask,
                _ => {}
            }
        }
        if (cnt & 0x80) != 0 {
            match cnt & 0x3 {
                0 => self.map_lcdc |= bmask,
                1 => {
                    for i in [2, 3, 6, 7] {
                        self.map_bbg[i] |= bmask;
                    }
                }
                2 => {
                    for slot in &mut self.map_bobj {
                        *slot |= bmask;
                    }
                }
                3 => self.map_bobj_ext_pal[0] |= bmask,
                _ => {}
            }
        }
    }

    // ---- LCDC reads/writes ----

    #[inline]
    fn decode_lcdc(addr: u32) -> Option<(usize, usize)> {
        let masked = addr & 0xFF8F_C000;
        let a = addr as usize;
        match masked {
            0x0680_0000..=0x0681_C000 => Some((0, a & 0x1FFFF)),
            0x0682_0000..=0x0683_C000 => Some((1, a & 0x1FFFF)),
            0x0684_0000..=0x0685_C000 => Some((2, a & 0x1FFFF)),
            0x0686_0000..=0x0687_C000 => Some((3, a & 0x1FFFF)),
            0x0688_0000..=0x0688_C000 => Some((4, a & 0xFFFF)),
            0x0689_0000 => Some((5, a & 0x3FFF)),
            0x0689_4000 => Some((6, a & 0x3FFF)),
            0x0689_8000 | 0x0689_C000 => Some((7, a & 0x7FFF)),
            0x068A_0000 => Some((8, a & 0x3FFF)),
            _ => None,
        }
    }

    /// Reads 8 bits from LCDC VRAM (`0x06800000..`).
    #[inline]
    #[must_use]
    pub fn read_lcdc8(&self, addr: u32) -> u8 {
        if let Some((bank, off)) = Self::decode_lcdc(addr)
            && (self.map_lcdc & (1 << bank)) != 0
        {
            return self.banks[bank][off];
        }
        0
    }

    /// Reads 16 bits from LCDC VRAM (`0x06800000..`).
    #[inline]
    #[must_use]
    pub fn read_lcdc16(&self, addr: u32) -> u16 {
        if let Some((bank, off)) = Self::decode_lcdc(addr & !1)
            && (self.map_lcdc & (1 << bank)) != 0
        {
            let b = &self.banks[bank];
            return u16::from_le_bytes([b[off], b[off + 1]]);
        }
        0
    }

    /// Reads 32 bits from LCDC VRAM (`0x06800000..`).
    #[inline]
    #[must_use]
    pub fn read_lcdc32(&self, addr: u32) -> u32 {
        if let Some((bank, off)) = Self::decode_lcdc(addr & !3)
            && (self.map_lcdc & (1 << bank)) != 0
        {
            let b = &self.banks[bank];
            return u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]);
        }
        0
    }

    /// Writes 16 bits to LCDC VRAM (`0x06800000..`).
    #[inline]
    pub fn write_lcdc16(&mut self, addr: u32, val: u16) {
        if let Some((bank, off)) = Self::decode_lcdc(addr & !1)
            && (self.map_lcdc & (1 << bank)) != 0
        {
            self.banks[bank][off..off + 2].copy_from_slice(&val.to_le_bytes());
            self.mark_cpu_dirty(bank, off);
        }
    }

    /// Writes 32 bits to LCDC VRAM (`0x06800000..`).
    #[inline]
    pub fn write_lcdc32(&mut self, addr: u32, val: u32) {
        if let Some((bank, off)) = Self::decode_lcdc(addr & !3)
            && (self.map_lcdc & (1 << bank)) != 0
        {
            self.banks[bank][off..off + 4].copy_from_slice(&val.to_le_bytes());
            self.mark_cpu_dirty(bank, off);
        }
    }

    // ---- Generic masked bank read/write helpers ----

    #[inline]
    fn read_mask8(&self, mask: u32, addr: usize) -> u8 {
        let mut ret = 0u8;
        let mut m = mask;
        while m != 0 {
            let bank = m.trailing_zeros() as usize;
            m &= m - 1;
            ret |= self.banks[bank][addr & VRAM_MASKS[bank]];
        }
        ret
    }

    #[inline]
    fn read_mask16(&self, mask: u32, addr: usize) -> u16 {
        let mut ret = 0u16;
        let mut m = mask;
        while m != 0 {
            let bank = m.trailing_zeros() as usize;
            m &= m - 1;
            let off = addr & VRAM_MASKS[bank];
            let b = &self.banks[bank];
            ret |= u16::from_le_bytes([b[off], b[off + 1]]);
        }
        ret
    }

    #[inline]
    fn read_mask32(&self, mask: u32, addr: usize) -> u32 {
        let mut ret = 0u32;
        let mut m = mask;
        while m != 0 {
            let bank = m.trailing_zeros() as usize;
            m &= m - 1;
            let off = addr & VRAM_MASKS[bank];
            let b = &self.banks[bank];
            ret |= u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]);
        }
        ret
    }

    #[inline]
    fn write_mask8(&mut self, mask: u32, addr: usize, val: u8) {
        let mut m = mask;
        while m != 0 {
            let bank = m.trailing_zeros() as usize;
            m &= m - 1;
            let off = addr & VRAM_MASKS[bank];
            self.banks[bank][off] = val;
            self.mark_cpu_dirty(bank, off);
        }
    }

    #[inline]
    fn write_mask16(&mut self, mask: u32, addr: usize, val: u16) {
        let bytes = val.to_le_bytes();
        let mut m = mask;
        while m != 0 {
            let bank = m.trailing_zeros() as usize;
            m &= m - 1;
            let off = addr & VRAM_MASKS[bank];
            self.banks[bank][off..off + 2].copy_from_slice(&bytes);
            self.mark_cpu_dirty(bank, off);
        }
    }

    #[inline]
    fn write_mask32(&mut self, mask: u32, addr: usize, val: u32) {
        let bytes = val.to_le_bytes();
        let mut m = mask;
        while m != 0 {
            let bank = m.trailing_zeros() as usize;
            m &= m - 1;
            let off = addr & VRAM_MASKS[bank];
            self.banks[bank][off..off + 4].copy_from_slice(&bytes);
            self.mark_cpu_dirty(bank, off);
        }
    }

    // ---- ABG / AOBJ / BBG / BOBJ / ARM7 CPU accessors ----

    /// Reads 8/16/32 bits from Engine A BG VRAM (`0x06000000..`).
    #[inline]
    #[must_use]
    pub fn read_abg8(&self, addr: u32) -> u8 {
        self.read_mask8(self.map_abg[((addr >> 14) & 0x1F) as usize], addr as usize)
    }
    /// Reads 16 bits from Engine A BG VRAM.
    #[inline]
    #[must_use]
    pub fn read_abg16(&self, addr: u32) -> u16 {
        self.read_mask16(self.map_abg[((addr >> 14) & 0x1F) as usize], (addr & !1) as usize)
    }
    /// Reads 32 bits from Engine A BG VRAM.
    #[inline]
    #[must_use]
    pub fn read_abg32(&self, addr: u32) -> u32 {
        self.read_mask32(self.map_abg[((addr >> 14) & 0x1F) as usize], (addr & !3) as usize)
    }
    /// Writes 16 bits to Engine A BG VRAM.
    #[inline]
    pub fn write_abg16(&mut self, addr: u32, val: u16) {
        self.write_mask16(self.map_abg[((addr >> 14) & 0x1F) as usize], (addr & !1) as usize, val);
    }
    /// Writes 32 bits to Engine A BG VRAM.
    #[inline]
    pub fn write_abg32(&mut self, addr: u32, val: u32) {
        self.write_mask32(self.map_abg[((addr >> 14) & 0x1F) as usize], (addr & !3) as usize, val);
    }

    /// Reads 8 bits from Engine A OBJ VRAM (`0x06400000..`).
    #[inline]
    #[must_use]
    pub fn read_aobj8(&self, addr: u32) -> u8 {
        self.read_mask8(self.map_aobj[((addr >> 14) & 0xF) as usize], addr as usize)
    }
    /// Reads 16 bits from Engine A OBJ VRAM.
    #[inline]
    #[must_use]
    pub fn read_aobj16(&self, addr: u32) -> u16 {
        self.read_mask16(self.map_aobj[((addr >> 14) & 0xF) as usize], (addr & !1) as usize)
    }
    /// Reads 32 bits from Engine A OBJ VRAM.
    #[inline]
    #[must_use]
    pub fn read_aobj32(&self, addr: u32) -> u32 {
        self.read_mask32(self.map_aobj[((addr >> 14) & 0xF) as usize], (addr & !3) as usize)
    }
    /// Writes 16 bits to Engine A OBJ VRAM.
    #[inline]
    pub fn write_aobj16(&mut self, addr: u32, val: u16) {
        self.write_mask16(self.map_aobj[((addr >> 14) & 0xF) as usize], (addr & !1) as usize, val);
    }
    /// Writes 32 bits to Engine A OBJ VRAM.
    #[inline]
    pub fn write_aobj32(&mut self, addr: u32, val: u32) {
        self.write_mask32(self.map_aobj[((addr >> 14) & 0xF) as usize], (addr & !3) as usize, val);
    }

    /// Reads 8 bits from Engine B BG VRAM (`0x06200000..`).
    #[inline]
    #[must_use]
    pub fn read_bbg8(&self, addr: u32) -> u8 {
        self.read_mask8(self.map_bbg[((addr >> 14) & 0x7) as usize], addr as usize)
    }
    /// Reads 16 bits from Engine B BG VRAM.
    #[inline]
    #[must_use]
    pub fn read_bbg16(&self, addr: u32) -> u16 {
        self.read_mask16(self.map_bbg[((addr >> 14) & 0x7) as usize], (addr & !1) as usize)
    }
    /// Reads 32 bits from Engine B BG VRAM.
    #[inline]
    #[must_use]
    pub fn read_bbg32(&self, addr: u32) -> u32 {
        self.read_mask32(self.map_bbg[((addr >> 14) & 0x7) as usize], (addr & !3) as usize)
    }
    /// Writes 16 bits to Engine B BG VRAM.
    #[inline]
    pub fn write_bbg16(&mut self, addr: u32, val: u16) {
        self.write_mask16(self.map_bbg[((addr >> 14) & 0x7) as usize], (addr & !1) as usize, val);
    }
    /// Writes 32 bits to Engine B BG VRAM.
    #[inline]
    pub fn write_bbg32(&mut self, addr: u32, val: u32) {
        self.write_mask32(self.map_bbg[((addr >> 14) & 0x7) as usize], (addr & !3) as usize, val);
    }

    /// Reads 8 bits from Engine B OBJ VRAM (`0x06600000..`).
    #[inline]
    #[must_use]
    pub fn read_bobj8(&self, addr: u32) -> u8 {
        self.read_mask8(self.map_bobj[((addr >> 14) & 0x7) as usize], addr as usize)
    }
    /// Reads 16 bits from Engine B OBJ VRAM.
    #[inline]
    #[must_use]
    pub fn read_bobj16(&self, addr: u32) -> u16 {
        self.read_mask16(self.map_bobj[((addr >> 14) & 0x7) as usize], (addr & !1) as usize)
    }
    /// Reads 32 bits from Engine B OBJ VRAM.
    #[inline]
    #[must_use]
    pub fn read_bobj32(&self, addr: u32) -> u32 {
        self.read_mask32(self.map_bobj[((addr >> 14) & 0x7) as usize], (addr & !3) as usize)
    }
    /// Writes 16 bits to Engine B OBJ VRAM.
    #[inline]
    pub fn write_bobj16(&mut self, addr: u32, val: u16) {
        self.write_mask16(self.map_bobj[((addr >> 14) & 0x7) as usize], (addr & !1) as usize, val);
    }
    /// Writes 32 bits to Engine B OBJ VRAM.
    #[inline]
    pub fn write_bobj32(&mut self, addr: u32, val: u32) {
        self.write_mask32(self.map_bobj[((addr >> 14) & 0x7) as usize], (addr & !3) as usize, val);
    }

    /// Reads 8 bits from ARM7 VRAM (`0x06000000..`, banks C/D).
    #[inline]
    #[must_use]
    pub fn read_arm7_8(&self, addr: u32) -> u8 {
        self.read_mask8(self.map_arm7[((addr >> 17) & 1) as usize], addr as usize)
    }
    /// Reads 16 bits from ARM7 VRAM.
    #[inline]
    #[must_use]
    pub fn read_arm7_16(&self, addr: u32) -> u16 {
        self.read_mask16(self.map_arm7[((addr >> 17) & 1) as usize], (addr & !1) as usize)
    }
    /// Reads 32 bits from ARM7 VRAM.
    #[inline]
    #[must_use]
    pub fn read_arm7_32(&self, addr: u32) -> u32 {
        self.read_mask32(self.map_arm7[((addr >> 17) & 1) as usize], (addr & !3) as usize)
    }
    /// Writes 8 bits to ARM7 VRAM.
    #[inline]
    pub fn write_arm7_8(&mut self, addr: u32, val: u8) {
        self.write_mask8(self.map_arm7[((addr >> 17) & 1) as usize], addr as usize, val);
    }
    /// Writes 16 bits to ARM7 VRAM.
    #[inline]
    pub fn write_arm7_16(&mut self, addr: u32, val: u16) {
        self.write_mask16(self.map_arm7[((addr >> 17) & 1) as usize], (addr & !1) as usize, val);
    }
    /// Writes 32 bits to ARM7 VRAM.
    #[inline]
    pub fn write_arm7_32(&mut self, addr: u32, val: u32) {
        self.write_mask32(self.map_arm7[((addr >> 17) & 1) as usize], (addr & !3) as usize, val);
    }

    // ---- Palette & OAM accessors ----

    /// Reads 8 bits from Palette RAM (`0x05000000..`).
    #[inline]
    #[must_use]
    pub fn read_palette8(&self, addr: u32) -> u8 {
        self.palette[(addr & 0x7FF) as usize]
    }
    /// Reads 16 bits from Palette RAM.
    #[inline]
    #[must_use]
    pub fn read_palette16(&self, addr: u32) -> u16 {
        let off = (addr & 0x7FE) as usize;
        u16::from_le_bytes([self.palette[off], self.palette[off + 1]])
    }
    /// Reads 32 bits from Palette RAM.
    #[inline]
    #[must_use]
    pub fn read_palette32(&self, addr: u32) -> u32 {
        let off = (addr & 0x7FC) as usize;
        u32::from_le_bytes([
            self.palette[off],
            self.palette[off + 1],
            self.palette[off + 2],
            self.palette[off + 3],
        ])
    }
    /// Writes 16 bits to Palette RAM.
    #[inline]
    pub fn write_palette16(&mut self, addr: u32, val: u16) {
        let off = (addr & 0x7FE) as usize;
        self.palette[off..off + 2].copy_from_slice(&val.to_le_bytes());
        self.palette_rgb18[off >> 1] = rgb15_to_18(val);
    }
    /// Writes 32 bits to Palette RAM.
    #[inline]
    pub fn write_palette32(&mut self, addr: u32, val: u32) {
        let off = (addr & 0x7FC) as usize;
        self.palette[off..off + 4].copy_from_slice(&val.to_le_bytes());
        let idx = off >> 1;
        self.palette_rgb18[idx] = rgb15_to_18(val as u16);
        self.palette_rgb18[idx + 1] = rgb15_to_18((val >> 16) as u16);
    }

    /// Reads 8 bits from OAM (`0x07000000..`).
    #[inline]
    #[must_use]
    pub fn read_oam8(&self, addr: u32) -> u8 {
        self.oam[(addr & 0x7FF) as usize]
    }
    /// Reads 16 bits from OAM.
    #[inline]
    #[must_use]
    pub fn read_oam16(&self, addr: u32) -> u16 {
        let off = (addr & 0x7FE) as usize;
        u16::from_le_bytes([self.oam[off], self.oam[off + 1]])
    }
    /// Reads 32 bits from OAM.
    #[inline]
    #[must_use]
    pub fn read_oam32(&self, addr: u32) -> u32 {
        let off = (addr & 0x7FC) as usize;
        u32::from_le_bytes([self.oam[off], self.oam[off + 1], self.oam[off + 2], self.oam[off + 3]])
    }
    /// Writes 16 bits to OAM.
    #[inline]
    pub fn write_oam16(&mut self, addr: u32, val: u16) {
        let off = (addr & 0x7FE) as usize;
        self.oam[off..off + 2].copy_from_slice(&val.to_le_bytes());
        let eng = off >> 10;
        self.oam_gen[eng] = self.oam_gen[eng].wrapping_add(1);
    }
    /// Writes 32 bits to OAM.
    #[inline]
    pub fn write_oam32(&mut self, addr: u32, val: u32) {
        let off = (addr & 0x7FC) as usize;
        self.oam[off..off + 4].copy_from_slice(&val.to_le_bytes());
        let eng = off >> 10;
        self.oam_gen[eng] = self.oam_gen[eng].wrapping_add(1);
    }

    // ---- Flat VRAM cache synchronization ----

    /// Synchronizes one flat VRAM mirror against `current_maps` and per-bank dirty bits.
    /// Returns `true` if any 512-byte block changed.
    #[allow(clippy::too_many_arguments)]
    fn sync_flat(
        banks: &[Box<[u8]>; 9],
        dirty_bank: &mut [[u64; 4]; 9],
        dirty_any: &mut u16,
        flat: &mut [u8],
        current_maps: &[u32],
        cached_maps: &mut [u32],
        granularity: usize,
        ext_mask_override: Option<usize>,
    ) -> bool {
        Self::sync_flat_tracked(
            banks,
            dirty_bank,
            dirty_any,
            flat,
            current_maps,
            cached_maps,
            granularity,
            ext_mask_override,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_flat_tracked(
        banks: &[Box<[u8]>; 9],
        dirty_bank: &mut [[u64; 4]; 9],
        dirty_any: &mut u16,
        flat: &mut [u8],
        current_maps: &[u32],
        cached_maps: &mut [u32],
        granularity: usize,
        ext_mask_override: Option<usize>,
        mut dirty_out: Option<&mut [u64]>,
    ) -> bool {
        let blocks_per_slot = granularity / VRAM_DIRTY_GRANULARITY;
        let mut changed = false;
        let mut banks_to_clear = 0u32;
        let any_dirty = u32::from(*dirty_any);
        let mask_override = ext_mask_override.unwrap_or(usize::MAX);

        let mark_range = |out: &mut Option<&mut [u64]>, start_off: usize, bytes: usize| {
            if let Some(bits) = out.as_deref_mut() {
                let first = start_off >> 9;
                let count = bytes >> 9;
                for blk in first..(first + count) {
                    bits[blk >> 6] |= 1u64 << (blk & 63);
                }
            }
        };

        for (slot, (&cur_map, cached)) in
            current_maps.iter().zip(cached_maps.iter_mut()).enumerate()
        {
            let remapped = cur_map != *cached;
            if remapped {
                *cached = cur_map;
            }
            banks_to_clear |= cur_map;

            if cur_map == 0 {
                if remapped {
                    let slot_base = slot * granularity;
                    flat[slot_base..slot_base + granularity].fill(0);
                    mark_range(&mut dirty_out, slot_base, granularity);
                    changed = true;
                }
                continue;
            }

            if !remapped && (cur_map & any_dirty) == 0 {
                continue;
            }

            let slot_base = slot * granularity;
            let unique = (cur_map & (cur_map - 1)) == 0;
            if unique {
                let bank = cur_map.trailing_zeros() as usize;
                let bank_mask = VRAM_MASKS[bank] & mask_override;
                let bank_data = &banks[bank];

                if remapped {
                    changed = true;
                    mark_range(&mut dirty_out, slot_base, granularity);
                    if bank_mask + 1 >= granularity {
                        let boff = slot_base & bank_mask;
                        flat[slot_base..slot_base + granularity]
                            .copy_from_slice(&bank_data[boff..boff + granularity]);
                    } else {
                        for blk_in_slot in 0..blocks_per_slot {
                            let off = slot_base + blk_in_slot * VRAM_DIRTY_GRANULARITY;
                            let boff = off & bank_mask;
                            flat[off..off + VRAM_DIRTY_GRANULARITY]
                                .copy_from_slice(&bank_data[boff..boff + VRAM_DIRTY_GRANULARITY]);
                        }
                    }
                    continue;
                }

                // Coalesce contiguous dirty 512-byte blocks within this slot.
                let db = &dirty_bank[bank];
                let mut blk = 0usize;
                while blk < blocks_per_slot {
                    let off = slot_base + blk * VRAM_DIRTY_GRANULARITY;
                    let bank_blk = (off & bank_mask) >> 9;
                    if (db[bank_blk >> 6] & (1u64 << (bank_blk & 63))) == 0 {
                        blk += 1;
                        continue;
                    }
                    let start_blk = blk;
                    let start_boff = off & bank_mask;
                    blk += 1;
                    // Extend run while consecutive blocks are dirty and contiguous in bank.
                    while blk < blocks_per_slot {
                        let next_off = slot_base + blk * VRAM_DIRTY_GRANULARITY;
                        let next_boff = next_off & bank_mask;
                        if next_boff != start_boff + (blk - start_blk) * VRAM_DIRTY_GRANULARITY {
                            break;
                        }
                        let nb = next_boff >> 9;
                        if (db[nb >> 6] & (1u64 << (nb & 63))) == 0 {
                            break;
                        }
                        blk += 1;
                    }
                    let run_bytes = (blk - start_blk) * VRAM_DIRTY_GRANULARITY;
                    let start_off = slot_base + start_blk * VRAM_DIRTY_GRANULARITY;
                    flat[start_off..start_off + run_bytes]
                        .copy_from_slice(&bank_data[start_boff..start_boff + run_bytes]);
                    mark_range(&mut dirty_out, start_off, run_bytes);
                    changed = true;
                }
            } else {
                for blk_in_slot in 0..blocks_per_slot {
                    let off = slot_base + blk_in_slot * VRAM_DIRTY_GRANULARITY;
                    let mut is_dirty = remapped;
                    if !is_dirty {
                        let mut m = cur_map & any_dirty;
                        while m != 0 {
                            let bank = m.trailing_zeros() as usize;
                            m &= m - 1;
                            let bank_mask = VRAM_MASKS[bank] & mask_override;
                            let bank_blk = (off & bank_mask) >> 9;
                            if (dirty_bank[bank][bank_blk >> 6] & (1u64 << (bank_blk & 63))) != 0 {
                                is_dirty = true;
                                break;
                            }
                        }
                    }
                    if !is_dirty {
                        continue;
                    }
                    changed = true;
                    mark_range(&mut dirty_out, off, VRAM_DIRTY_GRANULARITY);
                    let dst = &mut flat[off..off + VRAM_DIRTY_GRANULARITY];
                    let mut m = cur_map;
                    let first_bank = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let first_boff = off & (VRAM_MASKS[first_bank] & mask_override);
                    dst.copy_from_slice(
                        &banks[first_bank][first_boff..first_boff + VRAM_DIRTY_GRANULARITY],
                    );
                    while m != 0 {
                        let bank = m.trailing_zeros() as usize;
                        m &= m - 1;
                        let boff = off & (VRAM_MASKS[bank] & mask_override);
                        let src = &banks[bank][boff..boff + VRAM_DIRTY_GRANULARITY];
                        for (d, s) in
                            dst.as_chunks_mut::<8>().0.iter_mut().zip(src.as_chunks::<8>().0)
                        {
                            let v = u64::from_ne_bytes(*d) | u64::from_ne_bytes(*s);
                            *d = v.to_ne_bytes();
                        }
                    }
                }
            }
        }

        let mut to_clear = banks_to_clear & any_dirty;
        while to_clear != 0 {
            let bank = to_clear.trailing_zeros() as usize;
            to_clear &= to_clear - 1;
            dirty_bank[bank] = [0; 4];
            *dirty_any &= !(1u16 << bank);
        }

        changed
    }

    /// Makes Engine A BG + BGExtPal + OBJExtPal flat mirrors coherent.
    pub fn make_engine_a_bg_coherent(&mut self) {
        Self::sync_flat(
            &self.banks,
            &mut self.dirty_bank,
            &mut self.dirty_any,
            &mut self.flat_abg[..],
            &self.map_abg,
            &mut self.cached_abg,
            16 * 1024,
            None,
        );
        if Self::sync_flat(
            &self.banks,
            &mut self.dirty_bank,
            &mut self.dirty_any,
            &mut self.flat_abg_ext_pal[..],
            &self.map_abg_ext_pal,
            &mut self.cached_abg_ext_pal,
            8 * 1024,
            Some(0x7FFF),
        ) {
            convert_pal_bytes_to_rgb18(
                &self.flat_abg_ext_pal[..],
                &mut self.flat_abg_ext_pal_rgb18[..],
            );
        }
        if Self::sync_flat(
            &self.banks,
            &mut self.dirty_bank,
            &mut self.dirty_any,
            &mut self.flat_aobj_ext_pal[..],
            &self.map_aobj_ext_pal,
            &mut self.cached_aobj_ext_pal,
            8 * 1024,
            Some(0x1FFF),
        ) {
            convert_pal_bytes_to_rgb18(
                &self.flat_aobj_ext_pal[..],
                &mut self.flat_aobj_ext_pal_rgb18[..],
            );
        }
    }

    /// Makes Engine B BG + BGExtPal + OBJExtPal flat mirrors coherent.
    pub fn make_engine_b_bg_coherent(&mut self) {
        Self::sync_flat(
            &self.banks,
            &mut self.dirty_bank,
            &mut self.dirty_any,
            &mut self.flat_bbg[..],
            &self.map_bbg,
            &mut self.cached_bbg,
            16 * 1024,
            None,
        );
        if Self::sync_flat(
            &self.banks,
            &mut self.dirty_bank,
            &mut self.dirty_any,
            &mut self.flat_bbg_ext_pal[..],
            &self.map_bbg_ext_pal,
            &mut self.cached_bbg_ext_pal,
            8 * 1024,
            Some(0x7FFF),
        ) {
            convert_pal_bytes_to_rgb18(
                &self.flat_bbg_ext_pal[..],
                &mut self.flat_bbg_ext_pal_rgb18[..],
            );
        }
        if Self::sync_flat(
            &self.banks,
            &mut self.dirty_bank,
            &mut self.dirty_any,
            &mut self.flat_bobj_ext_pal[..],
            &self.map_bobj_ext_pal,
            &mut self.cached_bobj_ext_pal,
            8 * 1024,
            Some(0x1FFF),
        ) {
            convert_pal_bytes_to_rgb18(
                &self.flat_bobj_ext_pal[..],
                &mut self.flat_bobj_ext_pal_rgb18[..],
            );
        }
    }

    /// Makes Engine A OBJ flat mirror coherent.
    pub fn make_engine_a_obj_coherent(&mut self) {
        Self::sync_flat(
            &self.banks,
            &mut self.dirty_bank,
            &mut self.dirty_any,
            &mut self.flat_aobj[..],
            &self.map_aobj,
            &mut self.cached_aobj,
            16 * 1024,
            None,
        );
    }

    /// Makes Engine B OBJ flat mirror coherent.
    pub fn make_engine_b_obj_coherent(&mut self) {
        Self::sync_flat(
            &self.banks,
            &mut self.dirty_bank,
            &mut self.dirty_any,
            &mut self.flat_bobj[..],
            &self.map_bobj,
            &mut self.cached_bobj,
            16 * 1024,
            None,
        );
    }

    /// Makes 3D Texture and TexPal flat mirrors coherent. Returns `true` if either changed.
    pub fn make_texture_coherent(&mut self) -> bool {
        let t = Self::sync_flat_tracked(
            &self.banks,
            &mut self.dirty_bank,
            &mut self.dirty_any,
            &mut self.flat_texture[..],
            &self.map_texture,
            &mut self.cached_texture,
            128 * 1024,
            None,
            Some(&mut self.dirty_tex_blocks),
        );
        let p = Self::sync_flat_tracked(
            &self.banks,
            &mut self.dirty_bank,
            &mut self.dirty_any,
            &mut self.flat_tex_pal[..],
            &self.map_tex_pal,
            &mut self.cached_tex_pal,
            16 * 1024,
            None,
            Some(&mut self.dirty_tex_pal_blocks),
        );
        t || p
    }
}
