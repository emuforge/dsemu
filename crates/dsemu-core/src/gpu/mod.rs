//! Nintendo DS graphics subsystem: VRAM, 2D engines A/B, 3D Geometry Engine,
//! pluggable 3D renderer, scanline scheduler, display capture, and dual-screen
//! compositor.
//!
//! Ported from melonDS `GPU.h`, `GPU.cpp`, and `GPU_Soft.cpp` (GPL-3.0-or-later).

pub mod gpu2d;
pub mod gpu3d;
pub mod gpu3d_soft;
pub mod hw;
pub mod vram;

use gpu2d::{Gpu2d, color_brightness_down, color_brightness_up};
use gpu3d::Gpu3d;
use gpu3d_soft::{Gpu3dRenderer, SoftRenderer3d};
use hw::{
    BG0_HOFS_DISABLED, HwCaptureInfo, HwFrame2d, HwGraphicsBackend, INFO_MODE_NONE, ScanlineMeta,
};
use vram::Vram;

/// Width of each Nintendo DS LCD screen in pixels.
pub const SCREEN_WIDTH: usize = 256;
/// Height of each Nintendo DS LCD screen in pixels.
pub const SCREEN_HEIGHT: usize = 192;
/// Number of pixels in one Nintendo DS LCD screen (`256 * 192`).
pub const SCREEN_PIXELS: usize = SCREEN_WIDTH * SCREEN_HEIGHT;

/// Master 33.513982 MHz cycles per scanline (`355 * 6 = 2130`).
pub const LINE_CYCLES: i32 = 355 * 6;
/// Master cycles from scanline start to HBlank (`48 + 256 * 6 = 1584`).
pub const HBLANK_CYCLES: i32 = 48 + (256 * 6);
/// Master cycles per standard 263-line frame (`2130 * 263 = 560,190`).
pub const FRAME_CYCLES: i32 = LINE_CYCLES * 263;

/// `EventId::Lcd` sub-event: start of HBlank on `param = line`.
pub const LCD_START_HBLANK: u32 = 0;
/// `EventId::Lcd` sub-event: start of scanline `param = line`.
pub const LCD_START_SCANLINE: u32 = 1;
/// `EventId::Lcd` sub-event: end of frame after `param = total_lines`.
pub const LCD_FINISH_FRAME: u32 = 2;

/// Which physical Nintendo DS screen a layout rectangle displays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DsScreen {
    /// Top LCD screen (`256x192`).
    Top,
    /// Bottom touch LCD screen (`256x192`).
    Bottom,
}

impl DsScreen {
    /// Returns the opposite DS screen (`Top <-> Bottom`).
    #[must_use]
    pub const fn swapped(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }
}

/// Clockwise rotation applied to the composited Nintendo DS canvas (for book-style and portrait games).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScreenRotation {
    /// Standard landscape orientation (`0°`).
    #[default]
    Deg0,
    /// Rotated 90 degrees clockwise (left-handed book mode in Vertical layout).
    Deg90,
    /// Rotated 180 degrees (upside down).
    Deg180,
    /// Rotated 270 degrees clockwise / 90 degrees counter-clockwise (right-handed book mode).
    Deg270,
}

impl ScreenRotation {
    /// Numeric code matching `present.comp` (`0 = 0°`, `1 = 90° CW`, `2 = 180°`, `3 = 270° CW`).
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 1,
            Self::Deg180 => 2,
            Self::Deg270 => 3,
        }
    }

    /// Returns output `(width, height)` after rotating an unrotated `(w, h)` canvas.
    #[must_use]
    pub const fn dimensions(self, w: u32, h: u32) -> (u32, u32) {
        match self {
            Self::Deg0 | Self::Deg180 => (w, h),
            Self::Deg90 | Self::Deg270 => (h, w),
        }
    }

    /// Maps an unrotated pixel `(ux, uy)` in `[0..w) x [0..h)` into the rotated canvas.
    #[inline]
    #[must_use]
    pub const fn rotate_pixel(self, w: u32, h: u32, ux: u32, uy: u32) -> (u32, u32) {
        match self {
            Self::Deg0 => (ux, uy),
            Self::Deg90 => (h - 1 - uy, ux),
            Self::Deg180 => (w - 1 - ux, h - 1 - uy),
            Self::Deg270 => (uy, w - 1 - ux),
        }
    }

    /// Maps a rotated pixel `(rx, ry)` back into the unrotated `[0..w) x [0..h)` canvas,
    /// returning `None` if `(rx, ry)` lies outside the rotated output dimensions.
    #[inline]
    #[must_use]
    pub const fn unrotate_pixel(self, w: u32, h: u32, rx: i32, ry: i32) -> Option<(i32, i32)> {
        let (rw, rh) = self.dimensions(w, h);
        if rx < 0 || ry < 0 || rx >= rw as i32 || ry >= rh as i32 {
            return None;
        }
        Some(match self {
            Self::Deg0 => (rx, ry),
            Self::Deg90 => (ry, h as i32 - 1 - rx),
            Self::Deg180 => (w as i32 - 1 - rx, h as i32 - 1 - ry),
            Self::Deg270 => (w as i32 - 1 - ry, rx),
        })
    }
}

/// One placed DS screen rectangle inside a composited output layout (in logical base pixels).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenPlacement {
    /// Which DS screen this rectangle shows.
    pub screen: DsScreen,
    /// Left coordinate in logical base pixels.
    pub x: u32,
    /// Top coordinate in logical base pixels.
    pub y: u32,
    /// Width in logical base pixels.
    pub w: u32,
    /// Height in logical base pixels.
    pub h: u32,
}

/// Dual-screen presentation layout for frontends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ScreenLayout {
    /// Top screen stacked above bottom screen (default DS layout).
    #[default]
    Vertical,
    /// Top screen on the left, bottom screen on the right.
    Horizontal,
    /// Large 3x top screen on the left, both small top and bottom screens stacked on the right (16:9 at gap 0).
    HybridTop,
    /// Large 3x bottom screen on the left, both small top and bottom screens stacked on the right (16:9 at gap 0).
    HybridBottom,
    /// Only the top screen.
    TopOnly,
    /// Only the bottom (touch) screen.
    BottomOnly,
}

impl ScreenLayout {
    /// Returns `(width, height)` in base logical pixels of the composited output for `gap` pixels between screens.
    #[must_use]
    pub const fn dimensions(self, gap: u32) -> (u32, u32) {
        let w = SCREEN_WIDTH as u32;
        let h = SCREEN_HEIGHT as u32;
        match self {
            Self::Vertical => (w, h * 2 + gap),
            Self::Horizontal => (w * 2 + gap, h),
            Self::HybridTop | Self::HybridBottom => (w * 4 + gap, h * 3),
            Self::TopOnly | Self::BottomOnly => (w, h),
        }
    }

    /// Returns the integer multiplier mapping base logical layout coordinates to output pixel coordinates
    /// for a given internal 3D `render_scale` (`1..=8`).
    ///
    /// For standard layouts this equals `render_scale` (`1:1` with each `256*S x 192*S` screen).
    /// For Hybrid layouts (whose base large screen is already `3x` = `768x576`), this uses
    /// `render_scale.div_ceil(3)` so `1x..3x` outputs `1024x576`, `4x..6x` outputs `2048x1152`,
    /// and `7x..8x` outputs `3072x1728`.
    #[must_use]
    pub const fn output_scale(self, render_scale: u32) -> u32 {
        let s = if render_scale == 0 { 1 } else { render_scale };
        match self {
            Self::HybridTop | Self::HybridBottom => s.div_ceil(3),
            _ => s,
        }
    }

    /// Returns `(width, height)` in base logical pixels after applying `rotation`.
    #[must_use]
    pub const fn dimensions_rotated(self, gap: u32, rotation: ScreenRotation) -> (u32, u32) {
        let (w, h) = self.dimensions(gap);
        rotation.dimensions(w, h)
    }

    /// Returns `(width, height)` in output pixels for `gap` and internal 3D `render_scale`.
    #[must_use]
    pub const fn dimensions_scaled(self, gap: u32, render_scale: u32) -> (u32, u32) {
        let (bw, bh) = self.dimensions(gap);
        let mult = self.output_scale(render_scale);
        (bw * mult, bh * mult)
    }

    /// Returns `(width, height)` in output pixels for `gap`, `render_scale`, and `rotation`.
    #[must_use]
    pub const fn dimensions_scaled_rotated(
        self,
        gap: u32,
        render_scale: u32,
        rotation: ScreenRotation,
    ) -> (u32, u32) {
        let (w, h) = self.dimensions_scaled(gap, render_scale);
        rotation.dimensions(w, h)
    }

    /// Returns the placed screen rectangles (in base logical coordinates) for this layout and `gap`.
    #[must_use]
    pub const fn placements(self, gap: u32) -> [Option<ScreenPlacement>; 3] {
        self.placements_swapped(gap, false)
    }

    /// Returns the placed screen rectangles, swapping `Top <-> Bottom` when `swap_screens` is true.
    #[must_use]
    pub const fn placements_swapped(
        self,
        gap: u32,
        swap_screens: bool,
    ) -> [Option<ScreenPlacement>; 3] {
        let top = if swap_screens { DsScreen::Bottom } else { DsScreen::Top };
        let bot = if swap_screens { DsScreen::Top } else { DsScreen::Bottom };
        let w = SCREEN_WIDTH as u32;
        let h = SCREEN_HEIGHT as u32;
        match self {
            Self::Vertical => [
                Some(ScreenPlacement { screen: top, x: 0, y: 0, w, h }),
                Some(ScreenPlacement { screen: bot, x: 0, y: h + gap, w, h }),
                None,
            ],
            Self::Horizontal => [
                Some(ScreenPlacement { screen: top, x: 0, y: 0, w, h }),
                Some(ScreenPlacement { screen: bot, x: w + gap, y: 0, w, h }),
                None,
            ],
            Self::HybridTop | Self::HybridBottom => {
                let primary = match self {
                    Self::HybridBottom => bot,
                    _ => top,
                };
                let small_gap = if gap > h { h } else { gap };
                let stack_h = h * 2 + small_gap;
                let y0 = (h * 3 - stack_h) / 2;
                let rx = w * 3 + gap;
                [
                    Some(ScreenPlacement { screen: primary, x: 0, y: 0, w: w * 3, h: h * 3 }),
                    Some(ScreenPlacement { screen: top, x: rx, y: y0, w, h }),
                    Some(ScreenPlacement { screen: bot, x: rx, y: y0 + h + small_gap, w, h }),
                ]
            }
            Self::TopOnly => [Some(ScreenPlacement { screen: top, x: 0, y: 0, w, h }), None, None],
            Self::BottomOnly => {
                [Some(ScreenPlacement { screen: bot, x: 0, y: 0, w, h }), None, None]
            }
        }
    }

