//! Nintendo DS graphics subsystem: VRAM, 2D engines A/B, 3D Geometry Engine,
//! pluggable 3D renderer, scanline scheduler, display capture, and dual-screen
//! compositor.
//!
//! Ported from melonDS `GPU.h`, `GPU.cpp`, and `GPU_Soft.cpp` (GPL-3.0-or-later).

pub mod gpu2d;
pub mod gpu3d;
pub mod gpu3d_soft;
pub mod vram;

use gpu2d::{Gpu2d, color_brightness_down, color_brightness_up};
use gpu3d::Gpu3d;
use gpu3d_soft::{Gpu3dRenderer, SoftRenderer3d};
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

/// Dual-screen presentation layout for frontends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ScreenLayout {
    /// Top screen stacked above bottom screen (default DS layout).
    #[default]
    Vertical,
    /// Top screen on the left, bottom screen on the right.
    Horizontal,
    /// Only the top screen.
    TopOnly,
    /// Only the bottom (touch) screen.
    BottomOnly,
}

impl ScreenLayout {
    /// Returns `(width, height)` in pixels of the composited output for `gap` pixels between screens.
    #[must_use]
    pub const fn dimensions(self, gap: u32) -> (u32, u32) {
        match self {
            Self::Vertical => (SCREEN_WIDTH as u32, SCREEN_HEIGHT as u32 * 2 + gap),
            Self::Horizontal => (SCREEN_WIDTH as u32 * 2 + gap, SCREEN_HEIGHT as u32),
            Self::TopOnly | Self::BottomOnly => (SCREEN_WIDTH as u32, SCREEN_HEIGHT as u32),
        }
    }

    /// Maps a pixel coordinate `(px, py)` inside the composited output image to
    /// bottom-screen touch coordinates `(0..=255, 0..=191)`, or `None` if outside
    /// the bottom screen.
    #[must_use]
    pub fn map_touch_pixel(self, gap: u32, px: i32, py: i32) -> Option<(u8, u8)> {
        let (bx, by) = match self {
            Self::Vertical => (px, py - (SCREEN_HEIGHT as i32 + gap as i32)),
            Self::Horizontal => (px - (SCREEN_WIDTH as i32 + gap as i32), py),
            Self::TopOnly => return None,
            Self::BottomOnly => (px, py),
        };
        if (0..SCREEN_WIDTH as i32).contains(&bx) && (0..SCREEN_HEIGHT as i32).contains(&by) {
            Some((bx as u8, by as u8))
        } else {
            None
        }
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
const fn expand_6bit_to_rgba(c: u32) -> u32 {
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

    /// Starts a new frame at scanline 0.
    pub fn start_frame(&mut self, power_control9: u16, has_disp_fifo_dma: bool) -> GpuAction {
        self.screens_enabled = (power_control9 & 1) != 0;
        self.run_fifo = self.uses_display_fifo() || has_disp_fifo_dma;
        self.total_scanlines = 0;
        self.start_scanline(0)
    }

    /// Handles `LCD_START_SCANLINE` at hardware scanline `line`.
    pub fn start_scanline(&mut self, line: u32) -> GpuAction {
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
        } else if self.v_count == 192 {
            self.set_disp_stat_irq(0, 0, &mut act);
            self.set_disp_stat_irq(1, 0, &mut act);

            self.disp_fifo_read_ptr = 0;
            self.disp_fifo_write_ptr = 0;

            self.rend3d.finish_rendering(&self.gpu3d);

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

    /// Handles `LCD_START_HBLANK` at hardware scanline `line`.
    pub fn start_hblank(&mut self, line: u32) -> GpuAction {
        let mut act = GpuAction::default();

        self.disp_stat[0] |= 1 << 1;
        self.disp_stat[1] |= 1 << 1;

        let reset_regs = self.v_count == 262;
        self.gpu2d_a.update_registers_pre_draw(self.v_count, reset_regs);
        self.gpu2d_b.update_registers_pre_draw(self.v_count, reset_regs);

        if self.v_count < 192 {
            if line < 192 {
                self.draw_scanline(line as usize);
            }
            if line < 191 {
                self.draw_sprites(line + 1);
            }
            act.check_dma9 |= 1 << 2;
        } else if self.v_count == 215 {
            self.rend3d.render_frame(&self.gpu3d, &mut self.vram);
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
        self.back_buffer ^= 1;
        self.total_scanlines = lines;
        if self.gpu3d.abort_frame {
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
        let (w, h) = layout.dimensions(gap);
        let w = w as usize;
        let h = h as usize;
        let gap = gap as usize;
        debug_assert_eq!(out.len(), w * h * 4);

        let top = self.framebuffer_top();
        let bot = self.framebuffer_bottom();

        let blit_row = |src: &[u32], dst: &mut [u8]| {
            for (px, chunk) in src.iter().zip(dst.as_chunks_mut::<4>().0) {
                *chunk = px.to_le_bytes();
            }
        };

        match layout {
            ScreenLayout::Vertical => {
                for y in 0..SCREEN_HEIGHT {
                    blit_row(
                        &top[y * SCREEN_WIDTH..(y + 1) * SCREEN_WIDTH],
                        &mut out[y * w * 4..(y * w + SCREEN_WIDTH) * 4],
                    );
                }
                if gap > 0 {
                    let gstart = SCREEN_HEIGHT * w * 4;
                    let gend = (SCREEN_HEIGHT + gap) * w * 4;
                    for chunk in out[gstart..gend].as_chunks_mut::<4>().0 {
                        *chunk = [0, 0, 0, 255];
                    }
                }
                for y in 0..SCREEN_HEIGHT {
                    let dy = SCREEN_HEIGHT + gap + y;
                    blit_row(
                        &bot[y * SCREEN_WIDTH..(y + 1) * SCREEN_WIDTH],
                        &mut out[dy * w * 4..(dy * w + SCREEN_WIDTH) * 4],
                    );
                }
            }
            ScreenLayout::Horizontal => {
                for y in 0..SCREEN_HEIGHT {
                    let row_off = y * w * 4;
                    blit_row(
                        &top[y * SCREEN_WIDTH..(y + 1) * SCREEN_WIDTH],
                        &mut out[row_off..row_off + SCREEN_WIDTH * 4],
                    );
                    if gap > 0 {
                        let gstart = row_off + SCREEN_WIDTH * 4;
                        let gend = gstart + gap * 4;
                        for chunk in out[gstart..gend].as_chunks_mut::<4>().0 {
                            *chunk = [0, 0, 0, 255];
                        }
                    }
                    let bstart = row_off + (SCREEN_WIDTH + gap) * 4;
                    blit_row(
                        &bot[y * SCREEN_WIDTH..(y + 1) * SCREEN_WIDTH],
                        &mut out[bstart..bstart + SCREEN_WIDTH * 4],
                    );
                }
            }
            ScreenLayout::TopOnly => {
                for y in 0..SCREEN_HEIGHT {
                    blit_row(
                        &top[y * SCREEN_WIDTH..(y + 1) * SCREEN_WIDTH],
                        &mut out[y * w * 4..(y * w + SCREEN_WIDTH) * 4],
                    );
                }
            }
            ScreenLayout::BottomOnly => {
                for y in 0..SCREEN_HEIGHT {
                    blit_row(
                        &bot[y * SCREEN_WIDTH..(y + 1) * SCREEN_WIDTH],
                        &mut out[y * w * 4..(y * w + SCREEN_WIDTH) * 4],
                    );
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
    }
}
