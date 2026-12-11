//! Nintendo DS 2D graphics engines (Engine A and Engine B) and software scanline renderer.
//!
//! Ported from melonDS `GPU2D.cpp`, `GPU2D_Soft.cpp`, and `GPU_ColorOp.h` (GPL-3.0-or-later).

use crate::gpu::hw::{
    ENGINE_B_CAPTURE_BIT, INFO_FLAG_BLEND_3D, INFO_FLAG_BRIGHT_3D, INFO_MODE_2D_BLEND_3D,
    INFO_MODE_3D_OVER_2D, INFO_MODE_NONE, INFO_MODE_OBJ_ALPHA_3D, SENTINEL_3D,
};
use crate::gpu::vram::{Vram, rgb15_to_18};

// Sprite line attribute flags (matching `GPU2D_Soft.h`).
const OBJ_STANDARD_PAL: u32 = 1 << 12;
const OBJ_DIRECT_COLOR: u32 = 1 << 15;
const OBJ_BG_PRIO_MASK: u32 = 0x3 << 16;
const OBJ_IS_OPAQUE: u32 = 1 << 18;
const OBJ_OPA_PRIO_MASK: u32 = OBJ_BG_PRIO_MASK | OBJ_IS_OPAQUE;
const OBJ_IS_SPRITE: u32 = 1 << 19;
const OBJ_MOSAIC: u32 = 1 << 20;

const MOSAIC_TABLE: [[u8; 256]; 16] = {
    let mut table = [[0u8; 256]; 16];
    let mut m = 0;
    while m < 16 {
        let mut x = 0;
        while x < 256 {
            table[m][x] = (x % (m + 1)) as u8;
            x += 1;
        }
        m += 1;
    }
    table
};

/// 4-bit alpha blend (`EVA`/`EVB` in 0..=16) on 18-bit packed `R|G<<8|B<<16` colors.
#[inline]
#[must_use]
pub const fn color_blend4(val1: u32, val2: u32, eva: u32, evb: u32) -> u32 {
    let mut r = (((val1 & 0x0000_003F) * eva) + ((val2 & 0x0000_003F) * evb) + 0x0000_0008) >> 4;
    let mut g = ((((val1 & 0x0000_3F00) * eva) + ((val2 & 0x0000_3F00) * evb) + 0x0000_0800) >> 4)
        & 0x0000_7F00;
    let mut b = ((((val1 & 0x003F_0000) * eva) + ((val2 & 0x003F_0000) * evb) + 0x0008_0000) >> 4)
        & 0x007F_0000;
    if r > 0x0000_003F {
        r = 0x0000_003F;
    }
    if g > 0x0000_3F00 {
        g = 0x0000_3F00;
    }
    if b > 0x003F_0000 {
        b = 0x003F_0000;
    }
    r | g | b | 0xFF00_0000
}

/// 5-bit 3D-over-2D alpha blend on 18-bit packed colors.
#[inline]
#[must_use]
pub const fn color_blend5(val1: u32, val2: u32) -> u32 {
    let eva = ((val1 >> 24) & 0x1F) + 1;
    let evb = 32 - eva;
    if eva == 32 {
        return val1;
    }
    let mut r = (((val1 & 0x0000_003F) * eva) + ((val2 & 0x0000_003F) * evb) + 0x0000_0010) >> 5;
    let mut g = ((((val1 & 0x0000_3F00) * eva) + ((val2 & 0x0000_3F00) * evb) + 0x0000_1000) >> 5)
        & 0x0000_7F00;
    let mut b = ((((val1 & 0x003F_0000) * eva) + ((val2 & 0x003F_0000) * evb) + 0x0010_0000) >> 5)
        & 0x007F_0000;
    if r > 0x0000_003F {
        r = 0x0000_003F;
    }
    if g > 0x0000_3F00 {
        g = 0x0000_3F00;
    }
    if b > 0x003F_0000 {
        b = 0x003F_0000;
    }
    r | g | b | 0xFF00_0000
}

/// Brightness-increase effect on 18-bit packed color.
#[inline]
#[must_use]
pub const fn color_brightness_up(val: u32, factor: u32, bias: u32) -> u32 {
    let mut rb = val & 0x003F_003F;
    let mut g = val & 0x0000_3F00;
    rb += (((0x003F_003F - rb) * factor + bias * 0x0001_0001) >> 4) & 0x003F_003F;
    g += (((0x0000_3F00 - g) * factor + bias * 0x0000_0100) >> 4) & 0x0000_3F00;
    rb | g | 0xFF00_0000
}

/// Brightness-decrease effect on 18-bit packed color.
#[inline]
#[must_use]
pub const fn color_brightness_down(val: u32, factor: u32, bias: u32) -> u32 {
    let mut rb = val & 0x003F_003F;
    let mut g = val & 0x0000_3F00;
    rb -= ((rb * factor + bias * 0x0001_0001) >> 4) & 0x003F_003F;
    g -= ((g * factor + bias * 0x0000_0100) >> 4) & 0x0000_3F00;
    rb | g | 0xFF00_0000
}