    /// Maps a pixel coordinate `(px, py)` inside a 1x composited output image to
    /// bottom-screen touch coordinates `(0..=255, 0..=191)`, or `None` if outside
    /// any bottom-screen rectangle.
    #[must_use]
    pub fn map_touch_pixel(self, gap: u32, px: i32, py: i32) -> Option<(u8, u8)> {
        self.map_touch_pixel_scaled(gap, 1, px, py)
    }

    /// Maps a pixel coordinate `(px, py)` inside a scaled composited output image
    /// (with dimensions [`Self::dimensions_scaled`]) to bottom-screen touch coordinates
    /// `(0..=255, 0..=191)`, supporting both big and small bottom screens in Hybrid layouts.
    #[must_use]
    pub fn map_touch_pixel_scaled(
        self,
        gap: u32,
        render_scale: u32,
        px: i32,
        py: i32,
    ) -> Option<(u8, u8)> {
        self.map_touch_pixel_transformed(gap, render_scale, ScreenRotation::Deg0, false, px, py)
    }

    /// Maps a pixel coordinate `(rx, ry)` inside a scaled, rotated, and optionally screen-swapped
    /// composited output image (dimensions [`Self::dimensions_scaled_rotated`]) to DS bottom-screen
    /// touch coordinates `(0..=255, 0..=191)`.
    #[must_use]
    pub fn map_touch_pixel_transformed(
        self,
        gap: u32,
        render_scale: u32,
        rotation: ScreenRotation,
        swap_screens: bool,
        rx: i32,
        ry: i32,
    ) -> Option<(u8, u8)> {
        let (unrot_w, unrot_h) = self.dimensions_scaled(gap, render_scale);
        let (px, py) = rotation.unrotate_pixel(unrot_w, unrot_h, rx, ry)?;
        let mult = self.output_scale(render_scale) as i32;
        for placement in self.placements_swapped(gap, swap_screens).into_iter().flatten() {
            if placement.screen != DsScreen::Bottom {
                continue;
            }
            let x0 = placement.x as i32 * mult;
            let y0 = placement.y as i32 * mult;
            let rw = placement.w as i32 * mult;
            let rh = placement.h as i32 * mult;
            if px >= x0 && px < x0 + rw && py >= y0 && py < y0 + rh {
                let tx = ((px - x0) * SCREEN_WIDTH as i32) / rw;
                let ty = ((py - y0) * SCREEN_HEIGHT as i32) / rh;
                return Some((tx.clamp(0, 255) as u8, ty.clamp(0, 191) as u8));
            }
        }
        None
    }
}

/// Side effects emitted by GPU scanline / FIFO events for `Bus` to dispatch.
#[derive(Clone, Copy, Debug, Default)]
pub struct GpuAction {
    /// ARM9 IRQs to raise (bit 0 = VBlank, bit 1 = HBlank, bit 2 = VCount).
    pub irqs_arm9: u32,
    /// ARM7 IRQs to raise (bit 0 = VBlank, bit 1 = HBlank, bit 2 = VCount).
    pub irqs_arm7: u32,
    /// Bitmask of ARM9 DMA modes to check (`1 << mode`, modes 1..=4).
    pub check_dma9: u8,
    /// Bitmask of ARM9 DMA modes to stop (`1 << mode`, modes 3..=4).
    pub stop_dma9: u8,
    /// Trigger ARM7 VBlank DMA (mode `0x11`).
    pub check_dma7_vblank: bool,
    /// Next `EventId::Lcd` event: `(relative, delay, sub_func, param)`.
    pub schedule_lcd: Option<(bool, i32, u32, u32)>,
    /// Next `EventId::DisplayFifo` event: `(relative, delay, x)`.
    pub schedule_disp_fifo: Option<(bool, i32, u32)>,
}

#[inline(always)]
pub(crate) const fn expand_6bit_to_rgba(c: u32) -> u32 {
    let rgb = c & 0x003F_3F3F;
    ((rgb << 2) | ((rgb >> 4) & 0x0003_0303)) | 0xFF00_0000
}

fn apply_master_brightness(regval: u16, line: &mut [u32; SCREEN_WIDTH]) {
    let mode = regval >> 14;
    let factor = u32::from((regval & 0x1F).min(16));
    if factor == 0 {
        return;
    }
    if mode == 1 {
        for px in line.iter_mut() {
            *px = color_brightness_up(*px, factor, 0x0);
        }
    } else if mode == 2 {
        for px in line.iter_mut() {
            *px = color_brightness_down(*px, factor, 0xF);
        }
    }
}

#[inline(always)]
fn master_brightness_active(regval: u16) -> bool {
    let mode = regval >> 14;
    (mode == 1 || mode == 2) && (regval & 0x1F) != 0
}

#[inline]
fn expand_scanline_rgba(src: &[u32; SCREEN_WIDTH], dst: &mut [u32]) {
    for (d, &s) in dst[..SCREEN_WIDTH].iter_mut().zip(src.iter()) {
        *d = expand_6bit_to_rgba(s);
    }
}

/// Top-level Nintendo DS GPU subsystem.
#[derive(Clone)]
pub struct Gpu {
    /// VRAM banks A-I, Palette RAM, OAM, mappings, and coherent flat mirrors.
    pub vram: Vram,
    /// 2D Engine A (typically top screen when `POWCNT1` bit 15 is set).
    pub gpu2d_a: Gpu2d,
    /// 2D Engine B.
    pub gpu2d_b: Gpu2d,
    /// 3D Geometry Engine.
    pub gpu3d: Gpu3d,
    /// Software 3D rasterizer (implements [`Gpu3dRenderer`]).
    pub rend3d: SoftRenderer3d,

    /// `DISPSTAT` registers for ARM9 (`[0]`) and ARM7 (`[1]`).
    pub disp_stat: [u16; 2],
    /// `VMatch` targets decoded from `DISPSTAT`.
    pub v_match: [u16; 2],
    /// Current `VCOUNT` register (0..=262, or up to 511 if overridden).
    pub v_count: u16,
    pub(crate) v_count_override: bool,
    pub(crate) next_v_count: u16,
    /// Total scanlines rendered in the most recently finished frame.
    pub total_scanlines: u32,

    /// Engine A `MASTER_BRIGHT` (`0x0400006C`).
    pub master_brightness_a: u16,
    /// Engine B `MASTER_BRIGHT` (`0x0400106C`).
    pub master_brightness_b: u16,

    /// `DISPCAPCNT` (`0x04000064`).
    pub capture_cnt: u32,
    pub(crate) capture_enable: bool,

    pub(crate) disp_fifo: [u16; 16],
    pub(crate) disp_fifo_read_ptr: usize,
    pub(crate) disp_fifo_write_ptr: usize,
    pub(crate) disp_fifo_buffer: [u16; 256],
    pub(crate) run_fifo: bool,

    /// Latched `POWCNT1` bit 0 (LCD screens powered on).
    pub screens_enabled: bool,
    /// `POWCNT1` bit 15 (`true` => Engine A on top, Engine B on bottom).
    pub screen_swap: bool,

    // Double-buffered 256x192 RGBA8 framebuffers: `[buf_idx][0 = top, 1 = bottom]`.
    pub(crate) framebuffers: [[Box<[u32; SCREEN_PIXELS]>; 2]; 2],
    pub(crate) back_buffer: usize,
    // Temporary 18-bit line scratchpad for Engine A / B before 8-bit expansion.
    scratch_a: [u32; SCREEN_WIDTH],
    scratch_b: [u32; SCREEN_WIDTH],
    // Lazily allocated layered 2D frame packet used only when a hardware backend is active.
    hw_frame: Option<Box<HwFrame2d>>,
    hw_frame_finished: bool,
}

impl Default for Gpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Gpu {
    /// Allocates and resets a new Nintendo DS GPU subsystem.
    #[must_use]
    pub fn new() -> Self {
        let mut gpu = Self {
            vram: Vram::new(),
            gpu2d_a: Gpu2d::new(0),
            gpu2d_b: Gpu2d::new(1),
            gpu3d: Gpu3d::new(),
            rend3d: SoftRenderer3d::new(),
            disp_stat: [0; 2],
            v_match: [0; 2],
            v_count: 0,
            v_count_override: false,
            next_v_count: 0,
            total_scanlines: 0,
            master_brightness_a: 0,
            master_brightness_b: 0,
            capture_cnt: 0,
            capture_enable: false,
            disp_fifo: [0; 16],
            disp_fifo_read_ptr: 0,
            disp_fifo_write_ptr: 0,
            disp_fifo_buffer: [0; 256],
            run_fifo: false,
            screens_enabled: false,
            screen_swap: false,
            framebuffers: [
                [
                    vec![0xFF00_0000u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap(),
                    vec![0xFF00_0000u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap(),
                ],
                [
                    vec![0xFF00_0000u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap(),
                    vec![0xFF00_0000u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap(),
                ],
            ],
            back_buffer: 0,
            scratch_a: [0; SCREEN_WIDTH],
            scratch_b: [0; SCREEN_WIDTH],
            hw_frame: None,
            hw_frame_finished: false,
        };
        gpu.reset();
        gpu
    }

    /// Resets all GPU engines, VRAM, registers, and framebuffers.
    pub fn reset(&mut self) {
        self.vram.reset();
        self.gpu2d_a.reset();
        self.gpu2d_b.reset();
        self.gpu3d.reset();
        self.rend3d.reset();

        self.screens_enabled = false;
        self.screen_swap = false;
        self.v_count = 0;
        self.v_count_override = false;
        self.next_v_count = 0;
        self.total_scanlines = 0;
        self.disp_stat = [0; 2];
        self.v_match = [0; 2];
        self.master_brightness_a = 0;
        self.master_brightness_b = 0;
        self.capture_cnt = 0;
        self.capture_enable = false;
        self.disp_fifo.fill(0);
        self.disp_fifo_read_ptr = 0;
        self.disp_fifo_write_ptr = 0;
        self.disp_fifo_buffer.fill(0);
        self.run_fifo = false;
        self.back_buffer = 0;
        for pair in &mut self.framebuffers {
            pair[0].fill(0xFF00_0000);
            pair[1].fill(0xFF00_0000);
        }
        if let Some(hw_frame) = self.hw_frame.as_mut() {
            hw_frame.reset();
        }
        self.hw_frame_finished = false;
    }

    /// Updates `POWCNT1` GPU enable and screen-swap bits.
    pub fn set_power_cnt(&mut self, val: u32) {
        self.gpu2d_a.set_enabled((val & (1 << 1)) != 0);
        self.gpu2d_b.set_enabled((val & (1 << 9)) != 0);
        self.gpu3d.set_enabled((val & (1 << 3)) != 0, (val & (1 << 2)) != 0);
        self.screen_swap = (val & (1 << 15)) != 0;
    }

    /// Writes `DISPSTAT` for ARM9 (`cpu = 0`) or ARM7 (`cpu = 1`).
    pub fn set_disp_stat(&mut self, cpu: usize, val: u16, mask: u16) {
        const RO_MASK: u16 = 0x0047;
        let v = val & (mask & !RO_MASK);
        self.disp_stat[cpu] &= !mask | RO_MASK;
        self.disp_stat[cpu] |= v;
        self.v_match[cpu] = (self.disp_stat[cpu] >> 8) | ((self.disp_stat[cpu] & 0x80) << 1);
    }

    /// Writes `VCOUNT` (delayed until the next scanline start).
    pub fn set_vcount(&mut self, val: u16, mask: u16) {
        let v = val & mask & 0x1FF;
        self.next_v_count = (self.next_v_count & !mask) | (v & mask);
        self.gpu3d.abort_frame = true;
        self.v_count_override = true;
    }

    /// Writes a 32-bit word (two 16-bit pixels) to `DISP_MMEM_FIFO` (`0x04000068`).
    pub fn write_disp_fifo(&mut self, val: u32) {
        self.disp_fifo[self.disp_fifo_write_ptr] = (val & 0xFFFF) as u16;
        self.disp_fifo_write_ptr = (self.disp_fifo_write_ptr + 1) & 0xF;
        self.disp_fifo[self.disp_fifo_write_ptr] = (val >> 16) as u16;
        self.disp_fifo_write_ptr = (self.disp_fifo_write_ptr + 1) & 0xF;
    }

    fn uses_display_fifo(&self) -> bool {
        if ((self.gpu2d_a.disp_cnt >> 16) & 0x3) == 3 {
            return true;
        }
        if (self.capture_cnt & (1 << 25)) != 0 && ((self.capture_cnt >> 29) & 0x3) != 0 {
            return true;
        }
        false
    }

    fn sample_display_fifo(&mut self, offset: usize, num: usize) {
        for i in 0..num {
            let val = self.disp_fifo[self.disp_fifo_read_ptr];
            self.disp_fifo_read_ptr = (self.disp_fifo_read_ptr + 1) & 0xF;
            self.disp_fifo_buffer[offset + i] = val;
        }
    }

    /// Handles `EventId::DisplayFifo` callback for horizontal pixel position `x`.
    pub fn display_fifo(&mut self, x: u32) -> GpuAction {
        let mut act = GpuAction::default();
        if x > 0 {
            if x == 8 {
                self.sample_display_fifo(0, 5);
            } else {
                self.sample_display_fifo((x - 11) as usize, 8);
            }
        }

        if x < 256 {
            act.check_dma9 |= 1 << 4;
            act.schedule_disp_fifo = Some((true, 6 * 8, x + 8));
        } else {
            self.sample_display_fifo(253, 3);
        }
        act
    }

    fn set_disp_stat_irq(&mut self, cpu: usize, num: u32, act: &mut GpuAction) {
        let irqmask = 1u16 << num;
        let enablemask = 1u16 << (num + 3);
        if (self.disp_stat[cpu] & irqmask) != 0 {
            return;
        }
        self.disp_stat[cpu] |= irqmask;
        if (self.disp_stat[cpu] & enablemask) != 0 {
            if cpu == 0 {
                act.irqs_arm9 |= 1 << num;
            } else {
                act.irqs_arm7 |= 1 << num;
            }
        }
    }

    /// Starts a new frame at scanline 0 (software path).
    pub fn start_frame(&mut self, power_control9: u16, has_disp_fifo_dma: bool) -> GpuAction {
        self.start_frame_with_hw(power_control9, has_disp_fifo_dma, None)
    }

    /// Starts a new frame at scanline 0, optionally driving a hardware graphics backend.
    pub fn start_frame_with_hw<'a>(
        &mut self,
        power_control9: u16,
        has_disp_fifo_dma: bool,
        hw: Option<&mut (dyn HwGraphicsBackend + 'a)>,
    ) -> GpuAction {
        self.screens_enabled = (power_control9 & 1) != 0;
        self.run_fifo = self.uses_display_fifo() || has_disp_fifo_dma;
        self.total_scanlines = 0;
        self.hw_frame_finished = false;
        if hw.is_some() && self.hw_frame.is_none() {
            self.hw_frame = Some(Box::new(HwFrame2d::new()));
        }
        self.start_scanline_with_hw(0, hw)
    }

    /// Handles `LCD_START_SCANLINE` at hardware scanline `line` (software path).
    pub fn start_scanline(&mut self, line: u32) -> GpuAction {
        self.start_scanline_with_hw(line, None)
    }

    /// Handles `LCD_START_SCANLINE` at hardware scanline `line`, optionally using a hardware backend.
    pub fn start_scanline_with_hw<'a>(
        &mut self,
        line: u32,
        hw: Option<&mut (dyn HwGraphicsBackend + 'a)>,
    ) -> GpuAction {
        let mut act = GpuAction::default();

        self.disp_stat[0] &= !(1 << 1);
        self.disp_stat[1] &= !(1 << 1);

        if line == 0 {
            self.v_count = 0;
        } else {
            self.v_count = (self.v_count + 1) & 0x1FF;
        }

        self.gpu2d_a.update_windows(self.v_count);
        self.gpu2d_b.update_windows(self.v_count);

        if (2..194).contains(&self.v_count) {
            act.check_dma9 |= 1 << 3;
        } else if self.v_count == 194 {
            act.stop_dma9 |= 1 << 3;
        }

        if self.v_count < 192 && self.run_fifo {
            act.schedule_disp_fifo = Some((false, 32, 0));
        }

        if self.v_count == 0 {
            if (self.capture_cnt & (1 << 31)) != 0 {
                self.capture_enable = true;
            }
            if let Some(backend) = hw {
                let hw_frame = self.hw_frame.get_or_insert_with(|| Box::new(HwFrame2d::new()));
                if self.capture_enable {
                    hw_frame.capture = HwCaptureInfo::from_regs(
                        self.capture_cnt,
                        self.gpu2d_a.disp_cnt,
                        &self.vram,
                    );
                    // Only read back 1x 3D pixels when Source A is used (modes 0, 2, 3).
                    if ((self.capture_cnt >> 29) & 0x3) != 1 {
                        if backend.uses_cpu_readback_3d() {
                            self.rend3d.restart_frame();
                            self.rend3d.render_frame(&self.gpu3d, &mut self.vram);
                            self.rend3d.copy_frame_1x(&mut hw_frame.capture_3d_1x);
                        } else {
                            backend.readback_3d_1x(&mut hw_frame.capture_3d_1x);
                        }
                    }
                } else {
                    hw_frame.capture = None;
                }
            }
        } else if self.v_count == 192 {
            self.set_disp_stat_irq(0, 0, &mut act);
            self.set_disp_stat_irq(1, 0, &mut act);

            self.disp_fifo_read_ptr = 0;
            self.disp_fifo_write_ptr = 0;

            if let Some(backend) = hw {
                // Active display (lines 0..191) is complete and `post3d` still holds this
                // frame's 3D image (before VCOUNT 215 renders the next frame's 3D scene).
                if let Some(hw_frame) = self.hw_frame.as_ref() {
                    backend.finish_frame(hw_frame, &self.vram);
                }
                self.hw_frame_finished = true;
            } else {
                self.rend3d.finish_rendering(&self.gpu3d);
            }

            self.disp_stat[0] |= 1 << 0;
            self.disp_stat[1] |= 1 << 0;

            act.stop_dma9 |= 1 << 4;
            act.check_dma9 |= 1 << 1;
            act.check_dma7_vblank = true;

            self.gpu3d.vblank();

            if self.capture_enable {
                self.capture_cnt &= !(1 << 31);
                self.capture_enable = false;
            }
        } else if self.v_count == 262 {
            self.disp_stat[0] &= !(1 << 0);
            self.disp_stat[1] &= !(1 << 0);
        }

        if self.v_count_override {
            self.v_count = self.next_v_count;
            self.v_count_override = false;
        }

        if self.v_count == self.v_match[0] {
            self.set_disp_stat_irq(0, 2, &mut act);
        } else {
            self.disp_stat[0] &= !(1 << 2);
        }

        if self.v_count == self.v_match[1] {
            self.set_disp_stat_irq(1, 2, &mut act);
        } else {
            self.disp_stat[1] &= !(1 << 2);
        }

        act.schedule_lcd = Some((true, HBLANK_CYCLES, LCD_START_HBLANK, line));
        act
    }

    /// Handles `LCD_START_HBLANK` at hardware scanline `line` (software path).
    pub fn start_hblank(&mut self, line: u32) -> GpuAction {
        self.start_hblank_with_hw(line, None)
    }

    /// Handles `LCD_START_HBLANK` at hardware scanline `line`, optionally using a hardware backend.
    pub fn start_hblank_with_hw<'a>(
        &mut self,
        line: u32,
        hw: Option<&mut (dyn HwGraphicsBackend + 'a)>,
    ) -> GpuAction {
        let mut act = GpuAction::default();

        self.disp_stat[0] |= 1 << 1;
        self.disp_stat[1] |= 1 << 1;

        let reset_regs = self.v_count == 262;
        self.gpu2d_a.update_registers_pre_draw(self.v_count, reset_regs);
        self.gpu2d_b.update_registers_pre_draw(self.v_count, reset_regs);

        if self.v_count < 192 {
            if line < 192 {
                if hw.is_some() {
                    self.draw_scanline_hw(line as usize);
                } else {
                    self.draw_scanline(line as usize);
                }
            }
            if line < 191 {
                self.draw_sprites(line + 1);
            }
            act.check_dma9 |= 1 << 2;
        } else if self.v_count == 215 {
            if let Some(backend) = hw {
                let tex_dirty = self.vram.make_texture_coherent();
                backend.render_3d(&self.gpu3d, &self.vram, tex_dirty);
                self.vram.clear_tex_dirty();
            } else {
                self.rend3d.render_frame(&self.gpu3d, &mut self.vram);
            }
        } else if self.v_count == 262 {
            self.draw_sprites(0);
        }

        self.gpu2d_a.update_registers_post_draw(reset_regs);
        self.gpu2d_b.update_registers_post_draw(reset_regs);

        if (self.disp_stat[0] & (1 << 4)) != 0 {
            act.irqs_arm9 |= 1 << 1;
        }
        if (self.disp_stat[1] & (1 << 4)) != 0 {
            act.irqs_arm7 |= 1 << 1;
        }

        let next_func = if self.v_count == 262 || self.v_count == 511 {
            LCD_FINISH_FRAME
        } else {
            LCD_START_SCANLINE
        };
        act.schedule_lcd = Some((true, LINE_CYCLES - HBLANK_CYCLES, next_func, line + 1));
        act
    }

    /// Handles `LCD_FINISH_FRAME`: swaps front/back framebuffers and records scanline count.
    pub fn finish_frame(&mut self, lines: u32) {
        self.finish_frame_with_hw(lines, None);
    }

    /// Handles `LCD_FINISH_FRAME`, optionally finalizing a frame on a hardware graphics backend.
    pub fn finish_frame_with_hw<'a>(
        &mut self,
        lines: u32,
        hw: Option<&mut (dyn HwGraphicsBackend + 'a)>,
    ) {
        self.back_buffer ^= 1;
        self.total_scanlines = lines;
        if let Some(backend) = hw {
            if !self.hw_frame_finished
                && let Some(hw_frame) = self.hw_frame.as_ref()
            {
                backend.finish_frame(hw_frame, &self.vram);
            }
            self.hw_frame_finished = false;
            if self.gpu3d.abort_frame {
                self.gpu3d.abort_frame = false;
            }
        } else if self.gpu3d.abort_frame {
            self.rend3d.restart_frame();
            self.gpu3d.abort_frame = false;
        }
    }

    fn draw_sprites(&mut self, line: u32) {
        self.gpu2d_a.draw_sprites(line, &mut self.vram);
        self.gpu2d_b.draw_sprites(line, &mut self.vram);
    }

    fn draw_scanline(&mut self, dst_line: usize) {
        let vline = usize::from(self.v_count);
        let dst_off = dst_line * SCREEN_WIDTH;
        let (idx_a, idx_b) = if self.screen_swap { (0, 1) } else { (1, 0) };
        let back = self.back_buffer;

        if vline < 192 {
            let line_3d = self.rend3d.get_line(&self.gpu3d, vline);
            self.gpu2d_a.draw_scanline(vline as u32, &mut self.vram, Some(line_3d));
            self.gpu2d_b.draw_scanline(vline as u32, &mut self.vram, None);

            if self.screens_enabled {
                let disp_a = (self.gpu2d_a.disp_cnt >> 16) & 0x3;
                if disp_a == 1 && !master_brightness_active(self.master_brightness_a) {
                    expand_scanline_rgba(
                        &self.gpu2d_a.output_line,
                        &mut self.framebuffers[back][idx_a][dst_off..dst_off + SCREEN_WIDTH],
                    );
                } else {
                    self.draw_scanline_a(vline);
                    expand_scanline_rgba(
                        &self.scratch_a,
                        &mut self.framebuffers[back][idx_a][dst_off..dst_off + SCREEN_WIDTH],
                    );
                }

                let disp_b = (self.gpu2d_b.disp_cnt >> 16) & 0x1;
                if disp_b != 0 && !master_brightness_active(self.master_brightness_b) {
                    expand_scanline_rgba(
                        &self.gpu2d_b.output_line,
                        &mut self.framebuffers[back][idx_b][dst_off..dst_off + SCREEN_WIDTH],
                    );
                } else {
                    self.draw_scanline_b();
                    expand_scanline_rgba(
                        &self.scratch_b,
                        &mut self.framebuffers[back][idx_b][dst_off..dst_off + SCREEN_WIDTH],
                    );
                }
            } else {
                self.framebuffers[back][idx_a][dst_off..dst_off + SCREEN_WIDTH].fill(0xFF00_0000);
                self.framebuffers[back][idx_b][dst_off..dst_off + SCREEN_WIDTH].fill(0xFF00_0000);
            }

            if self.capture_enable {
                let line_3d_copy = *self.rend3d.get_line(&self.gpu3d, vline);
                self.do_capture(vline, &line_3d_copy);
            }
        } else if self.screens_enabled {
            self.framebuffers[back][idx_a][dst_off..dst_off + SCREEN_WIDTH].fill(0xFFFF_FFFF);
            self.framebuffers[back][idx_b][dst_off..dst_off + SCREEN_WIDTH].fill(0xFFFF_FFFF);
        } else {
            self.framebuffers[back][idx_a][dst_off..dst_off + SCREEN_WIDTH].fill(0xFF00_0000);
            self.framebuffers[back][idx_b][dst_off..dst_off + SCREEN_WIDTH].fill(0xFF00_0000);
        }
    }

    fn draw_scanline_hw(&mut self, dst_line: usize) {
        let vline = usize::from(self.v_count);
        let dst_off = dst_line * SCREEN_WIDTH;
        let hw = self.hw_frame.get_or_insert_with(|| Box::new(HwFrame2d::new()));

        if vline >= 192 {
            let fill = if self.screens_enabled { 0x003F_3F3F } else { 0 };
            hw.engine_a_no3d[dst_off..dst_off + SCREEN_WIDTH].fill(fill);
            hw.engine_a_3d_info[dst_off..dst_off + SCREEN_WIDTH].fill(INFO_MODE_NONE);
            hw.engine_b[dst_off..dst_off + SCREEN_WIDTH].fill(fill);
            hw.scanlines[dst_line] = ScanlineMeta {
                bg0_hofs: BG0_HOFS_DISABLED,
                blend_cnt: 0,
                eva_evb_evy: 0,
                master_bright_a: 0,
                master_bright_b: 0,
                disp_flags: u32::from(self.screens_enabled)
                    | (u32::from(self.screen_swap) << 1)
                    | (0xF << 8)
                    | (0xF << 12),
                cap_b_offset: 0,
                reserved: 0,
            };
            return;
        }

        let mut no3d_line = [0u32; SCREEN_WIDTH];
        let mut info_line = [0u32; SCREEN_WIDTH];
        let mut eng_b_line = [0u32; SCREEN_WIDTH];

        self.gpu2d_a.draw_scanline_hw(vline as u32, &mut self.vram, &mut no3d_line, &mut info_line);
        let cap_b = self.gpu2d_b.draw_scanline_b_hw(vline as u32, &mut self.vram, &mut eng_b_line);

        let disp_a = (self.gpu2d_a.disp_cnt >> 16) & 0x3;
        let disp_b = (self.gpu2d_b.disp_cnt >> 16) & 0x1;

        let mut lcdc_bank_a = 0xFu32;
        let mut master_bright_a = 0u32;
        let mut master_bright_b = 0u32;
        let mut cap_bank_b = 0xFu32;
        let mut cap_b_offset = 0u32;

        if self.screens_enabled {
            match disp_a {
                0 => {
                    no3d_line.fill(0x003F_3F3F);
                    info_line.fill(INFO_MODE_NONE);
                }
                1 => {
                    master_bright_a = u32::from(self.master_brightness_a);
                }
                2 => {
                    let bank = ((self.gpu2d_a.disp_cnt >> 18) & 0x3) as usize;
                    if (self.vram.map_lcdc & (1 << bank)) != 0 {
                        lcdc_bank_a = bank as u32;
                        let base = vline * 512;
                        let mem = &self.vram.banks[bank];
                        for (i, slot) in no3d_line.iter_mut().enumerate() {
                            let off = base + i * 2;
                            let color = u16::from_le_bytes([mem[off], mem[off + 1]]);
                            let r = u32::from(color & 0x001F) << 1;
                            let g = u32::from(color & 0x03E0) >> 4;
                            let b = u32::from(color & 0x7C00) >> 9;
                            *slot = r | (g << 8) | (b << 16);
                        }
                    } else {
                        no3d_line.fill(0);
                    }
                    info_line.fill(INFO_MODE_NONE);
                    master_bright_a = u32::from(self.master_brightness_a);
                }
                _ => {
                    for (i, slot) in no3d_line.iter_mut().enumerate() {
                        let color = self.disp_fifo_buffer[i];
                        let r = u32::from(color & 0x001F) << 1;
                        let g = u32::from(color & 0x03E0) >> 4;
                        let b = u32::from(color & 0x7C00) >> 9;
                        *slot = r | (g << 8) | (b << 16);
                    }
                    info_line.fill(INFO_MODE_NONE);
                    master_bright_a = u32::from(self.master_brightness_a);
                }
            }

            if disp_b == 0 {
                eng_b_line.fill(0x003F_3F3F);
            } else {
                master_bright_b = u32::from(self.master_brightness_b);
                if let Some((bank, off)) = cap_b {
                    cap_bank_b = u32::from(bank);
                    cap_b_offset = off;
                }
            }
        } else {
            no3d_line.fill(0);
            info_line.fill(INFO_MODE_NONE);
            eng_b_line.fill(0);
        }

        let bg0_hofs = if self.gpu3d.abort_frame {
            BG0_HOFS_DISABLED
        } else {
            let x = i32::from(self.gpu3d.render_x_pos & 0x01FF);
            if (x & 0x100) != 0 { x - 512 } else { x }
        };

        let meta = ScanlineMeta {
            bg0_hofs,
            blend_cnt: u32::from(self.gpu2d_a.blend_cnt),
            eva_evb_evy: u32::from(self.gpu2d_a.eva)
                | (u32::from(self.gpu2d_a.evb) << 8)
                | (u32::from(self.gpu2d_a.evy) << 16),
            master_bright_a,
            master_bright_b,
            disp_flags: u32::from(self.screens_enabled)
                | (u32::from(self.screen_swap) << 1)
                | (disp_a << 2)
                | (disp_b << 4)
                | (lcdc_bank_a << 8)
                | (cap_bank_b << 12),
            cap_b_offset,
            reserved: 0,
        };

        let hw = self.hw_frame.as_mut().unwrap();
        hw.engine_a_no3d[dst_off..dst_off + SCREEN_WIDTH].copy_from_slice(&no3d_line);
        hw.engine_a_3d_info[dst_off..dst_off + SCREEN_WIDTH].copy_from_slice(&info_line);
        hw.engine_b[dst_off..dst_off + SCREEN_WIDTH].copy_from_slice(&eng_b_line);
        hw.scanlines[dst_line] = meta;

        if self.capture_enable {
            let mut line_3d = [0u32; SCREEN_WIDTH];
            if bg0_hofs != BG0_HOFS_DISABLED {
                let row = vline * SCREEN_WIDTH;
                for (x, dst) in line_3d.iter_mut().enumerate() {
                    let sx = x as i32 + bg0_hofs;
                    if (0..SCREEN_WIDTH as i32).contains(&sx) {
                        *dst = hw.capture_3d_1x[row + sx as usize];
                    }
                }
            }
            if (self.capture_cnt & (1 << 24)) == 0 {
                // Capture Source A = Engine A 2D+3D: reconstruct 1x scanline for VRAM write.
                for x in 0..SCREEN_WIDTH {
                    let c = HwFrame2d::compose_engine_a_pixel(
                        no3d_line[x],
                        info_line[x],
                        line_3d[x],
                        &meta,
                    );
                    self.gpu2d_a.output_line[x] = c | 0xFF00_0000;
                }
            }
            self.do_capture(vline, &line_3d);
        }
    }

    fn draw_scanline_a(&mut self, line: usize) {
        let dispcnt = self.gpu2d_a.disp_cnt;
        match (dispcnt >> 16) & 0x3 {
            0 => {
                self.scratch_a.fill(0x003F_3F3F);
                return;
            }
            1 => {
                self.scratch_a.copy_from_slice(&self.gpu2d_a.output_line);
            }
            2 => {
                let bank = ((dispcnt >> 18) & 0x3) as usize;
                if (self.vram.map_lcdc & (1 << bank)) != 0 {
                    let base = line * 512;
                    let mem = &self.vram.banks[bank];
                    for (i, slot) in self.scratch_a.iter_mut().enumerate() {
                        let off = base + i * 2;
                        let color = u16::from_le_bytes([mem[off], mem[off + 1]]);
                        let r = u32::from(color & 0x001F) << 1;
                        let g = u32::from(color & 0x03E0) >> 4;
                        let b = u32::from(color & 0x7C00) >> 9;
                        *slot = r | (g << 8) | (b << 16);
                    }
                } else {
                    self.scratch_a.fill(0);
                }
            }
            _ => {
                for i in 0..SCREEN_WIDTH {
                    let color = self.disp_fifo_buffer[i];
                    let r = u32::from(color & 0x001F) << 1;
                    let g = u32::from(color & 0x03E0) >> 4;
                    let b = u32::from(color & 0x7C00) >> 9;
                    self.scratch_a[i] = r | (g << 8) | (b << 16);
                }
            }
        }
        apply_master_brightness(self.master_brightness_a, &mut self.scratch_a);
    }

    fn draw_scanline_b(&mut self) {
        let dispcnt = self.gpu2d_b.disp_cnt;
        if ((dispcnt >> 16) & 0x1) == 0 {
            self.scratch_b.fill(0xFF3F_3F3F);
            return;
        }
        self.scratch_b.copy_from_slice(&self.gpu2d_b.output_line);
        apply_master_brightness(self.master_brightness_b, &mut self.scratch_b);
    }

    fn do_capture(&mut self, line: usize, line_3d: &[u32; 256]) {
        let cap = self.capture_cnt;
        let sz = ((cap >> 20) & 0x3) as usize;
        let (width, height) = if sz == 0 { (128, 128) } else { (256, 64 * sz) };
        if line >= height {
            return;
        }

        let dstbank = ((cap >> 16) & 0x3) as usize;
        if (self.vram.map_lcdc & (1 << dstbank)) == 0 {
            return;
        }

        let dst_px = ((((cap >> 18) & 0x3) as usize) << 14) + line * width;
        let dst_byte_off = (dst_px & 0xFFFF) * 2;

        let src_a: &[u32; 256] =
            if (cap & (1 << 24)) != 0 { line_3d } else { &self.gpu2d_a.output_line };

        let mut src_b_buf = [0u16; 256];
        let has_src_b = if (cap & (1 << 25)) != 0 {
            src_b_buf[..width].copy_from_slice(&self.disp_fifo_buffer[..width]);
            true
        } else {
            let dispcnt = self.gpu2d_a.disp_cnt;
            let srcbank = ((dispcnt >> 18) & 0x3) as usize;
            if (self.vram.map_lcdc & (1 << srcbank)) != 0 {
                let mut offset = line * 256;
                if ((dispcnt >> 16) & 0x3) != 2 {
                    offset += (((cap >> 26) & 0x3) as usize) << 14;
                }
                let base = (offset & 0xFFFF) * 2;
                let mem = &self.vram.banks[srcbank];
                for (i, slot) in src_b_buf[..width].iter_mut().enumerate() {
                    let off = (base + i * 2) & 0x1_FFFE;
                    *slot = u16::from_le_bytes([mem[off], mem[off + 1]]);
                }
                true
            } else {
                false
            }
        };

        self.vram.mark_dirty(dstbank, dst_byte_off);
        let dst_mem = &mut self.vram.banks[dstbank];

        match (cap >> 29) & 0x3 {
            0 => {
                for (i, &val) in src_a[..width].iter().enumerate() {
                    let r = (val >> 1) & 0x1F;
                    let g = (val >> 9) & 0x1F;
                    let b = (val >> 17) & 0x1F;
                    let a = if (val >> 24) != 0 { 0x8000 } else { 0 };
                    let out = (r | (g << 5) | (b << 10) | a) as u16;
                    let off = dst_byte_off + i * 2;
                    dst_mem[off..off + 2].copy_from_slice(&out.to_le_bytes());
                }
            }
            1 => {
                if has_src_b {
                    for (i, &val) in src_b_buf[..width].iter().enumerate() {
                        let off = dst_byte_off + i * 2;
                        dst_mem[off..off + 2].copy_from_slice(&val.to_le_bytes());
                    }
                } else {
                    dst_mem[dst_byte_off..dst_byte_off + width * 2].fill(0);
                }
            }
            _ => {
                let eva = (cap & 0x1F).min(16);
                let evb = ((cap >> 8) & 0x1F).min(16);
                if has_src_b {
                    for i in 0..width {
                        let val = src_a[i];
                        let ra = (val >> 1) & 0x1F;
                        let ga = (val >> 9) & 0x1F;
                        let ba = (val >> 17) & 0x1F;
                        let aa = u32::from((val >> 24) != 0);

                        let vb = u32::from(src_b_buf[i]);
                        let rb = vb & 0x1F;
                        let gb = (vb >> 5) & 0x1F;
                        let bb = (vb >> 10) & 0x1F;
                        let ab = vb >> 15;

                        let rd = (((ra * aa * eva) + (rb * ab * evb) + 8) >> 4).min(0x1F);
                        let gd = (((ga * aa * eva) + (gb * ab * evb) + 8) >> 4).min(0x1F);
                        let bd = (((ba * aa * eva) + (bb * ab * evb) + 8) >> 4).min(0x1F);
                        let ad = (if eva > 0 { aa } else { 0 }) | (if evb > 0 { ab } else { 0 });

                        let out = (rd | (gd << 5) | (bd << 10) | (ad << 15)) as u16;
                        let off = dst_byte_off + i * 2;
                        dst_mem[off..off + 2].copy_from_slice(&out.to_le_bytes());
                    }
                } else {
                    for (i, &val) in src_a[..width].iter().enumerate() {
                        let ra = (val >> 1) & 0x1F;
                        let ga = (val >> 9) & 0x1F;
                        let ba = (val >> 17) & 0x1F;
                        let aa = u32::from((val >> 24) != 0);

                        let rd = ((ra * aa * eva) + 8) >> 4;
                        let gd = ((ga * aa * eva) + 8) >> 4;
                        let bd = ((ba * aa * eva) + 8) >> 4;
                        let ad = if eva > 0 { aa } else { 0 };

                        let out = (rd | (gd << 5) | (bd << 10) | (ad << 15)) as u16;
                        let off = dst_byte_off + i * 2;
                        dst_mem[off..off + 2].copy_from_slice(&out.to_le_bytes());
                    }
                }
            }
        }
    }

    // ---- Engine A register wrappers (forwarding BG0HOFS to GPU3D) ----

    /// Writes an 8-bit Engine A 2D register, forwarding `BG0HOFS` to `Gpu3d::render_x_pos`.
    pub fn write_engine_a_8(&mut self, addr: u32, val: u8) {
        let reg = addr & 0xFFF;
        if reg == 0x010 {
            self.gpu3d.set_render_x_pos(u16::from(val), 0x00FF);
        } else if reg == 0x011 {
            self.gpu3d.set_render_x_pos(u16::from(val) << 8, 0xFF00);
        }
        self.gpu2d_a.write8(addr, val);
    }

    /// Writes a 16-bit Engine A 2D register, forwarding `BG0HOFS` to `Gpu3d::render_x_pos`.
    pub fn write_engine_a_16(&mut self, addr: u32, val: u16) {
        if (addr & 0xFFF) == 0x010 {
            self.gpu3d.set_render_x_pos(val, 0xFFFF);
        }
        self.gpu2d_a.write16(addr, val);
    }

    /// Writes a 32-bit Engine A 2D register, forwarding `BG0HOFS` to `Gpu3d::render_x_pos`.
    pub fn write_engine_a_32(&mut self, addr: u32, val: u32) {
        if (addr & 0xFFF) == 0x010 {
            self.gpu3d.set_render_x_pos((val & 0xFFFF) as u16, 0xFFFF);
        }
        self.gpu2d_a.write32(addr, val);
    }

    // ---- Framebuffer access & compositing ----

    /// Returns the front top-screen 256x192 framebuffer (`RGBA8` packed as `r | g<<8 | b<<16 | 0xFF<<24`).
    #[must_use]
    pub fn framebuffer_top(&self) -> &[u32; SCREEN_PIXELS] {
        let front = self.back_buffer ^ 1;
        &self.framebuffers[front][0]
    }

    /// Returns the front bottom-screen 256x192 framebuffer (`RGBA8` packed as `r | g<<8 | b<<16 | 0xFF<<24`).
    #[must_use]
    pub fn framebuffer_bottom(&self) -> &[u32; SCREEN_PIXELS] {
        let front = self.back_buffer ^ 1;
        &self.framebuffers[front][1]
    }

    /// Composites the front top and bottom framebuffers into an `RGBA8` byte slice
    /// according to `layout` and `gap`. The destination buffer must have length
    /// `width * height * 4` where `(width, height) = layout.dimensions(gap)`.
    pub fn composite_rgba(&self, layout: ScreenLayout, gap: u32, out: &mut [u8]) {
        self.composite_rgba_transformed(layout, gap, ScreenRotation::Deg0, false, out);
    }

    /// Composites the front top and bottom framebuffers into an `RGBA8` byte slice
    /// with optional `rotation` and `swap_screens`. The destination buffer must have length
    /// `width * height * 4` where `(width, height) = layout.dimensions_rotated(gap, rotation)`.
    pub fn composite_rgba_transformed(
        &self,
        layout: ScreenLayout,
        gap: u32,
        rotation: ScreenRotation,
        swap_screens: bool,
        out: &mut [u8],
    ) {
        let (unrot_w, unrot_h) = layout.dimensions(gap);
        let (rot_w, rot_h) = rotation.dimensions(unrot_w, unrot_h);
        debug_assert_eq!(out.len(), (rot_w as usize) * (rot_h as usize) * 4);

        let top = self.framebuffer_top();
        let bot = self.framebuffer_bottom();

        if rotation == ScreenRotation::Deg0 {
            let (first, second) = if swap_screens { (bot, top) } else { (top, bot) };
            let w = unrot_w as usize;
            let gap_u = gap as usize;
            let blit_row = |src: &[u32], dst: &mut [u8]| {
                for (px, chunk) in src.iter().zip(dst.as_chunks_mut::<4>().0) {
                    *chunk = px.to_le_bytes();
                }
            };
            match layout {
                ScreenLayout::Vertical => {
                    let screen_bytes = SCREEN_PIXELS * 4;
                    blit_row(first, &mut out[..screen_bytes]);
                    let bot_start = screen_bytes + gap_u * w * 4;
                    if gap_u > 0 {
                        for chunk in out[screen_bytes..bot_start].as_chunks_mut::<4>().0 {
                            *chunk = [0, 0, 0, 255];
                        }
                    }
                    blit_row(second, &mut out[bot_start..bot_start + screen_bytes]);
                }
                ScreenLayout::Horizontal => {
                    for y in 0..SCREEN_HEIGHT {
                        let row_off = y * w * 4;
                        blit_row(
                            &first[y * SCREEN_WIDTH..(y + 1) * SCREEN_WIDTH],
                            &mut out[row_off..row_off + SCREEN_WIDTH * 4],
                        );
                        if gap_u > 0 {
                            let gstart = row_off + SCREEN_WIDTH * 4;
                            let gend = gstart + gap_u * 4;
                            for chunk in out[gstart..gend].as_chunks_mut::<4>().0 {
                                *chunk = [0, 0, 0, 255];
                            }
                        }
                        let bstart = row_off + (SCREEN_WIDTH + gap_u) * 4;
                        blit_row(
                            &second[y * SCREEN_WIDTH..(y + 1) * SCREEN_WIDTH],
                            &mut out[bstart..bstart + SCREEN_WIDTH * 4],
                        );
                    }
                }
                ScreenLayout::HybridTop | ScreenLayout::HybridBottom => {
                    for chunk in out.as_chunks_mut::<4>().0 {
                        *chunk = [0, 0, 0, 255];
                    }
                    for placement in
                        layout.placements_swapped(gap, swap_screens).into_iter().flatten()
                    {
                        let src = match placement.screen {
                            DsScreen::Top => top,
                            DsScreen::Bottom => bot,
                        };
                        let rx = placement.x as usize;
                        let ry = placement.y as usize;
                        let rw = placement.w as usize;
                        let rh = placement.h as usize;
                        if rw == SCREEN_WIDTH && rh == SCREEN_HEIGHT {
                            for sy in 0..SCREEN_HEIGHT {
                                let dst_off = ((ry + sy) * w + rx) * 4;
                                blit_row(
                                    &src[sy * SCREEN_WIDTH..(sy + 1) * SCREEN_WIDTH],
                                    &mut out[dst_off..dst_off + SCREEN_WIDTH * 4],
                                );
                            }
                        } else {
                            let sx_scale = rw / SCREEN_WIDTH;
                            let sy_scale = rh / SCREEN_HEIGHT;
                            for sy in 0..SCREEN_HEIGHT {
                                let src_row = &src[sy * SCREEN_WIDTH..(sy + 1) * SCREEN_WIDTH];
                                for dy in 0..sy_scale {
                                    let dst_row_off = ((ry + sy * sy_scale + dy) * w + rx) * 4;
                                    let dst_row = &mut out[dst_row_off..dst_row_off + rw * 4];
                                    for (sx, &px) in src_row.iter().enumerate() {
                                        let bytes = px.to_le_bytes();
                                        let x0 = sx * sx_scale * 4;
                                        for dx in 0..sx_scale {
                                            dst_row[x0 + dx * 4..x0 + (dx + 1) * 4]
                                                .copy_from_slice(&bytes);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                ScreenLayout::TopOnly => {
                    blit_row(first, &mut out[..SCREEN_PIXELS * 4]);
                }
                ScreenLayout::BottomOnly => {
                    blit_row(second, &mut out[..SCREEN_PIXELS * 4]);
                }
            }
            return;
        }

        // General rotated path (zero heap allocation, exact for all layouts/gaps/swaps).
        for chunk in out.as_chunks_mut::<4>().0 {
            *chunk = [0, 0, 0, 255];
        }
        let rot_w_u = rot_w as usize;
        for placement in layout.placements_swapped(gap, swap_screens).into_iter().flatten() {
            let src = match placement.screen {
                DsScreen::Top => top,
                DsScreen::Bottom => bot,
            };
            let sx_scale = (placement.w as usize) / SCREEN_WIDTH;
            let sy_scale = (placement.h as usize) / SCREEN_HEIGHT;
            for dy in 0..placement.h {
                let sy = (dy as usize) / sy_scale;
                let src_row = &src[sy * SCREEN_WIDTH..(sy + 1) * SCREEN_WIDTH];
                let uy = placement.y + dy;
                for dx in 0..placement.w {
                    let sx = (dx as usize) / sx_scale;
                    let ux = placement.x + dx;
                    let (rx, ry) = rotation.rotate_pixel(unrot_w, unrot_h, ux, uy);
                    let dst_off = ((ry as usize) * rot_w_u + (rx as usize)) * 4;
                    out[dst_off..dst_off + 4].copy_from_slice(&src_row[sx].to_le_bytes());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_a_backdrop_and_screen_swap() {
        let mut gpu = Gpu::new();
        // Power on LCD + Engine A + Engine B + ScreenSwap (Engine A on top).
        gpu.set_power_cnt((1 << 0) | (1 << 1) | (1 << 9) | (1 << 15));
        // Set Engine A DISPCNT = regular display (mode 0, display mode 1).
        gpu.write_engine_a_32(0x0400_0000, 1 << 16);
        // Set Engine A backdrop palette entry 0 = pure red (0x001F).
        gpu.vram.write_palette16(0, 0x001F);

        // Run through a full frame (start + 263 scanlines + finish).
        let _ = gpu.start_frame(1, false);
        for line in 0..263u32 {
            let _ = gpu.start_hblank(line);
            if line < 262 {
                let _ = gpu.start_scanline(line + 1);
            }
        }
        gpu.finish_frame(263);

        // Engine A is on top (red: r6=0x3E -> r8=0xFB, g=0, b=0, a=0xFF).
        let top_px = gpu.framebuffer_top()[0];
        assert_eq!(top_px & 0xFF, (0x3E << 2) | (0x3E >> 4));
        assert_eq!((top_px >> 8) & 0xFF, 0);
        assert_eq!((top_px >> 16) & 0xFF, 0);
        assert_eq!(top_px >> 24, 0xFF);
        // Engine B display mode 0 (screen off -> white 0xFFFFFFFF).
        assert_eq!(gpu.framebuffer_bottom()[0], 0xFFFF_FFFF);
    }

    #[test]
    fn soft_3d_clear_color_and_triangle_renders_into_engine_a() {
        let mut gpu = Gpu::new();
        // Enable LCD, 2D A, 3D rendering, 3D geometry, screen swap.
        gpu.set_power_cnt((1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 15));
        // Engine A DISPCNT: mode 0, BG0 3D (bit 3), BG0 enable (bit 8), regular display (bit 16).
        gpu.write_engine_a_32(0x0400_0000, (1 << 3) | (1 << 8) | (1 << 16));
        // 3D clear color: solid blue (B=31, alpha=31).
        gpu.gpu3d.write32(0x0400_0350, (31 << 10) | (31 << 16));
        gpu.gpu3d.write32(0x0400_0354, 0x7FFF);

        // Submit one green front-facing triangle covering center via GXCMD ports.
        // Viewport (0, 0, 255, 191)
        gpu.gpu3d.write32(0x0400_0580, (255 << 16) | (191 << 24));
        // Projection = identity, Position = identity
        gpu.gpu3d.write32(0x0400_0440, 0); // MTX_MODE = proj
        gpu.gpu3d.write32(0x0400_0454, 0); // MTX_IDENTITY
        gpu.gpu3d.write32(0x0400_0440, 1); // MTX_MODE = pos
        gpu.gpu3d.write32(0x0400_0454, 0); // MTX_IDENTITY
        // POLYGON_ATTR: render front+back (bits 6,7), opaque alpha=31 (bits 16..20)
        gpu.gpu3d.write32(0x0400_04A4, (3 << 6) | (31 << 16));
        // BEGIN_VTXS: triangles (0)
        gpu.gpu3d.write32(0x0400_0500, 0);
        // COLOR: pure green (31 << 5)
        gpu.gpu3d.write32(0x0400_0480, 31 << 5);
        // VTX_16 in 4.12 fixed point: (-0.5, -0.5, 0), (0.5, -0.5, 0), (0, 0.5, 0)
        gpu.gpu3d.write32(
            0x0400_048C,
            ((-0x0800i16 as u16) as u32) | (((-0x0800i16 as u16) as u32) << 16),
        );
        gpu.gpu3d.write32(0x0400_048C, 0);
        gpu.gpu3d.write32(0x0400_048C, (0x0800u32) | (((-0x0800i16 as u16) as u32) << 16));
        gpu.gpu3d.write32(0x0400_048C, 0);
        gpu.gpu3d.write32(0x0400_048C, 0x0800u32 << 16);
        gpu.gpu3d.write32(0x0400_048C, 0);
        // END_VTXS + SWAP_BUFFERS
        gpu.gpu3d.write32(0x0400_0504, 0);
        gpu.gpu3d.write32(0x0400_0540, 0);

        // Advance Geometry Engine enough cycles to execute all commands.
        let _ = gpu.gpu3d.run(10_000);

        // Frame 1 latches at VBlank (line 192) and renders at line 215; Frame 2 displays it.
        for _ in 0..2 {
            let _ = gpu.start_frame(1, false);
            for line in 0..263u32 {
                let _ = gpu.start_hblank(line);
                if line < 262 {
                    let _ = gpu.start_scanline(line + 1);
                }
            }
            gpu.finish_frame(263);
        }

        // Corner (0,0) should be clear color (blue).
        let corner = gpu.framebuffer_top()[0];
        assert_eq!(corner & 0xFF, 0);
        assert_eq!((corner >> 8) & 0xFF, 0);
        assert_eq!((corner >> 16) & 0xFF, 0xFF);

        // Center (128, 96) should be triangle color (green).
        let center = gpu.framebuffer_top()[96 * SCREEN_WIDTH + 128];
        assert_eq!(center & 0xFF, 0);
        assert_eq!((center >> 8) & 0xFF, 0xFF);
        assert_eq!((center >> 16) & 0xFF, 0);
    }

    #[test]
    fn screen_layout_touch_mapping() {
        assert_eq!(ScreenLayout::Vertical.dimensions(10), (256, 394));
        assert_eq!(ScreenLayout::Vertical.map_touch_pixel(10, 50, 100), None);
        assert_eq!(ScreenLayout::Vertical.map_touch_pixel(10, 50, 195), None);
        assert_eq!(ScreenLayout::Vertical.map_touch_pixel(10, 50, 202), Some((50, 0)));
        assert_eq!(ScreenLayout::Horizontal.map_touch_pixel(8, 264, 191), Some((0, 191)));
        assert_eq!(ScreenLayout::TopOnly.map_touch_pixel(0, 10, 10), None);
        assert_eq!(ScreenLayout::BottomOnly.map_touch_pixel(0, 12, 34), Some((12, 34)));

        // Hybrid layouts are 1024x576 (exact 16:9) at gap 0.
        assert_eq!(ScreenLayout::HybridTop.dimensions(0), (1024, 576));
        assert_eq!(ScreenLayout::HybridBottom.dimensions(0), (1024, 576));
        assert_eq!(ScreenLayout::HybridTop.dimensions_scaled(0, 4), (2048, 1152));
        // HybridTop: large screen is Top (no touch), right-bottom small screen starts at (768, 96+192=288).
        assert_eq!(ScreenLayout::HybridTop.map_touch_pixel(0, 100, 100), None);
        assert_eq!(ScreenLayout::HybridTop.map_touch_pixel(0, 768 + 10, 288 + 20), Some((10, 20)));
        // HybridBottom: BOTH large bottom screen (0..768, 0..576) AND small bottom screen map touch.
        assert_eq!(ScreenLayout::HybridBottom.map_touch_pixel(0, 384, 288), Some((128, 96)));
        assert_eq!(ScreenLayout::HybridBottom.map_touch_pixel(0, 768 + 5, 288 + 7), Some((5, 7)));
        // Scaled HybridBottom at 4x (output_scale = 2, large screen = 1536x1152).
        assert_eq!(
            ScreenLayout::HybridBottom.map_touch_pixel_scaled(0, 4, 768, 576),
            Some((128, 96))
        );
    }

    #[test]
    fn screen_rotation_and_swap_compositor_and_touch_mapping() {
        // Vertical (256x384) rotated 90 deg CW -> 384x256 (bottom on left, top on right).
        assert_eq!(ScreenLayout::Vertical.dimensions_rotated(0, ScreenRotation::Deg90), (384, 256));
        // Bottom screen pixel (10, 20) in unrotated Vertical is (10, 192 + 20) = (10, 212).
        // Under 90 deg CW: rx = 384 - 1 - 212 = 171, ry = 10.
        assert_eq!(
            ScreenLayout::Vertical.map_touch_pixel_transformed(
                0,
                1,
                ScreenRotation::Deg90,
                false,
                171,
                10,
            ),
            Some((10, 20))
        );
        // Under 270 deg CW (right-handed book mode): rx = 212, ry = 256 - 1 - 10 = 245.
        assert_eq!(
            ScreenLayout::Vertical.map_touch_pixel_transformed(
                0,
                1,
                ScreenRotation::Deg270,
                false,
                212,
                245,
            ),
            Some((10, 20))
        );
        // Under 180 deg: rx = 255 - 10 = 245, ry = 383 - 212 = 171.
        assert_eq!(
            ScreenLayout::Vertical.map_touch_pixel_transformed(
                0,
                1,
                ScreenRotation::Deg180,
                false,
                245,
                171,
            ),
            Some((10, 20))
        );
        // Swapping screens moves touch to the top rectangle in Vertical and the big screen in HybridTop.
        assert_eq!(
            ScreenLayout::Vertical.map_touch_pixel_transformed(
                0,
                1,
                ScreenRotation::Deg0,
                true,
                10,
                20,
            ),
            Some((10, 20))
        );
        assert_eq!(
            ScreenLayout::Vertical.map_touch_pixel_transformed(
                0,
                1,
                ScreenRotation::Deg0,
                true,
                10,
                212,
            ),
            None
        );
        assert_eq!(
            ScreenLayout::HybridTop.map_touch_pixel_transformed(
                0,
                1,
                ScreenRotation::Deg0,
                true,
                384,
                288,
            ),
            Some((128, 96))
        );

        // Verify software compositor pixel placement across rotations and swap.
        let mut gpu = Gpu::new();
        let front = gpu.back_buffer ^ 1;
        gpu.framebuffers[front][0].fill(0xFF00_00AA); // Top = red-ish marker
        gpu.framebuffers[front][1].fill(0xFF00_BB00); // Bottom = green-ish marker
        gpu.framebuffers[front][0][0] = 0xFF11_2233; // Top (0, 0) unique corner
        gpu.framebuffers[front][1][191 * SCREEN_WIDTH + 255] = 0xFF44_5566; // Bottom (255, 191)

        // Vertical 90 deg CW: Top (0, 0) -> (383, 0); Bottom (255, 191) = unrot (255, 383) -> (0, 255).
        let (rw, rh) = ScreenLayout::Vertical.dimensions_rotated(0, ScreenRotation::Deg90);
        let mut out = vec![0u8; (rw * rh * 4) as usize];
        gpu.composite_rgba_transformed(
            ScreenLayout::Vertical,
            0,
            ScreenRotation::Deg90,
            false,
            &mut out,
        );
        let px_at = |buf: &[u8], w: u32, x: u32, y: u32| -> u32 {
            let off = ((y * w + x) * 4) as usize;
            u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
        };
        assert_eq!(px_at(&out, rw, 383, 0), 0xFF11_2233);
        assert_eq!(px_at(&out, rw, 0, 255), 0xFF44_5566);

        // Vertical 0 deg swapped: Bottom is on top half (0..192), Top is on bottom half (192..384).
        let mut out_swap = vec![0u8; (256 * 384 * 4) as usize];
        gpu.composite_rgba_transformed(
            ScreenLayout::Vertical,
            0,
            ScreenRotation::Deg0,
            true,
            &mut out_swap,
        );
        assert_eq!(px_at(&out_swap, 256, 255, 191), 0xFF44_5566);
        assert_eq!(px_at(&out_swap, 256, 0, 192), 0xFF11_2233);
    }

    #[test]
    fn hw_layered_compositor_matches_software_renderer_bit_for_bit() {
        /// Mock hardware backend that runs `SoftRenderer3d` for 3D and composites with `HwFrame2d`.
        struct MockHwBackend {
            soft: SoftRenderer3d,
            buf_3d: Box<[u32; SCREEN_PIXELS]>,
            last_top: Box<[u32; SCREEN_PIXELS]>,
            last_bot: Box<[u32; SCREEN_PIXELS]>,
        }

        impl MockHwBackend {
            fn new() -> Self {
                Self {
                    soft: SoftRenderer3d::new(),
                    buf_3d: vec![0u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap(),
                    last_top: vec![0u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap(),
                    last_bot: vec![0u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap(),
                }
            }
        }

        impl HwGraphicsBackend for MockHwBackend {
            fn reset(&mut self) {
                self.soft.reset();
                self.buf_3d.fill(0);
            }

            fn render_3d(&mut self, gpu3d: &Gpu3d, vram: &Vram, _tex_vram_dirty: bool) {
                let mut vram_copy = vram.clone();
                self.soft.render_frame(gpu3d, &mut vram_copy);
                let mut g = gpu3d.clone();
                g.render_x_pos = 0;
                g.abort_frame = false;
                for y in 0..SCREEN_HEIGHT {
                    let line = self.soft.get_line(&g, y);
                    self.buf_3d[y * SCREEN_WIDTH..(y + 1) * SCREEN_WIDTH].copy_from_slice(line);
                }
            }

            fn readback_3d_1x(&mut self, out: &mut [u32; SCREEN_PIXELS]) {
                out.copy_from_slice(&self.buf_3d[..]);
            }

            fn finish_frame(&mut self, frame_2d: &HwFrame2d, _vram: &Vram) {
                let (top, bot) = frame_2d.compose_reference(&self.buf_3d);
                self.last_top = top;
                self.last_bot = bot;
            }
        }

        fn configure_scene(gpu: &mut Gpu, bldcnt: u16, hofs: u16, master_bright: u16) {
            gpu.set_power_cnt((1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 9) | (1 << 15));
            // Map VRAM Bank A to Engine A BG slot 0, Bank B to LCDC (capture target).
            gpu.vram.map_vram_ab(0, 0x81);
            gpu.vram.map_vram_ab(1, 0x80);
            // Palette: backdrop=red, color 1=yellow, color 2=cyan.
            gpu.vram.write_palette16(0, 0x001F);
            gpu.vram.write_palette16(2, 0x03FF);
            gpu.vram.write_palette16(4, 0x7FE0);
            // Tile 1 = solid color 1, Tile 2 = solid color 2 (4bpp, 32 bytes per tile).
            for i in 0..16u32 {
                gpu.vram.write_abg16(32 + i * 2, 0x1111);
                gpu.vram.write_abg16(64 + i * 2, 0x2222);
            }
            // BG1 screenbase 1 (0x800): half-screen tile 1; BG2 screenbase 2 (0x1000): stripes tile 2.
            for ty in 0..24u32 {
                for tx in 0..32u32 {
                    let tile1 = if tx < 20 { 1u16 } else { 0u16 };
                    gpu.vram.write_abg16(0x800 + (ty * 32 + tx) * 2, tile1);
                    let tile2 = if (tx & 3) == 1 { 2u16 } else { 0u16 };
                    gpu.vram.write_abg16(0x1000 + (ty * 32 + tx) * 2, tile2);
                }
            }

            // Engine A: mode 0, BG0 3D (bit 3), BG0+BG1+BG2 enabled, WIN0 enabled, regular display.
            gpu.write_engine_a_32(
                0x0400_0000,
                (1 << 3) | (1 << 8) | (1 << 9) | (1 << 10) | (1 << 13) | (1 << 16),
            );
            // Priorities: BG2=0 (in front of 3D), BG0=1 (3D), BG1=2 (behind 3D).
            gpu.write_engine_a_16(0x0400_0008, 1); // BG0CNT prio 1
            gpu.write_engine_a_16(0x0400_000A, 2 | (1 << 8)); // BG1CNT prio 2, screen 1
            gpu.write_engine_a_16(0x0400_000C, 2 << 8); // BG2CNT prio 0, screen 2
            // WIN0 covers x=16..240, y=16..176 with all layers + effects enabled; WINOUT disables BG0.
            gpu.write_engine_a_16(0x0400_0040, (16 << 8) | 240);
            gpu.write_engine_a_16(0x0400_0044, (16 << 8) | 176);
            gpu.write_engine_a_16(0x0400_0048, 0x3F); // WININ: all enabled
            gpu.write_engine_a_16(0x0400_004A, 0x3E); // WINOUT: BG0 masked out
            // Blend controls and BG0HOFS.
            gpu.write_engine_a_16(0x0400_0050, bldcnt);
            gpu.write_engine_a_16(0x0400_0052, 10 | (6 << 8)); // EVA=10, EVB=6
            gpu.write_engine_a_16(0x0400_0054, 7); // EVY=7
            gpu.write_engine_a_16(0x0400_0010, hofs);
            gpu.master_brightness_a = master_bright;
            // Capture Engine A 2D+3D into Bank B (dstbank=1, 256x192, mode=0).
            gpu.capture_cnt = (1 << 31) | (1 << 16) | (3 << 20);

            // 3D: clear color alpha=0 (transparent background), translucent triangle alpha=16.
            gpu.gpu3d.write32(0x0400_0350, 0);
            gpu.gpu3d.write32(0x0400_0354, 0x7FFF);
            gpu.gpu3d.write32(0x0400_0580, (255 << 16) | (191 << 24));
            gpu.gpu3d.write32(0x0400_0440, 0);
            gpu.gpu3d.write32(0x0400_0454, 0);
            gpu.gpu3d.write32(0x0400_0440, 1);
            gpu.gpu3d.write32(0x0400_0454, 0);
            gpu.gpu3d.write32(0x0400_04A4, (3 << 6) | (16 << 16));
            gpu.gpu3d.write32(0x0400_0500, 0);
            gpu.gpu3d.write32(0x0400_0480, 31 << 5); // green
            gpu.gpu3d.write32(
                0x0400_048C,
                ((-0x0C00i16 as u16) as u32) | (((-0x0C00i16 as u16) as u32) << 16),
            );
            gpu.gpu3d.write32(0x0400_048C, 0);
            gpu.gpu3d.write32(0x0400_048C, 0x0C00u32 | (((-0x0C00i16 as u16) as u32) << 16));
            gpu.gpu3d.write32(0x0400_048C, 0);
            gpu.gpu3d.write32(0x0400_048C, 0x0C00u32 << 16);
            gpu.gpu3d.write32(0x0400_048C, 0);
            gpu.gpu3d.write32(0x0400_0504, 0);
            gpu.gpu3d.write32(0x0400_0540, 0);
            let _ = gpu.gpu3d.run(10_000);
        }

        // Test multiple BLDCNT / BG0HOFS / MASTER_BRIGHT combinations, including the
        // tricky case where BG2 blends with BG1 behind 3D but NOT with 3D itself.
        let cases: &[(u16, u16, u16)] = &[
            (0x3F01, 0, 0),             // 3D blends over BG1+backdrop
            (0x0144, 12, 0),            // BG2 blends over 3D + positive BG0HOFS
            (0x0244, 512 - 16, 0x4005), // BG2 blends with BG1 (NOT 3D!) + negative BG0HOFS + bright up
            (0x00C1, 0, 0x8006),        // 3D brightness down + MASTER_BRIGHT down
        ];

        for &(bldcnt, hofs, mb) in cases {
            let mut gpu_soft = Gpu::new();
            let mut gpu_hw = Gpu::new();
            let mut mock = MockHwBackend::new();
            configure_scene(&mut gpu_soft, bldcnt, hofs, mb);
            configure_scene(&mut gpu_hw, bldcnt, hofs, mb);

            for _ in 0..2 {
                let _ = gpu_soft.start_frame(1, false);
                let _ = gpu_hw.start_frame_with_hw(1, false, Some(&mut mock));
                for line in 0..263u32 {
                    let _ = gpu_soft.start_hblank(line);
                    let _ = gpu_hw.start_hblank_with_hw(line, Some(&mut mock));
                    if line < 262 {
                        let _ = gpu_soft.start_scanline(line + 1);
                        let _ = gpu_hw.start_scanline_with_hw(line + 1, Some(&mut mock));
                    }
                }
                gpu_soft.finish_frame(263);
                gpu_hw.finish_frame_with_hw(263, Some(&mut mock));
            }

            assert_eq!(
                &gpu_soft.framebuffer_top()[..],
                &mock.last_top[..],
                "top screen mismatch for bldcnt={bldcnt:#06x} hofs={hofs} mb={mb:#06x}"
            );
            assert_eq!(
                &gpu_soft.framebuffer_bottom()[..],
                &mock.last_bot[..],
                "bottom screen mismatch for bldcnt={bldcnt:#06x} hofs={hofs} mb={mb:#06x}"
            );
            assert_eq!(
                &gpu_soft.vram.banks[1][..256 * 192 * 2],
                &gpu_hw.vram.banks[1][..256 * 192 * 2],
                "DISPCAPCNT VRAM Bank B mismatch for bldcnt={bldcnt:#06x} hofs={hofs}"
            );
        }
    }
}