#[inline(always)]
fn read_u16_slice(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ActiveSprite {
    a0: u16,
    a1: u16,
    a2: u16,
    width: i32,
    height: i32,
    bound_w: i32,
    bound_h: i32,
    raw_y: i32,
    xpos: i32,
    sprtype: u16,
    iswin: bool,
}

/// One 2D graphics engine (Engine A `num = 0` or Engine B `num = 1`) plus its software line buffers.
#[derive(Clone, Debug)]
pub struct Gpu2d {
    pub(crate) num: usize,
    pub(crate) enabled: bool,

    /// `DISPCNT` register.
    pub disp_cnt: u32,
    pub(crate) disp_cnt_latch: [u32; 3],
    pub(crate) layer_enable: u8,
    pub(crate) obj_enable: u8,
    pub(crate) forced_blank: u8,
    pub(crate) bg_cnt: [u16; 4],

    pub(crate) bg_x_pos: [u16; 4],
    pub(crate) bg_y_pos: [u16; 4],

    pub(crate) bg_x_ref: [i32; 2],
    pub(crate) bg_y_ref: [i32; 2],
    pub(crate) bg_x_ref_internal: [i32; 2],
    pub(crate) bg_y_ref_internal: [i32; 2],
    pub(crate) bg_x_ref_reload: [i32; 2],
    pub(crate) bg_y_ref_reload: [i32; 2],
    pub(crate) bg_rot_a: [i16; 2],
    pub(crate) bg_rot_b: [i16; 2],
    pub(crate) bg_rot_c: [i16; 2],
    pub(crate) bg_rot_d: [i16; 2],

    pub(crate) win0_coords: [u8; 4],
    pub(crate) win1_coords: [u8; 4],
    pub(crate) win_cnt: [u8; 4],
    pub(crate) win0_active: u8,
    pub(crate) win1_active: u8,

    pub(crate) bg_mosaic_size: [u8; 2],
    pub(crate) obj_mosaic_size: [u8; 2],
    pub(crate) bg_mosaic_y: u8,
    pub(crate) bg_mosaic_y_max: u8,
    pub(crate) obj_mosaic_y: u8,
    pub(crate) bg_mosaic_latch: bool,
    pub(crate) obj_mosaic_latch: bool,
    pub(crate) bg_mosaic_line: u32,
    pub(crate) obj_mosaic_line: u32,

    pub(crate) blend_cnt: u16,
    pub(crate) blend_alpha: u16,
    pub(crate) eva: u8,
    pub(crate) evb: u8,
    pub(crate) evy: u8,

    // Software renderer scanline scratch buffers.
    pub(crate) bg_obj_line: [u32; 512],
    pub(crate) window_mask: [u8; 256],
    pub(crate) window_mask_is_all_ff: bool,
    pub(crate) obj_line: [u32; 256],
    pub(crate) obj_window: [u8; 256],
    pub(crate) obj_window_dirty: bool,
    pub(crate) obj_prio_mask: u8,
    pub(crate) num_sprites: u32,
    pub(crate) cached_oam_gen: u32,
    pub(crate) active_sprites: [ActiveSprite; 128],
    pub(crate) active_sprite_count: usize,
    pub(crate) line_sprite_mask: [u128; 192],
    /// Composited 18-bit 2D output scanline (256 pixels).
    pub output_line: [u32; 256],
}

impl Gpu2d {
    /// Creates a new 2D engine (`0` = Engine A, `1` = Engine B).
    #[must_use]
    pub fn new(num: usize) -> Self {
        let mut g = Self {
            num,
            enabled: false,
            disp_cnt: 0,
            disp_cnt_latch: [0; 3],
            layer_enable: 0,
            obj_enable: 0,
            forced_blank: 0,
            bg_cnt: [0; 4],
            bg_x_pos: [0; 4],
            bg_y_pos: [0; 4],
            bg_x_ref: [0; 2],
            bg_y_ref: [0; 2],
            bg_x_ref_internal: [0; 2],
            bg_y_ref_internal: [0; 2],
            bg_x_ref_reload: [0; 2],
            bg_y_ref_reload: [0; 2],
            bg_rot_a: [0; 2],
            bg_rot_b: [0; 2],
            bg_rot_c: [0; 2],
            bg_rot_d: [0; 2],
            win0_coords: [0; 4],
            win1_coords: [0; 4],
            win_cnt: [0; 4],
            win0_active: 0,
            win1_active: 0,
            bg_mosaic_size: [0; 2],
            obj_mosaic_size: [0; 2],
            bg_mosaic_y: 0,
            bg_mosaic_y_max: 0,
            obj_mosaic_y: 0,
            bg_mosaic_latch: true,
            obj_mosaic_latch: true,
            bg_mosaic_line: 0,
            obj_mosaic_line: 0,
            blend_cnt: 0,
            blend_alpha: 0,
            eva: 16,
            evb: 0,
            evy: 0,
            bg_obj_line: [0; 512],
            window_mask: [0; 256],
            window_mask_is_all_ff: false,
            obj_line: [0; 256],
            obj_window: [0; 256],
            obj_window_dirty: true,
            obj_prio_mask: 0,
            num_sprites: 0,
            cached_oam_gen: 0,
            active_sprites: [ActiveSprite::default(); 128],
            active_sprite_count: 0,
            line_sprite_mask: [0; 192],
            output_line: [0; 256],
        };
        g.reset();
        g
    }

    /// Resets all 2D registers and scanline buffers.
    pub fn reset(&mut self) {
        self.enabled = false;
        self.disp_cnt = 0;
        self.disp_cnt_latch = [0; 3];
        self.layer_enable = 0;
        self.obj_enable = 0;
        self.forced_blank = 0;
        self.bg_cnt = [0; 4];
        self.bg_x_pos = [0; 4];
        self.bg_y_pos = [0; 4];
        self.bg_x_ref = [0; 2];
        self.bg_y_ref = [0; 2];
        self.bg_x_ref_internal = [0; 2];
        self.bg_y_ref_internal = [0; 2];
        self.bg_x_ref_reload = [0; 2];
        self.bg_y_ref_reload = [0; 2];
        self.bg_rot_a = [0; 2];
        self.bg_rot_b = [0; 2];
        self.bg_rot_c = [0; 2];
        self.bg_rot_d = [0; 2];
        self.win0_coords = [0; 4];
        self.win1_coords = [0; 4];
        self.win_cnt = [0; 4];
        self.win0_active = 0;
        self.win1_active = 0;
        self.bg_mosaic_size = [0; 2];
        self.obj_mosaic_size = [0; 2];
        self.bg_mosaic_y = 0;
        self.bg_mosaic_y_max = 0;
        self.obj_mosaic_y = 0;
        self.bg_mosaic_latch = true;
        self.obj_mosaic_latch = true;
        self.bg_mosaic_line = 0;
        self.obj_mosaic_line = 0;
        self.blend_cnt = 0;
        self.blend_alpha = 0;
        self.eva = 16;
        self.evb = 0;
        self.evy = 0;
        self.bg_obj_line = [0; 512];
        self.window_mask = [0; 256];
        self.window_mask_is_all_ff = false;
        self.obj_line = [0; 256];
        self.obj_window = [0; 256];
        self.obj_window_dirty = true;
        self.obj_prio_mask = 0;
        self.num_sprites = 0;
        self.cached_oam_gen = 0;
        self.active_sprite_count = 0;
        self.line_sprite_mask.fill(0);
        self.output_line = [0; 256];
    }

    /// Enables or disables this 2D engine (`POWCNT1` bit 1 or bit 9).
    pub fn set_enabled(&mut self, enable: bool) {
        self.enabled = enable;
    }

    // ---- Register I/O ----

    /// Reads an 8-bit 2D register.
    #[must_use]
    pub fn read8(&self, addr: u32) -> u8 {
        match addr & 0xFFF {
            0x000 => (self.disp_cnt & 0xFF) as u8,
            0x001 => ((self.disp_cnt >> 8) & 0xFF) as u8,
            0x002 => ((self.disp_cnt >> 16) & 0xFF) as u8,
            0x003 => (self.disp_cnt >> 24) as u8,
            0x008 => (self.bg_cnt[0] & 0xFF) as u8,
            0x009 => (self.bg_cnt[0] >> 8) as u8,
            0x00A => (self.bg_cnt[1] & 0xFF) as u8,
            0x00B => (self.bg_cnt[1] >> 8) as u8,
            0x00C => (self.bg_cnt[2] & 0xFF) as u8,
            0x00D => (self.bg_cnt[2] >> 8) as u8,
            0x00E => (self.bg_cnt[3] & 0xFF) as u8,
            0x00F => (self.bg_cnt[3] >> 8) as u8,
            0x048 => self.win_cnt[0],
            0x049 => self.win_cnt[1],
            0x04A => self.win_cnt[2],
            0x04B => self.win_cnt[3],
            0x050 => (self.blend_cnt & 0xFF) as u8,
            0x051 => (self.blend_cnt >> 8) as u8,
            0x052 => (self.blend_alpha & 0xFF) as u8,
            0x053 => (self.blend_alpha >> 8) as u8,
            _ => 0,
        }
    }

    /// Reads a 16-bit 2D register.
    #[must_use]
    pub fn read16(&self, addr: u32) -> u16 {
        match addr & 0xFFF {
            0x000 => (self.disp_cnt & 0xFFFF) as u16,
            0x002 => (self.disp_cnt >> 16) as u16,
            0x008 => self.bg_cnt[0],
            0x00A => self.bg_cnt[1],
            0x00C => self.bg_cnt[2],
            0x00E => self.bg_cnt[3],
            0x048 => u16::from(self.win_cnt[0]) | (u16::from(self.win_cnt[1]) << 8),
            0x04A => u16::from(self.win_cnt[2]) | (u16::from(self.win_cnt[3]) << 8),
            0x050 => self.blend_cnt,
            0x052 => self.blend_alpha,
            _ => 0,
        }
    }

    /// Reads a 32-bit 2D register.
    #[must_use]
    pub fn read32(&self, addr: u32) -> u32 {
        if (addr & 0xFFF) == 0x000 {
            return self.disp_cnt;
        }
        u32::from(self.read16(addr)) | (u32::from(self.read16(addr + 2)) << 16)
    }

    /// Writes an 8-bit 2D register.
    pub fn write8(&mut self, addr: u32, val: u8) {
        let reg = addr & 0xFFF;
        match reg {
            0x000 => {
                self.disp_cnt = (self.disp_cnt & 0xFFFF_FF00) | u32::from(val);
                if self.num != 0 {
                    self.disp_cnt &= 0xC0B1_FFF7;
                }
                return;
            }
            0x001 => {
                self.disp_cnt = (self.disp_cnt & 0xFFFF_00FF) | (u32::from(val) << 8);
                if self.num != 0 {
                    self.disp_cnt &= 0xC0B1_FFF7;
                }
                return;
            }
            0x002 => {
                self.disp_cnt = (self.disp_cnt & 0xFF00_FFFF) | (u32::from(val) << 16);
                if self.num != 0 {
                    self.disp_cnt &= 0xC0B1_FFF7;
                }
                return;
            }
            0x003 => {
                self.disp_cnt = (self.disp_cnt & 0x00FF_FFFF) | (u32::from(val) << 24);
                if self.num != 0 {
                    self.disp_cnt &= 0xC0B1_FFF7;
                }
                return;
            }
            _ => {}
        }

        if !self.enabled {
            return;
        }

        let v16 = u16::from(val);
        match reg {
            0x008 => self.bg_cnt[0] = (self.bg_cnt[0] & 0xFF00) | v16,
            0x009 => self.bg_cnt[0] = (self.bg_cnt[0] & 0x00FF) | (v16 << 8),
            0x00A => self.bg_cnt[1] = (self.bg_cnt[1] & 0xFF00) | v16,
            0x00B => self.bg_cnt[1] = (self.bg_cnt[1] & 0x00FF) | (v16 << 8),
            0x00C => self.bg_cnt[2] = (self.bg_cnt[2] & 0xFF00) | v16,
            0x00D => self.bg_cnt[2] = (self.bg_cnt[2] & 0x00FF) | (v16 << 8),
            0x00E => self.bg_cnt[3] = (self.bg_cnt[3] & 0xFF00) | v16,
            0x00F => self.bg_cnt[3] = (self.bg_cnt[3] & 0x00FF) | (v16 << 8),
            0x010 => self.bg_x_pos[0] = (self.bg_x_pos[0] & 0xFF00) | v16,
            0x011 => self.bg_x_pos[0] = (self.bg_x_pos[0] & 0x00FF) | (v16 << 8),
            0x012 => self.bg_y_pos[0] = (self.bg_y_pos[0] & 0xFF00) | v16,
            0x013 => self.bg_y_pos[0] = (self.bg_y_pos[0] & 0x00FF) | (v16 << 8),
            0x014 => self.bg_x_pos[1] = (self.bg_x_pos[1] & 0xFF00) | v16,
            0x015 => self.bg_x_pos[1] = (self.bg_x_pos[1] & 0x00FF) | (v16 << 8),
            0x016 => self.bg_y_pos[1] = (self.bg_y_pos[1] & 0xFF00) | v16,
            0x017 => self.bg_y_pos[1] = (self.bg_y_pos[1] & 0x00FF) | (v16 << 8),
            0x018 => self.bg_x_pos[2] = (self.bg_x_pos[2] & 0xFF00) | v16,
            0x019 => self.bg_x_pos[2] = (self.bg_x_pos[2] & 0x00FF) | (v16 << 8),
            0x01A => self.bg_y_pos[2] = (self.bg_y_pos[2] & 0xFF00) | v16,
            0x01B => self.bg_y_pos[2] = (self.bg_y_pos[2] & 0x00FF) | (v16 << 8),
            0x01C => self.bg_x_pos[3] = (self.bg_x_pos[3] & 0xFF00) | v16,
            0x01D => self.bg_x_pos[3] = (self.bg_x_pos[3] & 0x00FF) | (v16 << 8),
            0x01E => self.bg_y_pos[3] = (self.bg_y_pos[3] & 0xFF00) | v16,
            0x01F => self.bg_y_pos[3] = (self.bg_y_pos[3] & 0x00FF) | (v16 << 8),
            0x040 => self.win0_coords[1] = val,
            0x041 => self.win0_coords[0] = val,
            0x042 => self.win1_coords[1] = val,
            0x043 => self.win1_coords[0] = val,
            0x044 => self.win0_coords[3] = val,
            0x045 => self.win0_coords[2] = val,
            0x046 => self.win1_coords[3] = val,
            0x047 => self.win1_coords[2] = val,
            0x048 => self.win_cnt[0] = val,
            0x049 => self.win_cnt[1] = val,
            0x04A => self.win_cnt[2] = val,
            0x04B => self.win_cnt[3] = val,
            0x04C => {
                self.bg_mosaic_size[0] = val & 0xF;
                self.bg_mosaic_size[1] = val >> 4;
            }
            0x04D => {
                self.obj_mosaic_size[0] = val & 0xF;
                self.obj_mosaic_size[1] = val >> 4;
            }
            0x050 => self.blend_cnt = (self.blend_cnt & 0x3F00) | v16,
            0x051 => self.blend_cnt = (self.blend_cnt & 0x00FF) | ((v16 & 0x3F) << 8),
            0x052 => {
                self.blend_alpha = (self.blend_alpha & 0x1F00) | (v16 & 0x1F);
                self.eva = (val & 0x1F).min(16);
            }
            0x053 => {
                self.blend_alpha = (self.blend_alpha & 0x001F) | ((v16 & 0x1F) << 8);
                self.evb = (val & 0x1F).min(16);
            }
            0x054 => {
                self.evy = (val & 0x1F).min(16);
            }
            _ => {}
        }
    }

    /// Writes a 16-bit 2D register.
    pub fn write16(&mut self, addr: u32, val: u16) {
        let reg = addr & 0xFFF;
        match reg {
            0x000 => {
                self.disp_cnt = (self.disp_cnt & 0xFFFF_0000) | u32::from(val);
                if self.num != 0 {
                    self.disp_cnt &= 0xC0B1_FFF7;
                }
                return;
            }
            0x002 => {
                self.disp_cnt = (self.disp_cnt & 0x0000_FFFF) | (u32::from(val) << 16);
                if self.num != 0 {
                    self.disp_cnt &= 0xC0B1_FFF7;
                }
                return;
            }
            _ => {}
        }

        if !self.enabled {
            return;
        }

        match reg {
            0x008 => self.bg_cnt[0] = val,
            0x00A => self.bg_cnt[1] = val,
            0x00C => self.bg_cnt[2] = val,
            0x00E => self.bg_cnt[3] = val,
            0x010 => self.bg_x_pos[0] = val,
            0x012 => self.bg_y_pos[0] = val,
            0x014 => self.bg_x_pos[1] = val,
            0x016 => self.bg_y_pos[1] = val,
            0x018 => self.bg_x_pos[2] = val,
            0x01A => self.bg_y_pos[2] = val,
            0x01C => self.bg_x_pos[3] = val,
            0x01E => self.bg_y_pos[3] = val,
            0x020 => self.bg_rot_a[0] = val as i16,
            0x022 => self.bg_rot_b[0] = val as i16,
            0x024 => self.bg_rot_c[0] = val as i16,
            0x026 => self.bg_rot_d[0] = val as i16,
            0x028 => {
                self.bg_x_ref[0] = (self.bg_x_ref[0] & !0xFFFF) | i32::from(val);
                self.bg_x_ref_reload[0] = self.bg_x_ref[0];
            }
            0x02A => {
                let hi = if (val & 0x0800) != 0 { val | 0xF000 } else { val };
                self.bg_x_ref[0] = (self.bg_x_ref[0] & 0xFFFF) | (i32::from(hi as i16) << 16);
                self.bg_x_ref_reload[0] = self.bg_x_ref[0];
            }
            0x02C => {
                self.bg_y_ref[0] = (self.bg_y_ref[0] & !0xFFFF) | i32::from(val);
                self.bg_y_ref_reload[0] = self.bg_y_ref[0];
            }
            0x02E => {
                let hi = if (val & 0x0800) != 0 { val | 0xF000 } else { val };
                self.bg_y_ref[0] = (self.bg_y_ref[0] & 0xFFFF) | (i32::from(hi as i16) << 16);
                self.bg_y_ref_reload[0] = self.bg_y_ref[0];
            }
            0x030 => self.bg_rot_a[1] = val as i16,
            0x032 => self.bg_rot_b[1] = val as i16,
            0x034 => self.bg_rot_c[1] = val as i16,
            0x036 => self.bg_rot_d[1] = val as i16,
            0x038 => {
                self.bg_x_ref[1] = (self.bg_x_ref[1] & !0xFFFF) | i32::from(val);
                self.bg_x_ref_reload[1] = self.bg_x_ref[1];
            }
            0x03A => {
                let hi = if (val & 0x0800) != 0 { val | 0xF000 } else { val };
                self.bg_x_ref[1] = (self.bg_x_ref[1] & 0xFFFF) | (i32::from(hi as i16) << 16);
                self.bg_x_ref_reload[1] = self.bg_x_ref[1];
            }
            0x03C => {
                self.bg_y_ref[1] = (self.bg_y_ref[1] & !0xFFFF) | i32::from(val);
                self.bg_y_ref_reload[1] = self.bg_y_ref[1];
            }
            0x03E => {
                let hi = if (val & 0x0800) != 0 { val | 0xF000 } else { val };
                self.bg_y_ref[1] = (self.bg_y_ref[1] & 0xFFFF) | (i32::from(hi as i16) << 16);
                self.bg_y_ref_reload[1] = self.bg_y_ref[1];
            }
            0x040 => {
                self.win0_coords[1] = (val & 0xFF) as u8;
                self.win0_coords[0] = (val >> 8) as u8;
            }
            0x042 => {
                self.win1_coords[1] = (val & 0xFF) as u8;
                self.win1_coords[0] = (val >> 8) as u8;
            }
            0x044 => {
                self.win0_coords[3] = (val & 0xFF) as u8;
                self.win0_coords[2] = (val >> 8) as u8;
            }
            0x046 => {
                self.win1_coords[3] = (val & 0xFF) as u8;
                self.win1_coords[2] = (val >> 8) as u8;
            }
            0x048 => {
                self.win_cnt[0] = (val & 0xFF) as u8;
                self.win_cnt[1] = (val >> 8) as u8;
            }
            0x04A => {
                self.win_cnt[2] = (val & 0xFF) as u8;
                self.win_cnt[3] = (val >> 8) as u8;
            }
            0x04C => {
                self.bg_mosaic_size[0] = (val & 0xF) as u8;
                self.bg_mosaic_size[1] = ((val >> 4) & 0xF) as u8;
                self.obj_mosaic_size[0] = ((val >> 8) & 0xF) as u8;
                self.obj_mosaic_size[1] = (val >> 12) as u8;
            }
            0x050 => self.blend_cnt = val & 0x3FFF,
            0x052 => {
                self.blend_alpha = val & 0x1F1F;
                self.eva = ((val & 0x1F) as u8).min(16);
                self.evb = (((val >> 8) & 0x1F) as u8).min(16);
            }
            0x054 => {
                self.evy = ((val & 0x1F) as u8).min(16);
            }
            _ => {}
        }
    }

    /// Writes a 32-bit 2D register.
    pub fn write32(&mut self, addr: u32, val: u32) {
        let reg = addr & 0xFFF;
        if reg == 0x000 {
            self.disp_cnt = val;
            if self.num != 0 {
                self.disp_cnt &= 0xC0B1_FFF7;
            }
            return;
        }
        if !self.enabled {
            self.write16(addr, (val & 0xFFFF) as u16);
            self.write16(addr + 2, (val >> 16) as u16);
            return;
        }
        let sign_ext = |v: u32| -> i32 { ((v << 4) as i32) >> 4 };
        match reg {
            0x028 => {
                self.bg_x_ref[0] = sign_ext(val);
                self.bg_x_ref_reload[0] = self.bg_x_ref[0];
                return;
            }
            0x02C => {
                self.bg_y_ref[0] = sign_ext(val);
                self.bg_y_ref_reload[0] = self.bg_y_ref[0];
                return;
            }
            0x038 => {
                self.bg_x_ref[1] = sign_ext(val);
                self.bg_x_ref_reload[1] = self.bg_x_ref[1];
                return;
            }
            0x03C => {
                self.bg_y_ref[1] = sign_ext(val);
                self.bg_y_ref_reload[1] = self.bg_y_ref[1];
                return;
            }
            _ => {}
        }
        self.write16(addr, (val & 0xFFFF) as u16);
        self.write16(addr + 2, (val >> 16) as u16);
    }

    // ---- Scanline latch / mosaic / window helpers ----

    /// Updates delayed `DISPCNT` latches, affine internal coords, and OBJ mosaic before drawing.
    pub fn update_registers_pre_draw(&mut self, vcount: u16, reset: bool) {
        if !self.enabled {
            return;
        }
        self.disp_cnt_latch[2] = self.disp_cnt_latch[1];
        self.disp_cnt_latch[1] = self.disp_cnt_latch[0];
        self.disp_cnt_latch[0] = self.disp_cnt;
        self.layer_enable = (((self.disp_cnt_latch[2] & self.disp_cnt) >> 8) & 0x1F) as u8;
        self.obj_enable = (((self.disp_cnt_latch[1] & self.disp_cnt) >> 12) & 0x1) as u8;
        self.forced_blank = (((self.disp_cnt_latch[2] | self.disp_cnt) >> 7) & 0x1) as u8;

        if self.bg_mosaic_latch {
            self.bg_mosaic_line = u32::from(vcount);
        }

        for i in 0..2 {
            if (self.bg_cnt[2 + i] & (1 << 6)) == 0 || self.bg_mosaic_latch {
                self.bg_x_ref_internal[i] = self.bg_x_ref[i];
                self.bg_y_ref_internal[i] = self.bg_y_ref[i];
            }
        }

        if (self.disp_cnt & (1 << 12)) != 0 {
            if reset || self.obj_mosaic_y == self.obj_mosaic_size[1] {
                self.obj_mosaic_y = 0;
                self.obj_mosaic_latch = true;
            } else {
                self.obj_mosaic_y = (self.obj_mosaic_y + 1) & 0xF;
                self.obj_mosaic_latch = false;
            }
        }

        if self.obj_mosaic_latch {
            self.obj_mosaic_line = if reset { 0 } else { u32::from(vcount) + 1 };
        }
    }

    /// Updates BG mosaic counter and affine reference increments after drawing a scanline.
    pub fn update_registers_post_draw(&mut self, reset: bool) {
        if !self.enabled {
            return;
        }
        if reset || self.bg_mosaic_y == self.bg_mosaic_y_max {
            self.bg_mosaic_y_max = self.bg_mosaic_size[1];
            self.bg_mosaic_y = 0;
            self.bg_mosaic_latch = true;
        } else {
            self.bg_mosaic_y = (self.bg_mosaic_y + 1) & 0xF;
            self.bg_mosaic_latch = false;
        }

        for i in 0..2 {
            if (self.layer_enable & (4 << i)) == 0 {
                continue;
            }
            if reset {
                self.bg_x_ref[i] = self.bg_x_ref_reload[i];
                self.bg_y_ref[i] = self.bg_y_ref_reload[i];
            } else {
                self.bg_x_ref[i] = self.bg_x_ref[i].wrapping_add(i32::from(self.bg_rot_b[i]));
                self.bg_y_ref[i] = self.bg_y_ref[i].wrapping_add(i32::from(self.bg_rot_d[i]));
            }
        }
    }

    /// Updates Window 0/1 vertical edge latches at the start of `line`.
    pub fn update_windows(&mut self, line: u16) {
        if !self.enabled {
            return;
        }
        let y = (line & 0xFF) as u8;
        if y == self.win0_coords[3] {
            self.win0_active &= !0x1;
        } else if y == self.win0_coords[2] {
            self.win0_active |= 0x1;
        }
        if y == self.win1_coords[3] {
            self.win1_active &= !0x1;
        } else if y == self.win1_coords[2] {
            self.win1_active |= 0x1;
        }
    }

    #[inline]
    fn apply_window_span(mask: &mut [u8; 256], active: &mut u8, x1: usize, x2: usize, cnt: u8) {
        let y_on = (*active & 1) != 0;
        if x1 == x2 {
            if y_on && (*active & 2) != 0 {
                mask[..x2].fill(cnt);
            }
            *active &= !2;
        } else if x1 < x2 {
            if y_on {
                if (*active & 2) != 0 {
                    mask[..x1].fill(cnt);
                }
                mask[x1..x2].fill(cnt);
            }
            *active &= !2;
        } else {
            if y_on {
                if (*active & 2) != 0 {
                    mask[..x2].fill(cnt);
                }
                mask[x1..256].fill(cnt);
            }
            *active |= 2;
        }
    }

    fn calculate_window_mask(&mut self) {
        self.window_mask.fill(self.win_cnt[2]);
        if (self.disp_cnt & (1 << 15)) != 0 {
            let cnt = self.win_cnt[3];
            for (m, &w) in self.window_mask.iter_mut().zip(self.obj_window.iter()) {
                if w != 0 {
                    *m = cnt;
                }
            }
        }
        if (self.disp_cnt & (1 << 14)) != 0 {
            let x1 = usize::from(self.win1_coords[0]);
            let x2 = usize::from(self.win1_coords[1]);
            Self::apply_window_span(
                &mut self.window_mask,
                &mut self.win1_active,
                x1,
                x2,
                self.win_cnt[1],
            );
        }
        if (self.disp_cnt & (1 << 13)) != 0 {
            let x1 = usize::from(self.win0_coords[0]);
            let x2 = usize::from(self.win0_coords[1]);
            Self::apply_window_span(
                &mut self.window_mask,
                &mut self.win0_active,
                x1,
                x2,
                self.win_cnt[0],
            );
        }
    }

    // ---- Software 2D scanline renderer ----

    #[inline(always)]
    fn draw_pixel(&mut self, i: usize, color: u16, flag: u32) {
        self.bg_obj_line[i + 256] = self.bg_obj_line[i];
        self.bg_obj_line[i] = rgb15_to_18(color) | flag;
    }

    #[inline(always)]
    fn draw_pixel_rgb18(&mut self, i: usize, color18: u32, flag: u32) {
        self.bg_obj_line[i + 256] = self.bg_obj_line[i];
        self.bg_obj_line[i] = color18 | flag;
    }

    #[inline(always)]
    fn target2_bit(val2: u32) -> u32 {
        let flag2 = val2 >> 24;
        if (flag2 & 0x80) != 0 {
            0x1000
        } else if (flag2 & 0x40) != 0 {
            0x0100
        } else {
            flag2 << 8
        }
    }

    #[inline]
    fn color_composite(&self, i: usize, val1: u32, val2: u32) -> u32 {
        let mut coloreffect = 0u32;
        let mut eva = 0u32;
        let mut evb = 0u32;

        let mut flag1 = val1 >> 24;
        let blend_cnt = u32::from(self.blend_cnt);
        let target2 = Self::target2_bit(val2);

        if (flag1 & 0x80) != 0 && (blend_cnt & target2) != 0 {
            coloreffect = 1;
            if (flag1 & 0x40) != 0 {
                eva = flag1 & 0x1F;
                evb = 16 - eva;
            } else {
                eva = u32::from(self.eva);
                evb = u32::from(self.evb);
            }
        } else if (flag1 & 0x40) != 0 && (blend_cnt & target2) != 0 {
            coloreffect = 4;
        } else {
            if (flag1 & 0x80) != 0 {
                flag1 = 0x10;
            } else if (flag1 & 0x40) != 0 {
                flag1 = 0x01;
            }
            if (blend_cnt & flag1) != 0 && (self.window_mask[i] & 0x20) != 0 {
                coloreffect = (blend_cnt >> 6) & 0x3;
                if coloreffect == 1 {
                    if (blend_cnt & target2) != 0 {
                        eva = u32::from(self.eva);
                        evb = u32::from(self.evb);
                    } else {
                        coloreffect = 0;
                    }
                }
            }
        }

        match coloreffect {
            0 => val1,
            1 => color_blend4(val1, val2, eva, evb),
            2 => color_brightness_up(val1, u32::from(self.evy), 0x8),
            3 => color_brightness_down(val1, u32::from(self.evy), 0x7),
            4 => color_blend5(val1, val2),
            _ => val1,
        }
    }

    fn composite_scanline(&mut self) {
        let blend_cnt = u32::from(self.blend_cnt);
        let effect = (blend_cnt >> 6) & 0x3;
        let has_target2 = (blend_cnt & 0x3F00) != 0;

        if !has_target2 && (effect == 0 || effect == 1 || (blend_cnt & 0x003F) == 0) {
            self.output_line.copy_from_slice(&self.bg_obj_line[..256]);
            return;
        }

        let top = &self.bg_obj_line[..256];
        let bot = &self.bg_obj_line[256..512];

        if effect == 0 {
            let eva_reg = u32::from(self.eva);
            let evb_reg = u32::from(self.evb);
            for i in 0..256 {
                let val1 = top[i];
                if (val1 & 0xC000_0000) == 0 || (val1 & 0xDF00_0000) == 0x5F00_0000 {
                    self.output_line[i] = val1;
                } else {
                    let val2 = bot[i];
                    let target2 = Self::target2_bit(val2);
                    if (blend_cnt & target2) == 0 {
                        self.output_line[i] = val1;
                    } else if (val1 & 0x8000_0000) != 0 {
                        let (eva, evb) = if (val1 & 0x4000_0000) != 0 {
                            let a = (val1 >> 24) & 0x1F;
                            (a, 16 - a)
                        } else {
                            (eva_reg, evb_reg)
                        };
                        self.output_line[i] = color_blend4(val1, val2, eva, evb);
                    } else {
                        self.output_line[i] = color_blend5(val1, val2);
                    }
                }
            }
            return;
        }

        if effect == 1 {
            let eva_reg = u32::from(self.eva);
            let evb_reg = u32::from(self.evb);
            let no_window = (self.disp_cnt & 0xE000) == 0;
            for i in 0..256 {
                let val1 = top[i];
                let val2 = bot[i];
                let target2 = Self::target2_bit(val2);
                if (blend_cnt & target2) == 0 {
                    self.output_line[i] = val1;
                } else if (val1 & 0x8000_0000) != 0 {
                    let (eva, evb) = if (val1 & 0x4000_0000) != 0 {
                        let a = (val1 >> 24) & 0x1F;
                        (a, 16 - a)
                    } else {
                        (eva_reg, evb_reg)
                    };
                    self.output_line[i] = color_blend4(val1, val2, eva, evb);
                } else if (val1 & 0x4000_0000) != 0 {
                    self.output_line[i] = color_blend5(val1, val2);
                } else if (blend_cnt & (val1 >> 24)) != 0
                    && (no_window || (self.window_mask[i] & 0x20) != 0)
                {
                    self.output_line[i] = color_blend4(val1, val2, eva_reg, evb_reg);
                } else {
                    self.output_line[i] = val1;
                }
            }
            return;
        }

        let evy = u32::from(self.evy);
        let no_window = (self.disp_cnt & 0xE000) == 0;
        let is_up = effect == 2;
        if !has_target2 {
            if no_window && (blend_cnt & 0x3F) == 0x3F {
                if is_up {
                    for (dst, &val1) in self.output_line.iter_mut().zip(top.iter()) {
                        *dst = color_brightness_up(val1, evy, 0x8);
                    }
                } else {
                    for (dst, &val1) in self.output_line.iter_mut().zip(top.iter()) {
                        *dst = color_brightness_down(val1, evy, 0x7);
                    }
                }
                return;
            }
            for i in 0..256 {
                let val1 = top[i];
                let flag1 = if (val1 & 0x8000_0000) != 0 {
                    0x10
                } else if (val1 & 0x4000_0000) != 0 {
                    0x01
                } else {
                    val1 >> 24
                };
                if (blend_cnt & flag1) != 0 && (no_window || (self.window_mask[i] & 0x20) != 0) {
                    self.output_line[i] = if is_up {
                        color_brightness_up(val1, evy, 0x8)
                    } else {
                        color_brightness_down(val1, evy, 0x7)
                    };
                } else {
                    self.output_line[i] = val1;
                }
            }
            return;
        }

        for i in 0..256 {
            self.output_line[i] = self.color_composite(i, top[i], bot[i]);
        }
    }

    /// Renders one scanline of BG + OBJ layers into `self.output_line`.
    pub fn draw_scanline(&mut self, line: u32, vram: &mut Vram, line_3d: Option<&[u32; 256]>) {
        if !self.enabled {
            let fill = if self.num == 0 { 0xFF00_0000 } else { 0xFF3F_3F3F };
            self.output_line.fill(fill);
            return;
        }
        if self.forced_blank != 0 {
            self.output_line.fill(0xFF3F_3F3F);
            return;
        }

        if self.num == 0 {
            vram.make_engine_a_bg_coherent();
        } else {
            vram.make_engine_b_bg_coherent();
        }

        let backdrop = vram.palette_rgb18[if self.num != 0 { 0x200 } else { 0 }] | 0x2000_0000;
        self.bg_obj_line[..256].fill(backdrop);
        self.bg_obj_line[256..512].fill(0);

        if (self.disp_cnt & 0xE000) != 0 {
            self.calculate_window_mask();
            self.window_mask_is_all_ff = false;
        } else if !self.window_mask_is_all_ff {
            self.window_mask.fill(0xFF);
            self.window_mask_is_all_ff = true;
        }

        if self.obj_prio_mask != 0 {
            self.apply_sprite_mosaic_x();
        }

        let mode = self.disp_cnt & 0x7;
        match mode {
            0..=5 => self.draw_bg_mode(mode, line, vram, line_3d),
            6 => self.draw_bg_mode6(line, vram, line_3d),
            _ => self.draw_bg_mode7(line, vram, line_3d),
        }

        self.composite_scanline();
    }

    /// Renders one Engine A scanline for hardware GPU compositing, splitting the output into:
    /// - `no3d_out`: 18-bit RGB shown wherever 3D is transparent or occluded,
    /// - `info_out`: packed `RGB18 | mode/flags` telling the GPU compositor how to blend
    ///   upscaled 3D between 2D layers behind and in front of BG0.
    pub fn draw_scanline_hw(
        &mut self,
        line: u32,
        vram: &mut Vram,
        no3d_out: &mut [u32; 256],
        info_out: &mut [u32; 256],
    ) {
        if !self.enabled {
            let fill = if self.num == 0 { 0 } else { 0x003F_3F3F };
            no3d_out.fill(fill);
            info_out.fill(INFO_MODE_NONE);
            self.output_line.fill(if self.num == 0 { 0xFF00_0000 } else { 0xFF3F_3F3F });
            return;
        }
        if self.forced_blank != 0 {
            no3d_out.fill(0x003F_3F3F);
            info_out.fill(INFO_MODE_NONE);
            self.output_line.fill(0xFF3F_3F3F);
            return;
        }

        if self.num == 0 {
            vram.make_engine_a_bg_coherent();
        } else {
            vram.make_engine_b_bg_coherent();
        }

        let backdrop = vram.palette_rgb18[if self.num != 0 { 0x200 } else { 0 }] | 0x2000_0000;
        self.bg_obj_line[..256].fill(backdrop);
        self.bg_obj_line[256..512].fill(0);

        if (self.disp_cnt & 0xE000) != 0 {
            self.calculate_window_mask();
            self.window_mask_is_all_ff = false;
        } else if !self.window_mask_is_all_ff {
            self.window_mask.fill(0xFF);
            self.window_mask_is_all_ff = true;
        }

        if self.obj_prio_mask != 0 {
            self.apply_sprite_mosaic_x();
        }

        let mut saved_top = [0u32; 256];
        let mut saved_bot = [0u32; 256];
        let bg0_3d_drawn =
            self.draw_bgs_with_3d_sentinel(line, vram, &mut saved_top, &mut saved_bot);

        if !bg0_3d_drawn {
            self.composite_scanline();
            for i in 0..256 {
                no3d_out[i] = self.output_line[i] & 0x003F_3F3F;
            }
            info_out.fill(INFO_MODE_NONE);
            return;
        }

        let blend_cnt = u32::from(self.blend_cnt);
        let effect = (blend_cnt >> 6) & 0x3;
        let has_target2 = (blend_cnt & 0x3F00) != 0;
        let target2_is_bg0 = (blend_cnt & 0x0100) != 0;

        if !has_target2 && (effect == 0 || effect == 1 || (blend_cnt & 0x003F) == 0) {
            // Fast path: no blending or brightness effect enabled on any layer.
            let top = &self.bg_obj_line[..256];
            let bot = &self.bg_obj_line[256..512];
            for i in 0..256 {
                let t = top[i];
                if t == SENTINEL_3D {
                    no3d_out[i] = saved_top[i] & 0x003F_3F3F;
                    info_out[i] = (bot[i] & 0x003F_3F3F) | (INFO_MODE_3D_OVER_2D << 24);
                } else {
                    no3d_out[i] = t & 0x003F_3F3F;
                    info_out[i] = INFO_MODE_NONE;
                }
            }
            return;
        }

        for i in 0..256 {
            let t = self.bg_obj_line[i];
            let b = self.bg_obj_line[i + 256];
            if t == SENTINEL_3D {
                // Case 0: 0 layers above BG0. When 3D is visible, val1 = 3D, val2 = b (= saved_top[i]).
                let pure = self.color_composite(i, saved_top[i], saved_bot[i]) & 0x003F_3F3F;
                no3d_out[i] = pure;
                let target2 = Self::target2_bit(b);
                let can_blend = (blend_cnt & target2) != 0;
                let can_bright = !can_blend
                    && (blend_cnt & 0x01) != 0
                    && (self.window_mask[i] & 0x20) != 0
                    && (effect == 2 || effect == 3);
                let mut flags = INFO_MODE_3D_OVER_2D << 24;
                if can_blend {
                    flags |= INFO_FLAG_BLEND_3D;
                } else if can_bright {
                    flags |= INFO_FLAG_BRIGHT_3D;
                }
                info_out[i] = (b & 0x003F_3F3F) | flags;
            } else if b == SENTINEL_3D {
                // Case 1: exactly 1 layer `t` above BG0. When 3D is visible, val1 = t, val2 = 3D.
                let pure = self.color_composite(i, t, saved_top[i]) & 0x003F_3F3F;
                no3d_out[i] = pure;
                let flag1 = t >> 24;
                if (flag1 & 0x80) != 0 && target2_is_bg0 {
                    if (flag1 & 0x40) != 0 {
                        let a = flag1 & 0x1F;
                        info_out[i] =
                            (t & 0x003F_3F3F) | (INFO_MODE_OBJ_ALPHA_3D << 24) | (a << 26);
                    } else {
                        info_out[i] = (t & 0x003F_3F3F) | (INFO_MODE_2D_BLEND_3D << 24);
                    }
                } else {
                    let norm_flag1 = if (flag1 & 0x80) != 0 { 0x10 } else { flag1 };
                    if effect == 1
                        && target2_is_bg0
                        && (blend_cnt & norm_flag1) != 0
                        && (self.window_mask[i] & 0x20) != 0
                    {
                        info_out[i] = (t & 0x003F_3F3F) | (INFO_MODE_2D_BLEND_3D << 24);
                    } else {
                        // `t` does not blend with 3D; check if blocking `saved_top[i]` changes its color.
                        let opaque_over_3d = self.color_composite(i, t, SENTINEL_3D) & 0x003F_3F3F;
                        if opaque_over_3d == pure {
                            info_out[i] = INFO_MODE_NONE;
                        } else {
                            // Encode constant color via OBJ_ALPHA with eva=16, evb=0.
                            info_out[i] =
                                opaque_over_3d | (INFO_MODE_OBJ_ALPHA_3D << 24) | (16u32 << 26);
                        }
                    }
                }
            } else {
                // Case 2: >=2 layers above BG0 or BG0 window-masked out; 3D is never visible.
                let pure = self.color_composite(i, t, b) & 0x003F_3F3F;
                no3d_out[i] = pure;
                info_out[i] = INFO_MODE_NONE;
            }
        }
    }

    /// Renders one Engine B scanline for hardware GPU compositing, returning
    /// `Some((vram_bank, byte_offset))` and tagging un-occluded pixels with
    /// [`ENGINE_B_CAPTURE_BIT`] when Engine B displays a 1:1 direct-color bitmap
    /// backed cleanly by a VRAM capture bank (A..D).
    pub fn draw_scanline_b_hw(
        &mut self,
        line: u32,
        vram: &mut Vram,
        out: &mut [u32; 256],
    ) -> Option<(u8, u32)> {
        // Check before draw_scanline advances affine internal reference counters.
        let cap_bg = self.detect_engine_b_capture_bg(line, vram);
        self.draw_scanline(line, vram, None);

        if !self.enabled || self.forced_blank != 0 {
            for i in 0..256 {
                out[i] = self.output_line[i] & 0x003F_3F3F;
            }
            return None;
        }

        if let Some((bgnum, bank, offset)) = cap_bg {
            let bg_flag = 1u32 << bgnum;
            let blend_cnt = u32::from(self.blend_cnt);
            let effect = (blend_cnt >> 6) & 0x3;
            let bg_is_target1 = effect != 0 && (blend_cnt & bg_flag) != 0;
            for i in 0..256 {
                let mut px = self.output_line[i] & 0x003F_3F3F;
                let top_flag = self.bg_obj_line[i] >> 24;
                let affected = bg_is_target1 && (self.window_mask[i] & 0x20) != 0;
                if top_flag == bg_flag && !affected {
                    px |= ENGINE_B_CAPTURE_BIT;
                }
                out[i] = px;
            }
            Some((bank, offset))
        } else {
            for i in 0..256 {
                out[i] = self.output_line[i] & 0x003F_3F3F;
            }
            None
        }
    }

    fn detect_engine_b_capture_bg(&self, line: u32, vram: &Vram) -> Option<(usize, u8, u32)> {
        if self.num != 1 || !self.enabled || self.forced_blank != 0 {
            return None;
        }
        let mode = self.disp_cnt & 0x7;
        let candidates: &[usize] = match mode {
            3 | 4 => &[3],
            5 => &[2, 3],
            _ => return None,
        };
        for &bgnum in candidates {
            if (self.layer_enable & (1 << bgnum)) == 0 {
                continue;
            }
            let bgcnt = self.bg_cnt[bgnum];
            // Direct-color 256x256 bitmap without horizontal mosaic.
            if (bgcnt & 0x0084) != 0x0084 || ((bgcnt >> 14) & 3) != 1 {
                continue;
            }
            if (bgcnt & (1 << 6)) != 0 && self.bg_mosaic_size[0] > 0 {
                continue;
            }
            let idx = bgnum - 2;
            if self.bg_rot_a[idx] != 0x100
                || self.bg_rot_b[idx] != 0
                || self.bg_rot_c[idx] != 0
                || self.bg_rot_d[idx] != 0x100
                || self.bg_x_ref_internal[idx] != 0
                || self.bg_y_ref_internal[idx] != ((line as i32) << 8)
            {
                continue;
            }
            let tilemap_addr = usize::from(bgcnt & 0x1F00) << 6;
            if let Some(bank) = vram.engine_b_bg_capture_bank(tilemap_addr, 256 * 192 * 2) {
                return Some((bgnum, bank, (tilemap_addr & 0x1_FFFF) as u32));
            }
        }
        None
    }

    fn insert_bg0_3d_sentinel(&mut self, saved_top: &mut [u32; 256], saved_bot: &mut [u32; 256]) {
        saved_top.copy_from_slice(&self.bg_obj_line[..256]);
        saved_bot.copy_from_slice(&self.bg_obj_line[256..512]);
        let (top, bot) = self.bg_obj_line.split_at_mut(256);
        if (self.disp_cnt & 0xE000) == 0 {
            for i in 0..256 {
                bot[i] = top[i];
                top[i] = SENTINEL_3D;
            }
        } else {
            for i in 0..256 {
                if (self.window_mask[i] & 0x01) != 0 {
                    bot[i] = top[i];
                    top[i] = SENTINEL_3D;
                }
            }
        }
    }

    fn draw_bgs_with_3d_sentinel(
        &mut self,
        line: u32,
        vram: &Vram,
        saved_top: &mut [u32; 256],
        saved_bot: &mut [u32; 256],
    ) -> bool {
        let mode = self.disp_cnt & 0x7;
        let mut bg0_3d_drawn = false;
        for prio in (0u16..=3).rev() {
            match mode {
                0..=5 => {
                    if (self.bg_cnt[3] & 3) == prio && (self.layer_enable & (1 << 3)) != 0 {
                        let mos = (self.bg_cnt[3] & (1 << 6)) != 0 && self.bg_mosaic_size[0] > 0;
                        if mode >= 3 {
                            self.draw_bg_extended(3, mos, vram);
                        } else if mode >= 1 {
                            self.draw_bg_affine(3, mos, vram);
                        } else {
                            self.draw_bg_text(line, 3, mos, vram);
                        }
                    }
                    if (self.bg_cnt[2] & 3) == prio && (self.layer_enable & (1 << 2)) != 0 {
                        let mos = (self.bg_cnt[2] & (1 << 6)) != 0 && self.bg_mosaic_size[0] > 0;
                        if mode == 5 {
                            self.draw_bg_extended(2, mos, vram);
                        } else if mode == 4 || mode == 2 {
                            self.draw_bg_affine(2, mos, vram);
                        } else {
                            self.draw_bg_text(line, 2, mos, vram);
                        }
                    }
                    if (self.bg_cnt[1] & 3) == prio && (self.layer_enable & (1 << 1)) != 0 {
                        let mos = (self.bg_cnt[1] & (1 << 6)) != 0 && self.bg_mosaic_size[0] > 0;
                        self.draw_bg_text(line, 1, mos, vram);
                    }
                    if (self.bg_cnt[0] & 3) == prio && (self.layer_enable & (1 << 0)) != 0 {
                        if self.num == 0 && (self.disp_cnt & 0x8) != 0 {
                            self.insert_bg0_3d_sentinel(saved_top, saved_bot);
                            bg0_3d_drawn = true;
                        } else {
                            let mos =
                                (self.bg_cnt[0] & (1 << 6)) != 0 && self.bg_mosaic_size[0] > 0;
                            self.draw_bg_text(line, 0, mos, vram);
                        }
                    }
                }
                6 => {
                    if (self.bg_cnt[2] & 3) == prio && (self.layer_enable & (1 << 2)) != 0 {
                        let mos = (self.bg_cnt[2] & (1 << 6)) != 0 && self.bg_mosaic_size[0] > 0;
                        self.draw_bg_large(mos, vram);
                    }
                    if (self.bg_cnt[0] & 3) == prio
                        && (self.layer_enable & (1 << 0)) != 0
                        && self.num == 0
                        && (self.disp_cnt & 0x8) != 0
                    {
                        self.insert_bg0_3d_sentinel(saved_top, saved_bot);
                        bg0_3d_drawn = true;
                    }
                }
                _ => {
                    if (self.bg_cnt[1] & 3) == prio && (self.layer_enable & (1 << 1)) != 0 {
                        let mos = (self.bg_cnt[1] & (1 << 6)) != 0 && self.bg_mosaic_size[0] > 0;
                        self.draw_bg_text(line, 1, mos, vram);
                    }
                    if (self.bg_cnt[0] & 3) == prio && (self.layer_enable & (1 << 0)) != 0 {
                        if self.num == 0 && (self.disp_cnt & 0x8) != 0 {
                            self.insert_bg0_3d_sentinel(saved_top, saved_bot);
                            bg0_3d_drawn = true;
                        } else {
                            let mos =
                                (self.bg_cnt[0] & (1 << 6)) != 0 && self.bg_mosaic_size[0] > 0;
                            self.draw_bg_text(line, 0, mos, vram);
                        }
                    }
                }
            }
            if (self.layer_enable & (1 << 4)) != 0 && (self.obj_prio_mask & (1 << prio)) != 0 {
                self.interleave_sprites(u32::from(prio), vram);
            }
        }
        bg0_3d_drawn
    }

    fn draw_bg_mode(&mut self, bgmode: u32, line: u32, vram: &Vram, line_3d: Option<&[u32; 256]>) {
        for prio in (0u16..=3).rev() {
            if (self.bg_cnt[3] & 3) == prio && (self.layer_enable & (1 << 3)) != 0 {
                let mos = (self.bg_cnt[3] & (1 << 6)) != 0 && self.bg_mosaic_size[0] > 0;
                if bgmode >= 3 {
                    self.draw_bg_extended(3, mos, vram);
                } else if bgmode >= 1 {
                    self.draw_bg_affine(3, mos, vram);
                } else {
                    self.draw_bg_text(line, 3, mos, vram);
                }
            }
            if (self.bg_cnt[2] & 3) == prio && (self.layer_enable & (1 << 2)) != 0 {
                let mos = (self.bg_cnt[2] & (1 << 6)) != 0 && self.bg_mosaic_size[0] > 0;
                if bgmode == 5 {
                    self.draw_bg_extended(2, mos, vram);
                } else if bgmode == 4 || bgmode == 2 {
                    self.draw_bg_affine(2, mos, vram);
                } else {
                    self.draw_bg_text(line, 2, mos, vram);
                }
            }
            if (self.bg_cnt[1] & 3) == prio && (self.layer_enable & (1 << 1)) != 0 {
                let mos = (self.bg_cnt[1] & (1 << 6)) != 0 && self.bg_mosaic_size[0] > 0;
                self.draw_bg_text(line, 1, mos, vram);
            }
            if (self.bg_cnt[0] & 3) == prio && (self.layer_enable & (1 << 0)) != 0 {
                if self.num == 0 && (self.disp_cnt & 0x8) != 0 {
                    if let Some(l3d) = line_3d {
                        self.draw_bg_3d(l3d);
                    }
                } else {
                    let mos = (self.bg_cnt[0] & (1 << 6)) != 0 && self.bg_mosaic_size[0] > 0;
                    self.draw_bg_text(line, 0, mos, vram);
                }
            }
            if (self.layer_enable & (1 << 4)) != 0 && (self.obj_prio_mask & (1 << prio)) != 0 {
                self.interleave_sprites(u32::from(prio), vram);
            }
        }
    }

    fn draw_bg_mode6(&mut self, _line: u32, vram: &Vram, line_3d: Option<&[u32; 256]>) {
        for prio in (0u16..=3).rev() {
            if (self.bg_cnt[2] & 3) == prio && (self.layer_enable & (1 << 2)) != 0 {
                let mos = (self.bg_cnt[2] & (1 << 6)) != 0 && self.bg_mosaic_size[0] > 0;
                self.draw_bg_large(mos, vram);
            }
            if (self.bg_cnt[0] & 3) == prio
                && (self.layer_enable & (1 << 0)) != 0
                && self.num == 0
                && (self.disp_cnt & 0x8) != 0
                && let Some(l3d) = line_3d
            {
                self.draw_bg_3d(l3d);
            }
            if (self.layer_enable & (1 << 4)) != 0 && (self.obj_prio_mask & (1 << prio)) != 0 {
                self.interleave_sprites(u32::from(prio), vram);
            }
        }
    }

    fn draw_bg_mode7(&mut self, line: u32, vram: &Vram, line_3d: Option<&[u32; 256]>) {
        for prio in (0u16..=3).rev() {
            if (self.bg_cnt[1] & 3) == prio && (self.layer_enable & (1 << 1)) != 0 {
                let mos = (self.bg_cnt[1] & (1 << 6)) != 0 && self.bg_mosaic_size[0] > 0;
                self.draw_bg_text(line, 1, mos, vram);
            }
            if (self.bg_cnt[0] & 3) == prio && (self.layer_enable & (1 << 0)) != 0 {
                if self.num == 0 && (self.disp_cnt & 0x8) != 0 {
                    if let Some(l3d) = line_3d {
                        self.draw_bg_3d(l3d);
                    }
                } else {
                    let mos = (self.bg_cnt[0] & (1 << 6)) != 0 && self.bg_mosaic_size[0] > 0;
                    self.draw_bg_text(line, 0, mos, vram);
                }
            }
            if (self.layer_enable & (1 << 4)) != 0 && (self.obj_prio_mask & (1 << prio)) != 0 {
                self.interleave_sprites(u32::from(prio), vram);
            }
        }
    }

    fn draw_bg_3d(&mut self, line_3d: &[u32; 256]) {
        let (top, bot) = self.bg_obj_line.split_at_mut(256);
        if (self.disp_cnt & 0xE000) == 0 {
            for i in 0..256 {
                let c = line_3d[i];
                if (c >> 24) != 0 {
                    bot[i] = top[i];
                    top[i] = c | 0x4000_0000;
                }
            }
        } else {
            for i in 0..256 {
                let c = line_3d[i];
                if (c >> 24) != 0 && (self.window_mask[i] & 0x01) != 0 {
                    bot[i] = top[i];
                    top[i] = c | 0x4000_0000;
                }
            }
        }
    }

    #[inline]
    fn bg_vram<'a>(&self, vram: &'a Vram) -> (&'a [u8], usize) {
        if self.num == 0 { (&vram.flat_abg[..], 0x7FFFF) } else { (&vram.flat_bbg[..], 0x1FFFF) }
    }

    #[inline]
    fn obj_vram<'a>(&self, vram: &'a Vram) -> (&'a [u8], usize) {
        if self.num == 0 { (&vram.flat_aobj[..], 0x3FFFF) } else { (&vram.flat_bobj[..], 0x1FFFF) }
    }

    #[inline]
    fn bg_ext_pal_rgb18<'a>(&self, vram: &'a Vram, slot: usize, pal: usize) -> &'a [u32] {
        let base = slot * (256 * 16) + pal * 256;
        if self.num == 0 {
            &vram.flat_abg_ext_pal_rgb18[base..base + 256]
        } else {
            &vram.flat_bbg_ext_pal_rgb18[base..base + 256]
        }
    }

    fn draw_bg_text(&mut self, line: u32, bgnum: usize, mosaic: bool, vram: &Vram) {
        let bgcnt = self.bg_cnt[bgnum];
        let mut xoff = u32::from(self.bg_x_pos[bgnum]);
        let yoff = u32::from(self.bg_y_pos[bgnum]).wrapping_add(if (bgcnt & (1 << 6)) != 0 {
            self.bg_mosaic_line
        } else {
            line
        });
        let wide_x_mask = if (bgcnt & (1 << 14)) != 0 { 0x100u32 } else { 0 };
        let extpal = (self.disp_cnt & (1 << 30)) != 0;
        let extpalslot = if bgnum < 2 && (bgcnt & 0x2000) != 0 { 2 + bgnum } else { bgnum };
        let (bgvram, bgmask) = self.bg_vram(vram);
        let (tileset_addr, mut tilemap_addr, pal_base) = if self.num != 0 {
            (usize::from(bgcnt & 0x003C) << 12, usize::from(bgcnt & 0x1F00) << 3, 0x200usize)
        } else {
            (
                (((self.disp_cnt & 0x0700_0000) >> 8) as usize)
                    + (usize::from(bgcnt & 0x003C) << 12),
                (((self.disp_cnt & 0x3800_0000) >> 11) as usize)
                    + (usize::from(bgcnt & 0x1F00) << 3),
                0usize,
            )
        };

        if (bgcnt & (1 << 15)) != 0 {
            tilemap_addr += ((yoff & 0x1F8) << 3) as usize;
            if (bgcnt & (1 << 14)) != 0 {
                tilemap_addr += ((yoff & 0x100) << 3) as usize;
            }
        } else {
            tilemap_addr += ((yoff & 0xF8) << 3) as usize;
        }

        let flag = 0x0100_0000u32 << bgnum;
        let win_bit = 1u8 << bgnum;
        let no_window = (self.disp_cnt & 0xE000) == 0;

        if !mosaic {
            let ext_pal_all = if self.num == 0 {
                &vram.flat_abg_ext_pal_rgb18[..]
            } else {
                &vram.flat_bbg_ext_pal_rgb18[..]
            };
            let ext_slot_off = extpalslot * (256 * 16);
            let pal_all = &vram.palette_rgb18[..];
            let (top, bot) = self.bg_obj_line.split_at_mut(256);
            let win_mask = &self.window_mask;
            let y_in_tile = yoff & 7;

            if (bgcnt & (1 << 7)) != 0 {
                // Fast tile-at-a-time 256-color (8bpp) text BG.
                let mut i = 0usize;
                let mut xpos = xoff;
                while i < 256 {
                    let tm = (tilemap_addr
                        + (((xpos & 0xF8) >> 2) + ((xpos & wide_x_mask) << 3)) as usize)
                        & bgmask;
                    let curtile = read_u16_slice(bgvram, tm);
                    let ty = if (curtile & (1 << 11)) != 0 { 7 - y_in_tile } else { y_in_tile };
                    let pixels_addr = (tileset_addr
                        + (usize::from(curtile & 0x03FF) << 6)
                        + ((ty as usize) << 3))
                        & (bgmask & !7);
                    let mut row = u64::from_le_bytes(
                        bgvram[pixels_addr..pixels_addr + 8].try_into().unwrap(),
                    );
                    let x_in_tile = (xpos & 7) as usize;
                    let count = (8 - x_in_tile).min(256 - i);

                    if row != 0 {
                        if (curtile & (1 << 10)) != 0 {
                            row = row.swap_bytes();
                        }
                        let curpal = if extpal {
                            let base = ext_slot_off + usize::from(curtile >> 12) * 256;
                            &ext_pal_all[base..base + 256]
                        } else {
                            &pal_all[pal_base..pal_base + 256]
                        };
                        if no_window {
                            if count == 8
                                && (row.wrapping_sub(0x0101_0101_0101_0101)
                                    & !row
                                    & 0x8080_8080_8080_8080)
                                    == 0
                            {
                                bot[i..i + 8].copy_from_slice(&top[i..i + 8]);
                                let t = &mut top[i..i + 8];
                                t[0] = curpal[(row & 0xFF) as usize] | flag;
                                t[1] = curpal[((row >> 8) & 0xFF) as usize] | flag;
                                t[2] = curpal[((row >> 16) & 0xFF) as usize] | flag;
                                t[3] = curpal[((row >> 24) & 0xFF) as usize] | flag;
                                t[4] = curpal[((row >> 32) & 0xFF) as usize] | flag;
                                t[5] = curpal[((row >> 40) & 0xFF) as usize] | flag;
                                t[6] = curpal[((row >> 48) & 0xFF) as usize] | flag;
                                t[7] = curpal[(row >> 56) as usize] | flag;
                            } else {
                                row >>= x_in_tile * 8;
                                for k in 0..count {
                                    let color = (row & 0xFF) as usize;
                                    row >>= 8;
                                    if color != 0 {
                                        let idx = i + k;
                                        bot[idx] = top[idx];
                                        top[idx] = curpal[color] | flag;
                                    }
                                }
                            }
                        } else {
                            row >>= x_in_tile * 8;
                            for k in 0..count {
                                let color = (row & 0xFF) as usize;
                                row >>= 8;
                                let idx = i + k;
                                if color != 0 && (win_mask[idx] & win_bit) != 0 {
                                    bot[idx] = top[idx];
                                    top[idx] = curpal[color] | flag;
                                }
                            }
                        }
                    }

                    i += count;
                    xpos = xpos.wrapping_add(count as u32);
                }
            } else {
                // Fast tile-at-a-time 16-color (4bpp) text BG.
                let mut i = 0usize;
                let mut xpos = xoff;
                while i < 256 {
                    let tm = (tilemap_addr
                        + (((xpos & 0xF8) >> 2) + ((xpos & wide_x_mask) << 3)) as usize)
                        & bgmask;
                    let curtile = read_u16_slice(bgvram, tm);
                    let ty = if (curtile & (1 << 11)) != 0 { 7 - y_in_tile } else { y_in_tile };
                    let pixels_addr = (tileset_addr
                        + (usize::from(curtile & 0x03FF) << 5)
                        + ((ty as usize) << 2))
                        & (bgmask & !3);
                    let mut row = u32::from_le_bytes(
                        bgvram[pixels_addr..pixels_addr + 4].try_into().unwrap(),
                    );
                    let x_in_tile = (xpos & 7) as usize;
                    let count = (8 - x_in_tile).min(256 - i);

                    if row != 0 {
                        if (curtile & (1 << 10)) != 0 {
                            row = row.swap_bytes();
                            row = ((row & 0x0F0F_0F0F) << 4) | ((row & 0xF0F0_F0F0) >> 4);
                        }
                        let curpal_off = pal_base + (usize::from(curtile & 0xF000) >> 8);
                        let curpal = &pal_all[curpal_off..curpal_off + 16];
                        if no_window {
                            if count == 8
                                && (row.wrapping_sub(0x1111_1111) & !row & 0x8888_8888) == 0
                            {
                                bot[i..i + 8].copy_from_slice(&top[i..i + 8]);
                                let t = &mut top[i..i + 8];
                                t[0] = curpal[(row & 0xF) as usize] | flag;
                                t[1] = curpal[((row >> 4) & 0xF) as usize] | flag;
                                t[2] = curpal[((row >> 8) & 0xF) as usize] | flag;
                                t[3] = curpal[((row >> 12) & 0xF) as usize] | flag;
                                t[4] = curpal[((row >> 16) & 0xF) as usize] | flag;
                                t[5] = curpal[((row >> 20) & 0xF) as usize] | flag;
                                t[6] = curpal[((row >> 24) & 0xF) as usize] | flag;
                                t[7] = curpal[(row >> 28) as usize] | flag;
                            } else {
                                row >>= x_in_tile * 4;
                                for k in 0..count {
                                    let color = (row & 0xF) as usize;
                                    row >>= 4;
                                    if color != 0 {
                                        let idx = i + k;
                                        bot[idx] = top[idx];
                                        top[idx] = curpal[color] | flag;
                                    }
                                }
                            }
                        } else {
                            row >>= x_in_tile * 4;
                            for k in 0..count {
                                let color = (row & 0xF) as usize;
                                row >>= 4;
                                let idx = i + k;
                                if color != 0 && (win_mask[idx] & win_bit) != 0 {
                                    bot[idx] = top[idx];
                                    top[idx] = curpal[color] | flag;
                                }
                            }
                        }
                    }

                    i += count;
                    xpos = xpos.wrapping_add(count as u32);
                }
            }
            return;
        }

        let mos_tbl = &MOSAIC_TABLE[usize::from(self.bg_mosaic_size[0])];

        if (bgcnt & (1 << 7)) != 0 {
            // 256-color text BG (mosaic).
            let mut curtile = 0u16;
            let mut pixels_addr = 0usize;
            let mut curpal: &[u32] = &vram.palette_rgb18[pal_base..pal_base + 256];
            if (xoff & 7) != 0 || mosaic {
                let tm = (tilemap_addr
                    + (((xoff & 0xF8) >> 2) + ((xoff & wide_x_mask) << 3)) as usize)
                    & bgmask;
                curtile = read_u16_slice(bgvram, tm);
                curpal = if extpal {
                    self.bg_ext_pal_rgb18(vram, extpalslot, usize::from(curtile >> 12))
                } else {
                    &vram.palette_rgb18[pal_base..pal_base + 256]
                };
                let ty = if (curtile & (1 << 11)) != 0 { 7 - (yoff & 7) } else { yoff & 7 };
                pixels_addr =
                    tileset_addr + (usize::from(curtile & 0x03FF) << 6) + ((ty as usize) << 3);
            }
            let mut last_xpos = xoff;
            for i in 0..256 {
                let xpos = if mosaic { xoff.wrapping_sub(u32::from(mos_tbl[i])) } else { xoff };
                if (!mosaic && (xpos & 7) == 0) || (mosaic && (xpos >> 3) != (last_xpos >> 3)) {
                    let tm = (tilemap_addr
                        + (((xpos & 0xF8) >> 2) + ((xpos & wide_x_mask) << 3)) as usize)
                        & bgmask;
                    curtile = read_u16_slice(bgvram, tm);
                    curpal = if extpal {
                        self.bg_ext_pal_rgb18(vram, extpalslot, usize::from(curtile >> 12))
                    } else {
                        &vram.palette_rgb18[pal_base..pal_base + 256]
                    };
                    let ty = if (curtile & (1 << 11)) != 0 { 7 - (yoff & 7) } else { yoff & 7 };
                    pixels_addr =
                        tileset_addr + (usize::from(curtile & 0x03FF) << 6) + ((ty as usize) << 3);
                    last_xpos = xpos;
                }
                if (self.window_mask[i] & win_bit) != 0 {
                    let tx = if (curtile & (1 << 10)) != 0 { 7 - (xpos & 7) } else { xpos & 7 };
                    let color = bgvram[(pixels_addr + tx as usize) & bgmask];
                    if color != 0 {
                        self.draw_pixel_rgb18(i, curpal[usize::from(color)], flag);
                    }
                }
                xoff = xoff.wrapping_add(1);
            }
        } else {
            // 16-color text BG (mosaic).
            let mut curtile = 0u16;
            let mut pixels_addr = 0usize;
            let mut curpal_off = pal_base;
            if (xoff & 7) != 0 || mosaic {
                let tm = (tilemap_addr
                    + (((xoff & 0xF8) >> 2) + ((xoff & wide_x_mask) << 3)) as usize)
                    & bgmask;
                curtile = read_u16_slice(bgvram, tm);
                curpal_off = pal_base + (usize::from(curtile & 0xF000) >> 8);
                let ty = if (curtile & (1 << 11)) != 0 { 7 - (yoff & 7) } else { yoff & 7 };
                pixels_addr =
                    tileset_addr + (usize::from(curtile & 0x03FF) << 5) + ((ty as usize) << 2);
            }
            let mut last_xpos = xoff;
            for i in 0..256 {
                let xpos = if mosaic { xoff.wrapping_sub(u32::from(mos_tbl[i])) } else { xoff };
                if (!mosaic && (xpos & 7) == 0) || (mosaic && (xpos >> 3) != (last_xpos >> 3)) {
                    let tm = (tilemap_addr
                        + (((xpos & 0xF8) >> 2) + ((xpos & wide_x_mask) << 3)) as usize)
                        & bgmask;
                    curtile = read_u16_slice(bgvram, tm);
                    curpal_off = pal_base + (usize::from(curtile & 0xF000) >> 8);
                    let ty = if (curtile & (1 << 11)) != 0 { 7 - (yoff & 7) } else { yoff & 7 };
                    pixels_addr =
                        tileset_addr + (usize::from(curtile & 0x03FF) << 5) + ((ty as usize) << 2);
                    last_xpos = xpos;
                }
                if (self.window_mask[i] & win_bit) != 0 {
                    let tx = if (curtile & (1 << 10)) != 0 { 7 - (xpos & 7) } else { xpos & 7 };
                    let byte = bgvram[(pixels_addr + (tx as usize >> 1)) & bgmask];
                    let color = if (tx & 1) != 0 { byte >> 4 } else { byte & 0xF };
                    if color != 0 {
                        self.draw_pixel_rgb18(
                            i,
                            vram.palette_rgb18[curpal_off + usize::from(color)],
                            flag,
                        );
                    }
                }
                xoff = xoff.wrapping_add(1);
            }
        }
    }

    fn draw_bg_affine(&mut self, bgnum: usize, mosaic: bool, vram: &Vram) {
        let bgcnt = self.bg_cnt[bgnum];
        let (coord_mask, yshift) = match (bgcnt >> 14) & 3 {
            0 => (0x07800u32, 4u32),
            1 => (0x0F800u32, 5u32),
            2 => (0x1F800u32, 6u32),
            _ => (0x3F800u32, 7u32),
        };
        let overflow_mask = if (bgcnt & (1 << 13)) != 0 { 0u32 } else { !(coord_mask | 0x7FF) };
        let rot_a = i32::from(self.bg_rot_a[bgnum - 2]);
        let rot_c = i32::from(self.bg_rot_c[bgnum - 2]);
        let mut rot_x = self.bg_x_ref_internal[bgnum - 2];
        let mut rot_y = self.bg_y_ref_internal[bgnum - 2];

        let (bgvram, bgmask) = self.bg_vram(vram);
        let (tileset_addr, tilemap_addr, pal_base) = if self.num != 0 {
            (usize::from(bgcnt & 0x003C) << 12, usize::from(bgcnt & 0x1F00) << 3, 0x200usize)
        } else {
            (
                (((self.disp_cnt & 0x0700_0000) >> 8) as usize)
                    + (usize::from(bgcnt & 0x003C) << 12),
                (((self.disp_cnt & 0x3800_0000) >> 11) as usize)
                    + (usize::from(bgcnt & 0x1F00) << 3),
                0usize,
            )
        };
        let mos_tbl = &MOSAIC_TABLE[usize::from(self.bg_mosaic_size[0])];
        let flag = 0x0100_0000u32 << bgnum;
        let win_bit = 1u8 << bgnum;

        for i in 0..256 {
            if (self.window_mask[i] & win_bit) != 0 {
                let (fx, fy) = if mosaic {
                    let im = i32::from(mos_tbl[i]);
                    (rot_x.wrapping_sub(im * rot_a), rot_y.wrapping_sub(im * rot_c))
                } else {
                    (rot_x, rot_y)
                };
                if ((fx as u32 | fy as u32) & overflow_mask) == 0 {
                    let tx_tile = ((fx as u32 & coord_mask) >> 11) as usize;
                    let ty_tile = ((fy as u32 & coord_mask) >> 11) as usize;
                    let curtile = usize::from(
                        bgvram[(tilemap_addr + (ty_tile << yshift) + tx_tile) & bgmask],
                    );
                    let tx = ((fx >> 8) & 7) as usize;
                    let ty = ((fy >> 8) & 7) as usize;
                    let color = bgvram[(tileset_addr + (curtile << 6) + (ty << 3) + tx) & bgmask];
                    if color != 0 {
                        self.draw_pixel_rgb18(
                            i,
                            vram.palette_rgb18[pal_base + usize::from(color)],
                            flag,
                        );
                    }
                }
            }
            rot_x = rot_x.wrapping_add(rot_a);
            rot_y = rot_y.wrapping_add(rot_c);
        }
    }

    fn draw_bg_extended(&mut self, bgnum: usize, mosaic: bool, vram: &Vram) {
        let bgcnt = self.bg_cnt[bgnum];
        let (bgvram, _bgmask) = self.bg_vram(vram);
        let extpal = (self.disp_cnt & (1 << 30)) != 0;
        let rot_a = i32::from(self.bg_rot_a[bgnum - 2]);
        let rot_c = i32::from(self.bg_rot_c[bgnum - 2]);
        let mut rot_x = self.bg_x_ref_internal[bgnum - 2];
        let mut rot_y = self.bg_y_ref_internal[bgnum - 2];
        let mos_tbl = &MOSAIC_TABLE[usize::from(self.bg_mosaic_size[0])];
        let flag = 0x0100_0000u32 << bgnum;
        let win_bit = 1u8 << bgnum;
        let pal_base = if self.num != 0 { 0x200usize } else { 0 };

        if (bgcnt & (1 << 7)) != 0 {
            let (xmask, ymask, yshift) = match (bgcnt >> 14) & 3 {
                0 => (0x07FFFu32, 0x07FFFu32, 7u32),
                1 => (0x0FFFFu32, 0x0FFFFu32, 8u32),
                2 => (0x1FFFFu32, 0x0FFFFu32, 9u32),
                _ => (0x1FFFFu32, 0x1FFFFu32, 9u32),
            };
            let (ofx, ofy) = if (bgcnt & (1 << 13)) != 0 { (0u32, 0u32) } else { (!xmask, !ymask) };
            let tilemap_addr = usize::from(bgcnt & 0x1F00) << 6;

            let fast_unmasked = !mosaic && self.window_mask_is_all_ff;
            let bgmask = bgvram.len() - 1;
            if (bgcnt & (1 << 2)) != 0 {
                // Direct-color bitmap.
                if fast_unmasked {
                    let (top, bot) = self.bg_obj_line.split_at_mut(256);
                    if rot_c == 0 {
                        if (rot_y as u32 & ofy) != 0 {
                            return;
                        }
                        let row_base = tilemap_addr
                            + ((((rot_y as u32 & ymask) >> 8) << yshift) << 1) as usize;
                        for i in 0..256 {
                            if (rot_x as u32 & ofx) == 0 {
                                let off = (row_base
                                    + (((rot_x as u32 & xmask) >> 8) << 1) as usize)
                                    & bgmask;
                                let color = read_u16_slice(bgvram, off);
                                if (color & 0x8000) != 0 {
                                    bot[i] = top[i];
                                    top[i] = rgb15_to_18(color & 0x7FFF) | flag;
                                }
                            }
                            rot_x = rot_x.wrapping_add(rot_a);
                        }
                    } else {
                        for i in 0..256 {
                            if (rot_x as u32 & ofx) == 0 && (rot_y as u32 & ofy) == 0 {
                                let off = (tilemap_addr
                                    + (((((rot_y as u32 & ymask) >> 8) << yshift)
                                        + ((rot_x as u32 & xmask) >> 8))
                                        << 1) as usize)
                                    & bgmask;
                                let color = read_u16_slice(bgvram, off);
                                if (color & 0x8000) != 0 {
                                    bot[i] = top[i];
                                    top[i] = rgb15_to_18(color & 0x7FFF) | flag;
                                }
                            }
                            rot_x = rot_x.wrapping_add(rot_a);
                            rot_y = rot_y.wrapping_add(rot_c);
                        }
                    }
                } else {
                    for i in 0..256 {
                        if (self.window_mask[i] & win_bit) != 0 {
                            let (fx, fy) = if mosaic {
                                let im = i32::from(mos_tbl[i]);
                                (rot_x.wrapping_sub(im * rot_a), rot_y.wrapping_sub(im * rot_c))
                            } else {
                                (rot_x, rot_y)
                            };
                            if (fx as u32 & ofx) == 0 && (fy as u32 & ofy) == 0 {
                                let off = (tilemap_addr
                                    + (((((fy as u32 & ymask) >> 8) << yshift)
                                        + ((fx as u32 & xmask) >> 8))
                                        << 1) as usize)
                                    & bgmask;
                                let color = read_u16_slice(bgvram, off);
                                if (color & 0x8000) != 0 {
                                    self.draw_pixel(i, color & 0x7FFF, flag);
                                }
                            }
                        }
                        rot_x = rot_x.wrapping_add(rot_a);
                        rot_y = rot_y.wrapping_add(rot_c);
                    }
                }
            } else {
                // 256-color bitmap.
                let pal = &vram.palette_rgb18[pal_base..pal_base + 256];
                if fast_unmasked {
                    let (top, bot) = self.bg_obj_line.split_at_mut(256);
                    if rot_c == 0 {
                        if (rot_y as u32 & ofy) != 0 {
                            return;
                        }
                        let row_base =
                            tilemap_addr + (((rot_y as u32 & ymask) >> 8) << yshift) as usize;
                        for i in 0..256 {
                            if (rot_x as u32 & ofx) == 0 {
                                let off =
                                    (row_base + ((rot_x as u32 & xmask) >> 8) as usize) & bgmask;
                                let color = bgvram[off];
                                if color != 0 {
                                    bot[i] = top[i];
                                    top[i] = pal[usize::from(color)] | flag;
                                }
                            }
                            rot_x = rot_x.wrapping_add(rot_a);
                        }
                    } else {
                        for i in 0..256 {
                            if (rot_x as u32 & ofx) == 0 && (rot_y as u32 & ofy) == 0 {
                                let off = (tilemap_addr
                                    + ((((rot_y as u32 & ymask) >> 8) << yshift)
                                        + ((rot_x as u32 & xmask) >> 8))
                                        as usize)
                                    & bgmask;
                                let color = bgvram[off];
                                if color != 0 {
                                    bot[i] = top[i];
                                    top[i] = pal[usize::from(color)] | flag;
                                }
                            }
                            rot_x = rot_x.wrapping_add(rot_a);
                            rot_y = rot_y.wrapping_add(rot_c);
                        }
                    }
                } else {
                    for i in 0..256 {
                        if (self.window_mask[i] & win_bit) != 0 {
                            let (fx, fy) = if mosaic {
                                let im = i32::from(mos_tbl[i]);
                                (rot_x.wrapping_sub(im * rot_a), rot_y.wrapping_sub(im * rot_c))
                            } else {
                                (rot_x, rot_y)
                            };
                            if (fx as u32 & ofx) == 0 && (fy as u32 & ofy) == 0 {
                                let off = (tilemap_addr
                                    + ((((fy as u32 & ymask) >> 8) << yshift)
                                        + ((fx as u32 & xmask) >> 8))
                                        as usize)
                                    & bgmask;
                                let color = bgvram[off];
                                if color != 0 {
                                    self.draw_pixel_rgb18(i, pal[usize::from(color)], flag);
                                }
                            }
                        }
                        rot_x = rot_x.wrapping_add(rot_a);
                        rot_y = rot_y.wrapping_add(rot_c);
                    }
                }
            }
        } else {
            // Extended 16-bit tilemap affine BG.
            let (coord_mask, yshift) = match (bgcnt >> 14) & 3 {
                0 => (0x07800u32, 4u32),
                1 => (0x0F800u32, 5u32),
                2 => (0x1F800u32, 6u32),
                _ => (0x3F800u32, 7u32),
            };
            let overflow_mask = if (bgcnt & (1 << 13)) != 0 { 0u32 } else { !(coord_mask | 0x7FF) };
            let (tileset_addr, tilemap_addr) = if self.num != 0 {
                (usize::from(bgcnt & 0x003C) << 12, usize::from(bgcnt & 0x1F00) << 3)
            } else {
                (
                    (((self.disp_cnt & 0x0700_0000) >> 8) as usize)
                        + (usize::from(bgcnt & 0x003C) << 12),
                    (((self.disp_cnt & 0x3800_0000) >> 11) as usize)
                        + (usize::from(bgcnt & 0x1F00) << 3),
                )
            };

            let bgmask = bgvram.len() - 1;
            let ext_pal_all = if self.num == 0 {
                &vram.flat_abg_ext_pal_rgb18[..]
            } else {
                &vram.flat_bbg_ext_pal_rgb18[..]
            };
            let ext_slot_off = bgnum * (256 * 16);
            let std_pal = &vram.palette_rgb18[pal_base..pal_base + 256];

            if !mosaic && self.window_mask_is_all_ff {
                let (top, bot) = self.bg_obj_line.split_at_mut(256);
                if rot_c == 0 {
                    // Non-rotated extended tilemap: Y is constant across the entire scanline, so
                    // cache each tile's 8-byte row in a single u64 (pre-flipped on X).
                    if (rot_y as u32 & overflow_mask) != 0 {
                        return;
                    }
                    let ty_tile = ((rot_y as u32 & coord_mask) >> 11) as usize;
                    let raw_ty = ((rot_y >> 8) & 7) as usize;
                    let tm_row_base = tilemap_addr + ((ty_tile << yshift) << 1);
                    let row_mask = bgmask & !7;
                    let mut last_tm = usize::MAX;
                    let mut cur_row = 0u64;
                    let mut curpal: &[u32] = std_pal;

                    for i in 0..256 {
                        if (rot_x as u32 & overflow_mask) == 0 {
                            let tx_tile = ((rot_x as u32 & coord_mask) >> 11) as usize;
                            let tm = (tm_row_base + (tx_tile << 1)) & bgmask;
                            if tm != last_tm {
                                last_tm = tm;
                                let curtile = read_u16_slice(bgvram, tm);
                                let ty =
                                    if (curtile & (1 << 11)) != 0 { 7 - raw_ty } else { raw_ty };
                                let row_addr = (tileset_addr
                                    + (usize::from(curtile & 0x03FF) << 6)
                                    + (ty << 3))
                                    & row_mask;
                                let mut r = u64::from_le_bytes(
                                    bgvram[row_addr..row_addr + 8].try_into().unwrap(),
                                );
                                if (curtile & (1 << 10)) != 0 {
                                    r = r.swap_bytes();
                                }
                                cur_row = r;
                                if extpal {
                                    let base = ext_slot_off + usize::from(curtile >> 12) * 256;
                                    curpal = &ext_pal_all[base..base + 256];
                                }
                            }
                            if cur_row != 0 {
                                let tx = ((rot_x >> 8) & 7) as u32;
                                let color = ((cur_row >> (tx * 8)) & 0xFF) as usize;
                                if color != 0 {
                                    bot[i] = top[i];
                                    top[i] = curpal[color] | flag;
                                }
                            }
                        }
                        rot_x = rot_x.wrapping_add(rot_a);
                    }
                } else {
                    let mut last_tm = usize::MAX;
                    let mut cur_tile_base = 0usize;
                    let mut flip_x_xor = 0usize;
                    let mut flip_y_xor = 0usize;
                    let mut curpal: &[u32] = std_pal;

                    for i in 0..256 {
                        if ((rot_x as u32 | rot_y as u32) & overflow_mask) == 0 {
                            let tx_tile = ((rot_x as u32 & coord_mask) >> 11) as usize;
                            let ty_tile = ((rot_y as u32 & coord_mask) >> 11) as usize;
                            let tm =
                                (tilemap_addr + (((ty_tile << yshift) + tx_tile) << 1)) & bgmask;
                            if tm != last_tm {
                                last_tm = tm;
                                let curtile = read_u16_slice(bgvram, tm);
                                cur_tile_base = tileset_addr + (usize::from(curtile & 0x03FF) << 6);
                                flip_x_xor = if (curtile & (1 << 10)) != 0 { 7 } else { 0 };
                                flip_y_xor = if (curtile & (1 << 11)) != 0 { 7 } else { 0 };
                                if extpal {
                                    let base = ext_slot_off + usize::from(curtile >> 12) * 256;
                                    curpal = &ext_pal_all[base..base + 256];
                                }
                            }
                            let tx = (((rot_x >> 8) & 7) as usize) ^ flip_x_xor;
                            let ty = (((rot_y >> 8) & 7) as usize) ^ flip_y_xor;
                            let color = bgvram[(cur_tile_base + (ty << 3) + tx) & bgmask];
                            if color != 0 {
                                bot[i] = top[i];
                                top[i] = curpal[usize::from(color)] | flag;
                            }
                        }
                        rot_x = rot_x.wrapping_add(rot_a);
                        rot_y = rot_y.wrapping_add(rot_c);
                    }
                }
            } else {
                let mut last_tm = usize::MAX;
                let mut cur_tile_base = 0usize;
                let mut flip_x_xor = 0usize;
                let mut flip_y_xor = 0usize;
                let mut curpal: &[u32] = std_pal;

                for i in 0..256 {
                    if (self.window_mask[i] & win_bit) != 0 {
                        let (fx, fy) = if mosaic {
                            let im = i32::from(mos_tbl[i]);
                            (rot_x.wrapping_sub(im * rot_a), rot_y.wrapping_sub(im * rot_c))
                        } else {
                            (rot_x, rot_y)
                        };
                        if ((fx as u32 | fy as u32) & overflow_mask) == 0 {
                            let tx_tile = ((fx as u32 & coord_mask) >> 11) as usize;
                            let ty_tile = ((fy as u32 & coord_mask) >> 11) as usize;
                            let tm =
                                (tilemap_addr + (((ty_tile << yshift) + tx_tile) << 1)) & bgmask;
                            if tm != last_tm {
                                last_tm = tm;
                                let curtile = read_u16_slice(bgvram, tm);
                                cur_tile_base = tileset_addr + (usize::from(curtile & 0x03FF) << 6);
                                flip_x_xor = if (curtile & (1 << 10)) != 0 { 7 } else { 0 };
                                flip_y_xor = if (curtile & (1 << 11)) != 0 { 7 } else { 0 };
                                if extpal {
                                    let base = ext_slot_off + usize::from(curtile >> 12) * 256;
                                    curpal = &ext_pal_all[base..base + 256];
                                }
                            }
                            let tx = (((fx >> 8) & 7) as usize) ^ flip_x_xor;
                            let ty = (((fy >> 8) & 7) as usize) ^ flip_y_xor;
                            let color = bgvram[(cur_tile_base + (ty << 3) + tx) & bgmask];
                            if color != 0 {
                                self.draw_pixel_rgb18(i, curpal[usize::from(color)], flag);
                            }
                        }
                    }
                    rot_x = rot_x.wrapping_add(rot_a);
                    rot_y = rot_y.wrapping_add(rot_c);
                }
            }
        }
    }

    fn draw_bg_large(&mut self, mosaic: bool, vram: &Vram) {
        let bgcnt = self.bg_cnt[2];
        let (xmask, ymask, yshift) = match (bgcnt >> 14) & 3 {
            0 => (0x1FFFFu32, 0x3FFFFu32, 9u32),
            1 => (0x3FFFFu32, 0x1FFFFu32, 10u32),
            2 => (0x1FFFFu32, 0x0FFFFu32, 9u32),
            _ => (0x1FFFFu32, 0x1FFFFu32, 9u32),
        };
        let (ofx, ofy) = if (bgcnt & (1 << 13)) != 0 { (0u32, 0u32) } else { (!xmask, !ymask) };
        let rot_a = i32::from(self.bg_rot_a[0]);
        let rot_c = i32::from(self.bg_rot_c[0]);
        let mut rot_x = self.bg_x_ref_internal[0];
        let mut rot_y = self.bg_y_ref_internal[0];
        let (bgvram, bgmask) = self.bg_vram(vram);
        let pal_base = if self.num != 0 { 0x200usize } else { 0 };
        let mos_tbl = &MOSAIC_TABLE[usize::from(self.bg_mosaic_size[0])];

        for i in 0..256 {
            if (self.window_mask[i] & (1 << 2)) != 0 {
                let (fx, fy) = if mosaic {
                    let im = i32::from(mos_tbl[i]);
                    (rot_x.wrapping_sub(im * rot_a), rot_y.wrapping_sub(im * rot_c))
                } else {
                    (rot_x, rot_y)
                };
                if (fx as u32 & ofx) == 0 && (fy as u32 & ofy) == 0 {
                    let off = ((((fy as u32 & ymask) >> 8) << yshift) + ((fx as u32 & xmask) >> 8))
                        as usize
                        & bgmask;
                    let color = bgvram[off];
                    if color != 0 {
                        self.draw_pixel_rgb18(
                            i,
                            vram.palette_rgb18[pal_base + usize::from(color)],
                            0x0100_0000 << 2,
                        );
                    }
                }
            }
            rot_x = rot_x.wrapping_add(rot_a);
            rot_y = rot_y.wrapping_add(rot_c);
        }
    }

    fn apply_sprite_mosaic_x(&mut self) {
        let mosw = self.obj_mosaic_size[0];
        if mosw == 0 {
            return;
        }
        let mut mosx = 0u8;
        let mut latch_color = 0u32;
        for slot in &mut self.obj_line {
            let cur = *slot;
            let latch = mosx == 0
                || (cur & OBJ_MOSAIC) == 0
                || (latch_color & OBJ_MOSAIC) == 0
                || (cur & OBJ_BG_PRIO_MASK) < (latch_color & OBJ_BG_PRIO_MASK);
            if latch {
                latch_color = cur;
            }
            *slot = latch_color;
            if mosx == mosw {
                mosx = 0;
            } else {
                mosx += 1;
            }
        }
    }

    fn interleave_sprites(&mut self, prio: u32, vram: &Vram) {
        let attr_mask = (prio << 16) | OBJ_IS_OPAQUE;
        let pal_base = if self.num != 0 { 0x300usize } else { 0x100usize };
        let extpal = if self.num == 0 {
            &vram.flat_aobj_ext_pal_rgb18[..]
        } else {
            &vram.flat_bobj_ext_pal_rgb18[..]
        };
        let pal_std = &vram.palette_rgb18[pal_base..pal_base + 256];
        let no_window = (self.disp_cnt & 0xE000) == 0;
        let (top, bot) = self.bg_obj_line.split_at_mut(256);

        if no_window {
            for i in 0..256 {
                let pixel = self.obj_line[i];
                if (pixel & OBJ_OPA_PRIO_MASK) != attr_mask {
                    continue;
                }
                let color18 = if (pixel & OBJ_DIRECT_COLOR) != 0 {
                    rgb15_to_18((pixel & 0x7FFF) as u16)
                } else if (pixel & OBJ_STANDARD_PAL) != 0 {
                    pal_std[(pixel & 0xFF) as usize]
                } else {
                    extpal[(pixel & 0xFFF) as usize]
                };
                bot[i] = top[i];
                top[i] = color18 | (pixel & 0xFF00_0000);
            }
        } else {
            for i in 0..256 {
                let pixel = self.obj_line[i];
                if (pixel & OBJ_OPA_PRIO_MASK) != attr_mask || (self.window_mask[i] & 0x10) == 0 {
                    continue;
                }
                let color18 = if (pixel & OBJ_DIRECT_COLOR) != 0 {
                    rgb15_to_18((pixel & 0x7FFF) as u16)
                } else if (pixel & OBJ_STANDARD_PAL) != 0 {
                    pal_std[(pixel & 0xFF) as usize]
                } else {
                    extpal[(pixel & 0xFFF) as usize]
                };
                bot[i] = top[i];
                top[i] = color18 | (pixel & 0xFF00_0000);
            }
        }
    }

    fn rebuild_active_sprites(&mut self, vram: &Vram) {
        const SPRITE_WIDTH: [i32; 16] = [8, 16, 8, 8, 16, 32, 8, 8, 32, 32, 16, 8, 64, 64, 32, 8];
        const SPRITE_HEIGHT: [i32; 16] = [8, 8, 16, 8, 16, 8, 32, 8, 32, 16, 32, 8, 64, 32, 64, 8];
        let oam_base = if self.num != 0 { 0x400usize } else { 0 };
        self.line_sprite_mask.fill(0);
        let mut count = 0usize;
        for sprnum in 0..128usize {
            let a0 = read_u16_slice(&vram.oam[..], oam_base + sprnum * 8);
            let sprtype = (a0 >> 8) & 3;
            if sprtype == 2 {
                continue;
            }
            let a1 = read_u16_slice(&vram.oam[..], oam_base + sprnum * 8 + 2);
            let sizeparam = usize::from((a0 >> 14) | ((a1 & 0xC000) >> 12));
            let width = SPRITE_WIDTH[sizeparam];
            let height = SPRITE_HEIGHT[sizeparam];
            let (bound_w, bound_h) =
                if sprtype == 3 { (width << 1, height << 1) } else { (width, height) };
            let xpos = (i32::from(a1) << 23) >> 23;
            if xpos <= -bound_w {
                continue;
            }
            let a2 = read_u16_slice(&vram.oam[..], oam_base + sprnum * 8 + 4);
            let raw_y = i32::from(a0 & 0xFF);
            self.active_sprites[count] = ActiveSprite {
                a0,
                a1,
                a2,
                width,
                height,
                bound_w,
                bound_h,
                raw_y,
                xpos,
                sprtype,
                iswin: ((a0 >> 10) & 3) == 2,
            };
            let bit = 1u128 << count;
            let y0 = raw_y as usize;
            let y1 = y0 + bound_h as usize;
            if y0 < 192 {
                let end = y1.min(192);
                for slot in &mut self.line_sprite_mask[y0..end] {
                    *slot |= bit;
                }
            }
            if y1 > 256 {
                let wrap_end = (y1 - 256).min(192);
                for slot in &mut self.line_sprite_mask[..wrap_end] {
                    *slot |= bit;
                }
            }
            count += 1;
        }
        self.active_sprite_count = count;
        self.cached_oam_gen = vram.oam_gen[self.num];
    }

    /// Pre-renders sprites for `line` into `self.obj_line` and `self.obj_window`.
    pub fn draw_sprites(&mut self, line: u32, vram: &mut Vram) {
        if !self.enabled {
            return;
        }

        self.num_sprites = 0;
        self.obj_prio_mask = 0;
        if self.obj_window_dirty {
            self.obj_window.fill(0);
            self.obj_window_dirty = false;
        }

        if self.obj_enable == 0 {
            return;
        }

        if self.cached_oam_gen != vram.oam_gen[self.num] {
            self.rebuild_active_sprites(vram);
        }
        if self.active_sprite_count == 0 {
            return;
        }

        let mut mask = self.line_sprite_mask[line as usize];
        if mask == 0 {
            return;
        }

        if self.num == 0 {
            vram.make_engine_a_obj_coherent();
        } else {
            vram.make_engine_b_obj_coherent();
        }

        let mut cleared_obj_line = false;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let s = self.active_sprites[idx];

            if !s.iswin && !cleared_obj_line {
                self.obj_line.fill(0);
                cleared_obj_line = true;
            }

            let ypos = if (s.a0 & (1 << 12)) != 0 && !s.iswin {
                let y = ((self.obj_mosaic_line as i32).wrapping_sub(s.raw_y)) & 0xFF;
                if y >= s.bound_h { 0 } else { y }
            } else {
                ((line as i32).wrapping_sub(s.raw_y)) & 0xFF
            };

            if (s.sprtype & 1) != 0 {
                self.draw_sprite_rotscale(
                    s.iswin,
                    [s.a0, s.a1, s.a2],
                    s.bound_w,
                    s.bound_h,
                    s.width,
                    s.height,
                    s.xpos,
                    ypos,
                    vram,
                );
            } else {
                self.draw_sprite_normal(
                    s.iswin,
                    [s.a0, s.a1, s.a2],
                    s.width as u32,
                    s.height as u32,
                    s.xpos,
                    ypos,
                    vram,
                );
            }
            if s.iswin {
                self.obj_window_dirty = true;
            } else {
                self.obj_prio_mask |= 1u8 << ((s.a2 >> 10) & 3);
            }
            self.num_sprites += 1;
        }
    }

    #[inline]
    fn draw_sprite_pixel(&mut self, window: bool, color: i32, pixelattr: u32, xpos: usize) {
        if window {
            if color != -1 {
                self.obj_window[xpos] = 1;
            }
        } else {
            let old = self.obj_line[xpos];
            let old_opaque = (old & OBJ_IS_OPAQUE) != 0;
            let new_opaque = color != -1;
            let prio_check = (pixelattr & OBJ_BG_PRIO_MASK) < (old & OBJ_BG_PRIO_MASK);
            if new_opaque && (!old_opaque || prio_check) {
                self.obj_line[xpos] = (color as u32) | pixelattr;
            } else if !new_opaque && !old_opaque {
                self.obj_line[xpos] &= !(OBJ_MOSAIC | OBJ_BG_PRIO_MASK);
                self.obj_line[xpos] |= pixelattr & (OBJ_IS_SPRITE | OBJ_MOSAIC | OBJ_BG_PRIO_MASK);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_sprite_rotscale(
        &mut self,
        window: bool,
        attrib: [u16; 3],
        bound_w: i32,
        bound_h: i32,
        width: i32,
        height: i32,
        mut xpos: i32,
        ypos: i32,
        vram: &Vram,
    ) {
        let oam_base = if self.num != 0 { 0x400usize } else { 0 };
        let rot_base = oam_base + usize::from((attrib[1] >> 9) & 0x1F) * 32 + 6;
        let rot_a = i32::from(read_u16_slice(&vram.oam[..], rot_base) as i16);
        let rot_b = i32::from(read_u16_slice(&vram.oam[..], rot_base + 8) as i16);
        let rot_c = i32::from(read_u16_slice(&vram.oam[..], rot_base + 16) as i16);
        let rot_d = i32::from(read_u16_slice(&vram.oam[..], rot_base + 24) as i16);

        let mut pixelattr = (u32::from(attrib[2] & 0x0C00) << 6) | OBJ_IS_SPRITE | OBJ_IS_OPAQUE;
        let tilenum = u32::from(attrib[2] & 0x03FF);
        let spritemode = if window { 0 } else { (attrib[0] >> 10) & 3 };
        let (objvram, objmask) = self.obj_vram(vram);

        let center_x = bound_w >> 1;
        let center_y = bound_h >> 1;
        if (attrib[0] & (1 << 12)) != 0 && !window {
            pixelattr |= OBJ_MOSAIC;
        }

        let (mut xoff, bw) = if xpos >= 0 {
            let bw = if xpos + bound_w > 256 { 256 - xpos } else { bound_w };
            (0i32, bw)
        } else {
            let xo = -xpos;
            xpos = 0;
            (xo, bound_w)
        };

        let mut rot_x = ((xoff - center_x) * rot_a) + ((ypos - center_y) * rot_b) + (width << 7);
        let mut rot_y = ((xoff - center_x) * rot_c) + ((ypos - center_y) * rot_d) + (height << 7);
        let w8 = (width as u32) << 8;
        let h8 = (height as u32) << 8;

        if spritemode == 3 {
            let alpha = u32::from(attrib[2] >> 12);
            if alpha == 0 {
                return;
            }
            pixelattr |= 0xC000_0000 | ((alpha + 1) << 24);
            let (pixels_addr, ytile_factor) = if (self.disp_cnt & 0x40) != 0 {
                if (self.disp_cnt & 0x20) != 0 {
                    return;
                }
                (tilenum << (7 + ((self.disp_cnt >> 22) & 1)), (width as u32) * 2)
            } else if (self.disp_cnt & 0x20) != 0 {
                (((tilenum & 0x01F) << 4) + ((tilenum & 0x3E0) << 7), 256 * 2)
            } else {
                (((tilenum & 0x00F) << 4) + ((tilenum & 0x3F0) << 7), 128 * 2)
            };

            while xoff < bw {
                if (rot_x as u32) < w8 && (rot_y as u32) < h8 {
                    let off = (pixels_addr
                        .wrapping_add(((rot_y as u32) >> 8) * ytile_factor)
                        .wrapping_add(((rot_x as u32) >> 8) << 1))
                        as usize
                        & objmask;
                    let color = read_u16_slice(objvram, off);
                    self.draw_sprite_pixel(
                        window,
                        if (color & 0x8000) != 0 { i32::from(color) } else { -1 },
                        pixelattr,
                        xpos as usize,
                    );
                }
                rot_x = rot_x.wrapping_add(rot_a);
                rot_y = rot_y.wrapping_add(rot_c);
                xoff += 1;
                xpos += 1;
            }
        } else {
            let (mut pixels_addr, mut ytile_factor) = if (self.disp_cnt & (1 << 4)) != 0 {
                (
                    tilenum << ((self.disp_cnt >> 20) & 3),
                    ((width as u32) >> 3) << usize::from((attrib[0] & 0x2000) != 0),
                )
            } else {
                (tilenum, 0x20u32)
            };
            pixelattr |= if spritemode == 1 { 0x8000_0000 } else { 0x1000_0000 };
            ytile_factor <<= 5;
            pixels_addr <<= 5;

            if (attrib[0] & (1 << 13)) != 0 {
                if !window {
                    if (self.disp_cnt & (1 << 31)) == 0 {
                        pixelattr |= OBJ_STANDARD_PAL;
                    } else {
                        pixelattr |= u32::from(attrib[2] & 0xF000) >> 4;
                    }
                }
                while xoff < bw {
                    if (rot_x as u32) < w8 && (rot_y as u32) < h8 {
                        let rx = rot_x as u32;
                        let ry = rot_y as u32;
                        let off = (pixels_addr
                            + (ry >> 11) * ytile_factor
                            + ((ry & 0x700) >> 5)
                            + (rx >> 11) * 64
                            + ((rx & 0x700) >> 8)) as usize
                            & objmask;
                        let color = objvram[off];
                        self.draw_sprite_pixel(
                            window,
                            if color != 0 { i32::from(color) } else { -1 },
                            pixelattr,
                            xpos as usize,
                        );
                    }
                    rot_x = rot_x.wrapping_add(rot_a);
                    rot_y = rot_y.wrapping_add(rot_c);
                    xoff += 1;
                    xpos += 1;
                }
            } else {
                if !window {
                    pixelattr |= OBJ_STANDARD_PAL | (u32::from(attrib[2] & 0xF000) >> 8);
                }
                while xoff < bw {
                    if (rot_x as u32) < w8 && (rot_y as u32) < h8 {
                        let rx = rot_x as u32;
                        let ry = rot_y as u32;
                        let off = (pixels_addr
                            + (ry >> 11) * ytile_factor
                            + ((ry & 0x700) >> 6)
                            + (rx >> 11) * 32
                            + ((rx & 0x700) >> 9)) as usize
                            & objmask;
                        let mut color = objvram[off];
                        if (rx & 0x100) != 0 {
                            color >>= 4;
                        } else {
                            color &= 0xF;
                        }
                        self.draw_sprite_pixel(
                            window,
                            if color != 0 { i32::from(color) } else { -1 },
                            pixelattr,
                            xpos as usize,
                        );
                    }
                    rot_x = rot_x.wrapping_add(rot_a);
                    rot_y = rot_y.wrapping_add(rot_c);
                    xoff += 1;
                    xpos += 1;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_sprite_normal(
        &mut self,
        window: bool,
        attrib: [u16; 3],
        width: u32,
        height: u32,
        mut xpos: i32,
        mut ypos: i32,
        vram: &Vram,
    ) {
        let mut pixelattr = (u32::from(attrib[2] & 0x0C00) << 6) | OBJ_IS_SPRITE | OBJ_IS_OPAQUE;
        let tilenum = u32::from(attrib[2] & 0x03FF);
        let spritemode = if window { 0 } else { (attrib[0] >> 10) & 3 };
        let wmask = width - 8;
        if (attrib[0] & (1 << 12)) != 0 && !window {
            pixelattr |= OBJ_MOSAIC;
        }
        let (objvram, objmask) = self.obj_vram(vram);

        if (attrib[1] & (1 << 13)) != 0 {
            ypos = (height as i32) - 1 - ypos;
        }
        let ypos_u = ypos as u32;

        let (mut xoff, xend) = if xpos >= 0 {
            let xe = if (xpos as u32) + width > 256 { 256 - (xpos as u32) } else { width };
            (0u32, xe)
        } else {
            let xo = (-xpos) as u32;
            xpos = 0;
            (xo, width)
        };
        let xflip = (attrib[1] & (1 << 12)) != 0;

        if spritemode == 3 {
            let alpha = u32::from(attrib[2] >> 12);
            if alpha == 0 {
                return;
            }
            pixelattr |= 0xC000_0000 | ((alpha + 1) << 24);
            let mut pixels_addr = if (self.disp_cnt & 0x40) != 0 {
                if (self.disp_cnt & 0x20) != 0 {
                    return;
                }
                (tilenum << (7 + ((self.disp_cnt >> 22) & 1))) + ypos_u * width * 2
            } else if (self.disp_cnt & 0x20) != 0 {
                ((tilenum & 0x01F) << 4) + ((tilenum & 0x3E0) << 7) + ypos_u * 256 * 2
            } else {
                ((tilenum & 0x00F) << 4) + ((tilenum & 0x3F0) << 7) + ypos_u * 128 * 2
            };
            let stride: i32 = if xflip {
                pixels_addr = pixels_addr.wrapping_add((width - 1) << 1).wrapping_sub(xoff << 1);
                -2
            } else {
                pixels_addr = pixels_addr.wrapping_add(xoff << 1);
                2
            };
            while xoff < xend {
                let color = read_u16_slice(objvram, (pixels_addr as usize) & objmask);
                pixels_addr = pixels_addr.wrapping_add(stride as u32);
                self.draw_sprite_pixel(
                    window,
                    if (color & 0x8000) != 0 { i32::from(color) } else { -1 },
                    pixelattr,
                    xpos as usize,
                );
                xoff += 1;
                xpos += 1;
            }
        } else {
            let mut pixels_addr = tilenum;
            if (self.disp_cnt & (1 << 4)) != 0 {
                pixels_addr <<= (self.disp_cnt >> 20) & 3;
                pixels_addr +=
                    ((ypos_u >> 3) * (width >> 3)) << usize::from((attrib[0] & 0x2000) != 0);
            } else {
                pixels_addr += (ypos_u >> 3) * 0x20;
            }
            pixelattr |= if spritemode == 1 { 0x8000_0000 } else { 0x1000_0000 };

            if (attrib[0] & (1 << 13)) != 0 {
                pixels_addr = (pixels_addr << 5) + ((ypos_u & 7) << 3);
                if !window {
                    if (self.disp_cnt & (1 << 31)) == 0 {
                        pixelattr |= OBJ_STANDARD_PAL;
                    } else {
                        pixelattr |= u32::from(attrib[2] & 0xF000) >> 4;
                    }
                }
                let stride: i32 = if xflip {
                    pixels_addr = pixels_addr
                        .wrapping_add(((width - 1) & wmask) << 3)
                        .wrapping_add((width - 1) & 7)
                        .wrapping_sub((xoff & wmask) << 3)
                        .wrapping_sub(xoff & 7);
                    -1
                } else {
                    pixels_addr =
                        pixels_addr.wrapping_add((xoff & wmask) << 3).wrapping_add(xoff & 7);
                    1
                };
                while xoff < xend {
                    let color = objvram[(pixels_addr as usize) & objmask];
                    pixels_addr = pixels_addr.wrapping_add(stride as u32);
                    self.draw_sprite_pixel(
                        window,
                        if color != 0 { i32::from(color) } else { -1 },
                        pixelattr,
                        xpos as usize,
                    );
                    xoff += 1;
                    xpos += 1;
                    if (xoff & 7) == 0 {
                        pixels_addr = pixels_addr.wrapping_add((56 * stride) as u32);
                    }
                }
            } else {
                pixels_addr = (pixels_addr << 5) + ((ypos_u & 7) << 2);
                if !window {
                    pixelattr |= OBJ_STANDARD_PAL | (u32::from(attrib[2] & 0xF000) >> 8);
                }
                if xflip {
                    pixels_addr = pixels_addr
                        .wrapping_add(((width - 1) & wmask) << 2)
                        .wrapping_add(((width - 1) & 7) >> 1)
                        .wrapping_sub((xoff & wmask) << 2)
                        .wrapping_sub((xoff & 7) >> 1);
                } else {
                    pixels_addr =
                        pixels_addr.wrapping_add((xoff & wmask) << 2).wrapping_add((xoff & 7) >> 1);
                }
                let objmask = objvram.len() - 1;
                if !window && xoff < xend {
                    let count = (xend - xoff) as usize;
                    let dst = &mut self.obj_line[xpos as usize..xpos as usize + count];
                    let prio_bits = pixelattr & OBJ_BG_PRIO_MASK;
                    let transp_or = pixelattr & (OBJ_IS_SPRITE | OBJ_MOSAIC | OBJ_BG_PRIO_MASK);
                    if xflip {
                        for slot in dst {
                            let byte = objvram[(pixels_addr as usize) & objmask];
                            let color = if (xoff & 1) != 0 {
                                pixels_addr = pixels_addr.wrapping_sub(1);
                                byte & 0xF
                            } else {
                                byte >> 4
                            };
                            let old = *slot;
                            let old_opaque = (old & OBJ_IS_OPAQUE) != 0;
                            if color != 0 {
                                if !old_opaque || prio_bits < (old & OBJ_BG_PRIO_MASK) {
                                    *slot = u32::from(color) | pixelattr;
                                }
                            } else if !old_opaque {
                                *slot = (old & !(OBJ_MOSAIC | OBJ_BG_PRIO_MASK)) | transp_or;
                            }
                            xoff += 1;
                            if (xoff & 7) == 0 {
                                pixels_addr = pixels_addr.wrapping_add((-28i32) as u32);
                            }
                        }
                    } else {
                        for slot in dst {
                            let byte = objvram[(pixels_addr as usize) & objmask];
                            let color = if (xoff & 1) != 0 {
                                pixels_addr = pixels_addr.wrapping_add(1);
                                byte >> 4
                            } else {
                                byte & 0xF
                            };
                            let old = *slot;
                            let old_opaque = (old & OBJ_IS_OPAQUE) != 0;
                            if color != 0 {
                                if !old_opaque || prio_bits < (old & OBJ_BG_PRIO_MASK) {
                                    *slot = u32::from(color) | pixelattr;
                                }
                            } else if !old_opaque {
                                *slot = (old & !(OBJ_MOSAIC | OBJ_BG_PRIO_MASK)) | transp_or;
                            }
                            xoff += 1;
                            if (xoff & 7) == 0 {
                                pixels_addr = pixels_addr.wrapping_add(28);
                            }
                        }
                    }
                } else {
                    while xoff < xend {
                        let byte = objvram[(pixels_addr as usize) & objmask];
                        let color = if xflip {
                            if (xoff & 1) != 0 {
                                pixels_addr = pixels_addr.wrapping_sub(1);
                                byte & 0xF
                            } else {
                                byte >> 4
                            }
                        } else if (xoff & 1) != 0 {
                            pixels_addr = pixels_addr.wrapping_add(1);
                            byte >> 4
                        } else {
                            byte & 0xF
                        };
                        self.draw_sprite_pixel(
                            window,
                            if color != 0 { i32::from(color) } else { -1 },
                            pixelattr,
                            xpos as usize,
                        );
                        xoff += 1;
                        xpos += 1;
                        if (xoff & 7) == 0 {
                            pixels_addr =
                                pixels_addr.wrapping_add(if xflip { (-28i32) as u32 } else { 28 });
                        }
                    }
                }
            }
        }
    }
}
