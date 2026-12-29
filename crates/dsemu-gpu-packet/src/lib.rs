//! Portable zero-import `DS3D` GPU command-packet backend implementing
//! [`dsemu_core::gpu::hw::HwGraphicsBackend`].
//!
//! Packs Nintendo DS 3D Geometry Engine state, incremental 512-byte dirty Texture / Palette VRAM
//! spans, split Engine A/B 2D layers, per-scanline compositing registers, `DISPCAPCNT` hi-res
//! capture metadata, and screen layout rectangles into a self-contained 4-byte-aligned binary
//! packet for browser WebGPU / WebGL2 execution.
//!
//! Hardware DS timing latches 3D geometry at `VCOUNT == 215` for display on the *following*
//! frame's `VCOUNT == 0..191` 2D scanlines. This backend double-buffers the 3D scene
//! (`display_3d` vs `next_3d`) so every emitted `DS3D` packet pairs Frame N's 2D layers with
//! Frame N's exact matching 3D scene, allowing the host GPU to run `3D -> composite2d -> present`
//! in one straight-line pass with zero 1-frame phase shift.
//!
//! `DISPCAPCNT` CPU-visible VRAM readbacks opt into `dsemu-core`'s built-in 1x `SoftRenderer3d`
//! only on capture frames so synchronous WASM stepping never stalls on async browser GPU readbacks.

#![forbid(unsafe_code)]

use dsemu_core::gpu::gpu3d::{Gpu3d, Polygon};
use dsemu_core::gpu::hw::{HwFrame2d, HwGraphicsBackend, ScanlineMeta};
use dsemu_core::gpu::vram::Vram;
use dsemu_core::gpu::{DsScreen, SCREEN_HEIGHT, SCREEN_PIXELS, ScreenLayout, ScreenRotation};

/// FourCC format tag advertised to `forge-app` / `forge-wasm` hosts (`"DS3D"`).
pub const DS3D_FORMAT: [u8; 4] = *b"DS3D";
/// Binary wire version of the `DS3D` packet layout.
pub const DS3D_VERSION: u32 = 1;
/// Size in bytes of the fixed `DS3D` packet header (`36 x u32`).
pub const DS3D_HEADER_BYTES: usize = 144;
/// Size in bytes of serialized `Uniforms3d` (`88 x u32`, matching std140 shader layout).
pub const DS3D_UNIFORMS_BYTES: usize = 352;
/// Size in bytes of one serialized `DrawBatch` (`4 x u32`).
pub const DS3D_BATCH_BYTES: usize = 16;
/// Size in bytes of one serialized `GpuPolygon` (`4 x u32`).
pub const DS3D_POLYGON_BYTES: usize = 16;
/// Size in bytes of one serialized `GpuVertex` (`8 x u32`).
pub const DS3D_VERTEX_BYTES: usize = 32;
/// Size in bytes of one `ScanlineMeta` (`8 x u32`).
pub const DS3D_SCANLINE_BYTES: usize = 32;

/// Packet flag: 3D scene updated this frame (includes uniforms, dirty VRAM spans, batches, geometry).
pub const DS3D_FLAG_HAS_3D: u32 = 1 << 0;
/// Packet flag: 2D split layers and scanline metadata are present.
pub const DS3D_FLAG_HAS_2D: u32 = 1 << 1;
/// Packet flag: 3D clear background has `alpha == 0` (needs T-empty translucent stencil step).
pub const DS3D_FLAG_CLEAR_ZERO_ALPHA: u32 = 1 << 2;
/// Packet flag: FXAA edge smoothing enabled in presentation pass.
pub const DS3D_FLAG_FXAA: u32 = 1 << 3;
/// Packet flag: clear cached hi-res `DISPCAPCNT` capture banks before compositing.
pub const DS3D_FLAG_RESET_CAPTURES: u32 = 1 << 4;

const MAX_GPU_VERTICES: usize = 20_480;
const MAX_GPU_INDICES: usize = 49_152;
const MAX_GPU_POLYGONS: usize = 2_048;
const VRAM_BLOCK_BYTES: usize = 512;

/// 3D texture filtering mode matching `dsemu-vulkan` and `dsemu` settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PacketTexFilter {
    /// Exact nearest-neighbor DS texel decoding.
    #[default]
    Nearest = 0,
    /// Premultiplied-alpha bilinear filtering.
    Bilinear = 1,
    /// In-shader 4x anisotropic filtering.
    Anisotropic4x = 2,
    /// In-shader 16x anisotropic filtering.
    Anisotropic16x = 3,
}

impl PacketTexFilter {
    /// Returns the wire integer code matching shader `tex_filter`.
    #[inline]
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

/// Live-switchable rendering options for [`PacketGpuBackend`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacketConfig {
    /// Internal 3D / screen compositor resolution multiplier (`1..=8`).
    pub render_scale: u32,
    /// 3D texture filtering mode.
    pub tex_filter: PacketTexFilter,
    /// Enable FXAA edge smoothing in the presentation pass.
    pub fxaa: bool,
}

impl Default for PacketConfig {
    fn default() -> Self {
        Self { render_scale: 2, tex_filter: PacketTexFilter::Nearest, fxaa: false }
    }
}

/// Presentation layout parameters encoded into each `DS3D` packet header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentLayout {
    /// Active dual-screen layout.
    pub layout: ScreenLayout,
    /// Logical gap in DS pixels between screens.
    pub gap: u32,
    /// Screen rotation (`0`, `90`, `180`, `270` degrees clockwise).
    pub rotation: ScreenRotation,
    /// Swap top and bottom screen placement.
    pub swap_screens: bool,
}

impl Default for PresentLayout {
    fn default() -> Self {
        Self {
            layout: ScreenLayout::Vertical,
            gap: 0,
            rotation: ScreenRotation::Deg0,
            swap_screens: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum BatchKind {
    Opaque = 0,
    ShadowMask = 1,
    ShadowPoly = 2,
    Translucent = 3,
}

#[derive(Clone, Copy, Debug)]
struct DrawBatch {
    kind: BatchKind,
    first_index: u32,
    index_count: u32,
    is_line: bool,
    depth_equal: bool,
    depth_write: bool,
    poly_id: u8,
    clear_shadow_mask: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct CachedCapture {
    valid: bool,
    cpu_gen: u32,
}

#[derive(Clone, Copy, Debug)]
struct PackedUniforms3d {
    disp_cnt: u32,
    clear_attr1: u32,
    clear_attr2: u32,
    alpha_ref: u32,
    fog_color: u32,
    fog_offset: u32,
    fog_shift: u32,
    pass_flags: u32,
    toon_table: [u32; 32],
    edge_table: [u32; 8],
    fog_table: [u32; 36],
}

impl Default for PackedUniforms3d {
    fn default() -> Self {
        Self {
            disp_cnt: 0,
            clear_attr1: 0,
            clear_attr2: 0,
            alpha_ref: 0,
            fog_color: 0,
            fog_offset: 0,
            fog_shift: 0,
            pass_flags: 0,
            toon_table: [0; 32],
            edge_table: [0; 8],
            fog_table: [0; 36],
        }
    }
}

/// One packed 3D scene slot (reused across frames with zero steady-state allocations).
struct Scene3dSlot {
    /// True when this slot holds new geometry/VRAM data that has not yet been emitted.
    dirty: bool,
    /// True when this slot contains at least one packed 3D scene (usable for re-emit on scale change).
    populated: bool,
    uniforms: PackedUniforms3d,
    clear_has_zero_alpha: bool,
    clear_stencil: u8,
    vertices: Vec<u8>,
    vert_count: u32,
    indices: Vec<u32>,
    polygons: Vec<u8>,
    poly_count: u32,
    opaque_batches: Vec<DrawBatch>,
    pass2_batches: Vec<DrawBatch>,
    tex_spans: Vec<(u32, u32)>,
    tex_span_bytes: Vec<u8>,
    pal_spans: Vec<(u32, u32)>,
    pal_span_bytes: Vec<u8>,
}

impl Scene3dSlot {
    fn new() -> Self {
        Self {
            dirty: false,
            populated: false,
            uniforms: PackedUniforms3d::default(),
            clear_has_zero_alpha: false,
            clear_stencil: 0xBF,
            vertices: Vec::with_capacity(4096 * DS3D_VERTEX_BYTES),
            vert_count: 0,
            indices: Vec::with_capacity(8192),
            polygons: Vec::with_capacity(MAX_GPU_POLYGONS * DS3D_POLYGON_BYTES),
            poly_count: 0,
            opaque_batches: Vec::with_capacity(64),
            pass2_batches: Vec::with_capacity(128),
            tex_spans: Vec::with_capacity(16),
            tex_span_bytes: Vec::with_capacity(32 * 1024),
            pal_spans: Vec::with_capacity(8),
            pal_span_bytes: Vec::with_capacity(8 * 1024),
        }
    }

    fn clear_state(&mut self) {
        self.dirty = false;
        self.populated = false;
        self.vertices.clear();
        self.vert_count = 0;
        self.indices.clear();
        self.polygons.clear();
        self.poly_count = 0;
        self.opaque_batches.clear();
        self.pass2_batches.clear();
        self.tex_spans.clear();
        self.tex_span_bytes.clear();
        self.pal_spans.clear();
        self.pal_span_bytes.clear();
    }

    fn clear_vram_spans(&mut self) {
        self.tex_spans.clear();
        self.tex_span_bytes.clear();
        self.pal_spans.clear();
        self.pal_span_bytes.clear();
    }

    fn emit_polygon(
        &mut self,
        gpu3d: &Gpu3d,
        poly: &Polygon,
        kind: BatchKind,
        clear_shadow_mask: bool,
    ) {
        let nverts = (poly.num_vertices as usize).min(10);
        if nverts < 2 {
            return;
        }
        let polyalpha = (poly.attr >> 16) & 0x1F;
        let wireframe = polyalpha == 0 && !poly.is_shadow_mask;
        let is_line = wireframe || poly.poly_type == 1 || nverts == 2;
        if !is_line && nverts < 3 {
            return;
        }

        let poly_idx = self.poly_count as usize;
        if poly_idx >= MAX_GPU_POLYGONS || (self.vert_count as usize) + nverts > MAX_GPU_VERTICES {
            return;
        }
        let needed_indices = if is_line { nverts * 2 } else { (nverts - 2) * 3 };
        if self.indices.len() + needed_indices > MAX_GPU_INDICES {
            return;
        }

        let depth_equal = (poly.attr & (1 << 14)) != 0;
        let flags =
            u32::from(poly.w_buffer) | (u32::from(wireframe) << 1) | (u32::from(depth_equal) << 2);

        for word in [poly.attr, poly.tex_param, poly.tex_palette, flags] {
            self.polygons.extend_from_slice(&word.to_le_bytes());
        }
        self.poly_count += 1;

        let base_vtx = self.vert_count;
        for v in 0..nverts {
            let vtx = &gpu3d.vertex_ram[poly.vertices[v] as usize];
            let w_clip = (poly.final_w[v] as f32).max(1.0);
            let r = vtx.final_color[0].clamp(0, 511) as u16;
            let g = vtx.final_color[1].clamp(0, 511) as u16;
            let b = vtx.final_color[2].clamp(0, 511) as u16;
            let pidx = poly_idx as u16;
            self.vertices.extend_from_slice(&vtx.hires_position[0].to_le_bytes());
            self.vertices.extend_from_slice(&vtx.hires_position[1].to_le_bytes());
            self.vertices.extend_from_slice(&poly.final_z[v].to_le_bytes());
            self.vertices.extend_from_slice(&w_clip.to_bits().to_le_bytes());
            self.vertices.extend_from_slice(&r.to_le_bytes());
            self.vertices.extend_from_slice(&g.to_le_bytes());
            self.vertices.extend_from_slice(&b.to_le_bytes());
            self.vertices.extend_from_slice(&pidx.to_le_bytes());
            self.vertices.extend_from_slice(&vtx.tex_coords[0].to_le_bytes());
            self.vertices.extend_from_slice(&vtx.tex_coords[1].to_le_bytes());
            self.vertices.extend_from_slice(&0u32.to_le_bytes());
        }
        self.vert_count += nverts as u32;

        let first_index = self.indices.len() as u32;
        if is_line {
            if nverts == 2 {
                self.indices.push(base_vtx);
                self.indices.push(base_vtx + 1);
            } else {
                for v in 0..nverts {
                    self.indices.push(base_vtx + v as u32);
                    self.indices.push(base_vtx + ((v + 1) % nverts) as u32);
                }
            }
        } else {
            for v in 1..(nverts - 1) {
                self.indices.push(base_vtx);
                self.indices.push(base_vtx + v as u32);
                self.indices.push(base_vtx + (v + 1) as u32);
            }
        }
        let index_count = self.indices.len() as u32 - first_index;

        let depth_write = match kind {
            BatchKind::Opaque => true,
            BatchKind::ShadowMask => false,
            BatchKind::ShadowPoly | BatchKind::Translucent => (poly.attr & (1 << 11)) != 0,
        };
        let poly_id = ((poly.attr >> 24) & 0x3F) as u8;

        let target = match kind {
            BatchKind::Opaque => &mut self.opaque_batches,
            _ => &mut self.pass2_batches,
        };

        let can_merge = !clear_shadow_mask
            && target.last().is_some_and(|prev| {
                prev.kind == kind
                    && prev.is_line == is_line
                    && prev.depth_equal == depth_equal
                    && prev.depth_write == depth_write
                    && (kind == BatchKind::Opaque
                        || kind == BatchKind::ShadowMask
                        || prev.poly_id == poly_id)
                    && prev.first_index + prev.index_count == first_index
            });

        if can_merge {
            if let Some(prev) = target.last_mut() {
                prev.index_count += index_count;
            }
        } else {
            target.push(DrawBatch {
                kind,
                first_index,
                index_count,
                is_line,
                depth_equal,
                depth_write,
                poly_id,
                clear_shadow_mask,
            });
        }
    }

    fn pack_from(&mut self, gpu3d: &Gpu3d) {
        self.vertices.clear();
        self.vert_count = 0;
        self.indices.clear();
        self.polygons.clear();
        self.poly_count = 0;
        self.opaque_batches.clear();
        self.pass2_batches.clear();

        let mut toon_table = [0u32; 32];
        for (dst, &src) in toon_table.iter_mut().zip(gpu3d.render_toon_table.iter()) {
            *dst = u32::from(src);
        }
        let mut edge_table = [0u32; 8];
        for (dst, &src) in edge_table.iter_mut().zip(gpu3d.render_edge_table.iter()) {
            *dst = u32::from(src);
        }
        let mut fog_table = [0u32; 36];
        for (dst, &src) in fog_table.iter_mut().zip(gpu3d.render_fog_density_table.iter()) {
            *dst = u32::from(src);
        }

        self.uniforms = PackedUniforms3d {
            disp_cnt: gpu3d.render_disp_cnt,
            clear_attr1: gpu3d.render_clear_attr1,
            clear_attr2: gpu3d.render_clear_attr2,
            alpha_ref: u32::from(gpu3d.render_alpha_ref),
            fog_color: gpu3d.render_fog_color,
            fog_offset: gpu3d.render_fog_offset,
            fog_shift: gpu3d.render_fog_shift,
            pass_flags: 0,
            toon_table,
            edge_table,
            fog_table,
        };

        let clear_img = (gpu3d.render_disp_cnt & (1 << 14)) != 0;
        let clear_alpha = (gpu3d.render_clear_attr1 >> 16) & 0x1F;
        self.clear_has_zero_alpha = !clear_img && clear_alpha == 0;

        let num_polys = gpu3d.render_num_polygons.min(MAX_GPU_POLYGONS);
        let mut used_trans_mask = 0u64;
        for i in 0..num_polys {
            let poly = &gpu3d.polygon_ram[gpu3d.render_polygon_ram[i] as usize];
            if !poly.degenerate && poly.translucent && !poly.is_shadow_mask && !poly.is_shadow {
                let pid = (poly.attr >> 24) & 0x3F;
                used_trans_mask |= 1u64 << pid;
            }
        }
        let unused_trans_id = (!used_trans_mask).trailing_zeros().min(63) as u8;
        self.clear_stencil =
            (if self.clear_has_zero_alpha { 0x00 } else { 0x80 }) | unused_trans_id;

        // Pass 1: Opaque polygons.
        for i in 0..num_polys {
            let poly = &gpu3d.polygon_ram[gpu3d.render_polygon_ram[i] as usize];
            if poly.degenerate || poly.translucent || poly.is_shadow_mask || poly.is_shadow {
                continue;
            }
            self.emit_polygon(gpu3d, poly, BatchKind::Opaque, false);
        }

        // Pass 2: Shadow masks, shadow polygons, and translucent polygons in hardware order.
        let mut prev_is_shadow_mask = false;
        let mut any_shadow_mask_drawn = false;
        for i in 0..num_polys {
            let poly = &gpu3d.polygon_ram[gpu3d.render_polygon_ram[i] as usize];
            if poly.degenerate {
                continue;
            }
            if poly.is_shadow_mask {
                let clear_mask = any_shadow_mask_drawn && !prev_is_shadow_mask;
                self.emit_polygon(gpu3d, poly, BatchKind::ShadowMask, clear_mask);
                prev_is_shadow_mask = true;
                any_shadow_mask_drawn = true;
            } else if poly.is_shadow {
                prev_is_shadow_mask = false;
                self.emit_polygon(gpu3d, poly, BatchKind::ShadowPoly, false);
            } else if poly.translucent {
                prev_is_shadow_mask = false;
                self.emit_polygon(gpu3d, poly, BatchKind::Translucent, false);
            }
        }

        self.populated = true;
        self.dirty = true;
    }
}

/// Zero-import Nintendo DS hardware graphics backend emitting `DS3D` binary packets.
pub struct PacketGpuBackend {
    config: PacketConfig,
    captures: [CachedCapture; 4],
    force_rerender_3d: bool,
    need_full_vram_sync: bool,
    reset_captures_flag: bool,

    // Accumulated dirty 512-byte VRAM block masks (cleared only once actually emitted to host).
    pending_tex_dirty: [u64; 16],
    pending_pal_dirty: [u64; 4],

    // Double-buffered 3D scenes: `display_3d` matches the current frame's 2D layers captured at
    // `VCOUNT == 192`; `next_3d` receives the next frame's 3D scene latched at `VCOUNT == 215`.
    display_3d: Scene3dSlot,
    next_3d: Scene3dSlot,
    has_pending_next_3d: bool,

    // Latched 2D split layers + capture metadata (populated on `finish_frame` at `VCOUNT == 192`).
    has_2d: bool,
    valid_capture_mask: u32,
    capture_dst_bank: u32,
    capture_flags: u32,
    scanlines: Box<[ScanlineMeta; SCREEN_HEIGHT]>,
    engine_a_no3d: Box<[u32; SCREEN_PIXELS]>,
    engine_a_3d_info: Box<[u32; SCREEN_PIXELS]>,
    engine_b: Box<[u32; SCREEN_PIXELS]>,
}

impl Default for PacketGpuBackend {
    fn default() -> Self {
        Self::new(PacketConfig::default())
    }
}

impl PacketGpuBackend {
    /// Creates a new `DS3D` packet backend with the given [`PacketConfig`].
    #[must_use]
    pub fn new(config: PacketConfig) -> Self {
        let scale = config.render_scale.clamp(1, 8);
        Self {
            config: PacketConfig { render_scale: scale, ..config },
            captures: [CachedCapture::default(); 4],
            force_rerender_3d: true,
            need_full_vram_sync: true,
            reset_captures_flag: true,
            pending_tex_dirty: [u64::MAX; 16],
            pending_pal_dirty: [u64::MAX; 4],
            display_3d: Scene3dSlot::new(),
            next_3d: Scene3dSlot::new(),
            has_pending_next_3d: false,
            has_2d: false,
            valid_capture_mask: 0,
            capture_dst_bank: 0xFF,
            capture_flags: 0,
            scanlines: vec![ScanlineMeta::default(); SCREEN_HEIGHT]
                .into_boxed_slice()
                .try_into()
                .unwrap(),
            engine_a_no3d: vec![0u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap(),
            engine_a_3d_info: vec![0u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap(),
            engine_b: vec![0u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap(),
        }
    }

    /// Returns the active [`PacketConfig`].
    #[must_use]
    pub const fn config(&self) -> PacketConfig {
        self.config
    }

    /// Updates rendering options live (re-emits the current 3D scene immediately on scale or filter change).
    pub fn set_config(&mut self, config: PacketConfig) {
        let scale = config.render_scale.clamp(1, 8);
        let scale_changed = scale != self.config.render_scale;
        let filter_changed = config.tex_filter != self.config.tex_filter;
        self.config = PacketConfig { render_scale: scale, ..config };
        if scale_changed {
            self.captures = [CachedCapture::default(); 4];
            self.reset_captures_flag = true;
            self.force_rerender_3d = true;
            if self.display_3d.populated {
                self.display_3d.dirty = true;
            }
        } else if filter_changed {
            self.force_rerender_3d = true;
            if self.display_3d.populated {
                self.display_3d.dirty = true;
            }
        }
    }

    /// Forces the next 3D render to upload full Texture + Palette VRAM (for browser context rebuilds).
    pub fn request_full_sync(&mut self) {
        self.need_full_vram_sync = true;
        self.pending_tex_dirty = [u64::MAX; 16];
        self.pending_pal_dirty = [u64::MAX; 4];
        self.force_rerender_3d = true;
        self.captures = [CachedCapture::default(); 4];
        self.reset_captures_flag = true;
    }

    /// Returns true if at least one 2D frame has been captured and is ready for presentation.
    #[must_use]
    pub const fn has_frame(&self) -> bool {
        self.has_2d
    }

    /// Returns the scaled, rotated output dimensions for `present`.
    #[must_use]
    pub fn output_dimensions(&self, present: PresentLayout) -> (u32, u32) {
        present.layout.dimensions_scaled_rotated(
            present.gap,
            self.config.render_scale,
            present.rotation,
        )
    }

    fn valid_capture_mask(&mut self, vram: &Vram) -> u32 {
        let mut mask = 0u32;
        for (bank, cap) in self.captures.iter_mut().enumerate() {
            if cap.valid {
                if vram.bank_cpu_gen[bank] == cap.cpu_gen {
                    mask |= 1u32 << bank;
                } else {
                    cap.valid = false;
                }
            }
        }
        mask
    }

    fn collect_dirty_spans(
        data: &[u8],
        dirty: &[u64],
        full_sync: bool,
        spans: &mut Vec<(u32, u32)>,
        bytes: &mut Vec<u8>,
    ) {
        spans.clear();
        bytes.clear();
        if full_sync {
            spans.push((0, data.len() as u32));
            bytes.extend_from_slice(data);
            return;
        }
        let mut run_start: Option<usize> = None;
        let mut emit_run = |start_blk: usize, end_blk: usize| {
            let off = start_blk * VRAM_BLOCK_BYTES;
            let end = (end_blk * VRAM_BLOCK_BYTES).min(data.len());
            if end > off {
                spans.push((off as u32, (end - off) as u32));
                bytes.extend_from_slice(&data[off..end]);
            }
        };
        for (wi, &word) in dirty.iter().enumerate() {
            let base = wi * 64;
            if word == u64::MAX {
                run_start.get_or_insert(base);
                continue;
            }
            if word == 0 {
                if let Some(s) = run_start.take() {
                    emit_run(s, base);
                }
                continue;
            }
            let mut bit = 0usize;
            while bit < 64 {
                let rem = word >> bit;
                if rem == 0 {
                    if let Some(s) = run_start.take() {
                        emit_run(s, base + bit);
                    }
                    break;
                }
                let gap = rem.trailing_zeros() as usize;
                if gap > 0 {
                    if let Some(s) = run_start.take() {
                        emit_run(s, base + bit);
                    }
                    bit += gap;
                }
                let ones = (!(word >> bit)).trailing_zeros() as usize;
                let run_len = ones.min(64 - bit);
                run_start.get_or_insert(base + bit);
                bit += run_len;
                if bit < 64 {
                    let s = run_start.take().unwrap();
                    emit_run(s, base + bit);
                }
            }
        }
        if let Some(s) = run_start {
            emit_run(s, dirty.len() * 64);
        }
    }

    /// Serializes the latest latched 3D + 2D DS frame into a self-contained `DS3D` packet.
    ///
    /// Clears one-shot per-frame 3D dirty flags after emission while preserving `display_3d`
    /// geometry and the 2D buffers so pausing or changing scale/layout can re-present cleanly.
    pub fn write_packet(&mut self, present: PresentLayout, out: &mut Vec<u8>) -> (u32, u32) {
        let scale = self.config.render_scale.clamp(1, 8);
        let (out_w, out_h) =
            present.layout.dimensions_scaled_rotated(present.gap, scale, present.rotation);
        let mult = present.layout.output_scale(scale) as i32;

        let mut rects = [[0i32; 4]; 3];
        let mut screens_packed = 0u32;
        let mut num_rects = 0u32;
        for placement in present
            .layout
            .placements_swapped(present.gap, present.swap_screens)
            .into_iter()
            .flatten()
        {
            let i = num_rects as usize;
            rects[i] = [
                placement.x as i32 * mult,
                placement.y as i32 * mult,
                placement.w as i32 * mult,
                placement.h as i32 * mult,
            ];
            let s_id = match placement.screen {
                DsScreen::Top => 0u32,
                DsScreen::Bottom => 1u32,
            };
            screens_packed |= s_id << (i * 8);
            num_rects += 1;
        }

        let has_3d = self.display_3d.dirty;
        let has_2d = self.has_2d;

        let mut flags = 0u32;
        if has_3d {
            flags |= DS3D_FLAG_HAS_3D;
        }
        if has_2d {
            flags |= DS3D_FLAG_HAS_2D;
        }
        if self.display_3d.clear_has_zero_alpha {
            flags |= DS3D_FLAG_CLEAR_ZERO_ALPHA;
        }
        if self.config.fxaa {
            flags |= DS3D_FLAG_FXAA;
        }
        if self.reset_captures_flag {
            flags |= DS3D_FLAG_RESET_CAPTURES;
        }

        let body_3d_bytes = if has_3d {
            DS3D_UNIFORMS_BYTES
                + self.display_3d.tex_spans.len() * 8
                + self.display_3d.tex_span_bytes.len()
                + self.display_3d.pal_spans.len() * 8
                + self.display_3d.pal_span_bytes.len()
                + (self.display_3d.opaque_batches.len() + self.display_3d.pass2_batches.len())
                    * DS3D_BATCH_BYTES
                + self.display_3d.polygons.len()
                + self.display_3d.vertices.len()
                + self.display_3d.indices.len() * 4
        } else {
            0
        };
        let body_2d_bytes =
            if has_2d { SCREEN_HEIGHT * DS3D_SCANLINE_BYTES + SCREEN_PIXELS * 4 * 3 } else { 0 };

        out.clear();
        out.reserve(DS3D_HEADER_BYTES + body_3d_bytes + body_2d_bytes);

        out.extend_from_slice(&DS3D_FORMAT);
        let header_words: [u32; 35] = [
            DS3D_VERSION,
            flags,
            scale,
            self.config.tex_filter.as_u32(),
            u32::from(self.display_3d.clear_stencil),
            self.valid_capture_mask,
            self.capture_dst_bank,
            self.capture_flags,
            out_w,
            out_h,
            present.rotation.as_u32(),
            num_rects,
            screens_packed,
            if has_3d { self.display_3d.vert_count } else { 0 },
            if has_3d { self.display_3d.indices.len() as u32 } else { 0 },
            if has_3d { self.display_3d.poly_count } else { 0 },
            if has_3d { self.display_3d.opaque_batches.len() as u32 } else { 0 },
            if has_3d { self.display_3d.pass2_batches.len() as u32 } else { 0 },
            if has_3d { self.display_3d.tex_spans.len() as u32 } else { 0 },
            if has_3d { self.display_3d.pal_spans.len() as u32 } else { 0 },
            0, // reserved
            rects[0][0] as u32,
            rects[0][1] as u32,
            rects[0][2] as u32,
            rects[0][3] as u32,
            rects[1][0] as u32,
            rects[1][1] as u32,
            rects[1][2] as u32,
            rects[1][3] as u32,
            rects[2][0] as u32,
            rects[2][1] as u32,
            rects[2][2] as u32,
            rects[2][3] as u32,
            0, // reserved
            0, // reserved
        ];
        for w in header_words {
            out.extend_from_slice(&w.to_le_bytes());
        }

        if has_3d {
            let s3d = &self.display_3d;
            for w in [
                s3d.uniforms.disp_cnt,
                s3d.uniforms.clear_attr1,
                s3d.uniforms.clear_attr2,
                s3d.uniforms.alpha_ref,
                s3d.uniforms.fog_color,
                s3d.uniforms.fog_offset,
                s3d.uniforms.fog_shift,
                scale,
                self.config.tex_filter.as_u32(),
                s3d.uniforms.pass_flags,
                0,
                0,
            ] {
                out.extend_from_slice(&w.to_le_bytes());
            }
            for &w in &s3d.uniforms.toon_table {
                out.extend_from_slice(&w.to_le_bytes());
            }
            for &w in &s3d.uniforms.edge_table {
                out.extend_from_slice(&w.to_le_bytes());
            }
            for &w in &s3d.uniforms.fog_table {
                out.extend_from_slice(&w.to_le_bytes());
            }

            let mut cursor = 0usize;
            for &(off, len) in &s3d.tex_spans {
                out.extend_from_slice(&off.to_le_bytes());
                out.extend_from_slice(&len.to_le_bytes());
                let n = len as usize;
                out.extend_from_slice(&s3d.tex_span_bytes[cursor..cursor + n]);
                cursor += n;
            }

            cursor = 0;
            for &(off, len) in &s3d.pal_spans {
                out.extend_from_slice(&off.to_le_bytes());
                out.extend_from_slice(&len.to_le_bytes());
                let n = len as usize;
                out.extend_from_slice(&s3d.pal_span_bytes[cursor..cursor + n]);
                cursor += n;
            }

            let write_batch = |out: &mut Vec<u8>, b: &DrawBatch| {
                let packed_flags = u32::from(b.kind as u8)
                    | (u32::from(b.is_line) << 4)
                    | (u32::from(b.depth_equal) << 5)
                    | (u32::from(b.depth_write) << 6)
                    | (u32::from(b.clear_shadow_mask) << 7)
                    | (u32::from(b.poly_id) << 8);
                out.extend_from_slice(&b.first_index.to_le_bytes());
                out.extend_from_slice(&b.index_count.to_le_bytes());
                out.extend_from_slice(&packed_flags.to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes());
            };
            for b in &s3d.opaque_batches {
                write_batch(out, b);
            }
            for b in &s3d.pass2_batches {
                write_batch(out, b);
            }

            out.extend_from_slice(&s3d.polygons);
            out.extend_from_slice(&s3d.vertices);
            for &idx in &s3d.indices {
                out.extend_from_slice(&idx.to_le_bytes());
            }
        }

        if has_2d {
            for line in self.scanlines.iter() {
                out.extend_from_slice(&line.bg0_hofs.to_le_bytes());
                out.extend_from_slice(&line.blend_cnt.to_le_bytes());
                out.extend_from_slice(&line.eva_evb_evy.to_le_bytes());
                out.extend_from_slice(&line.master_bright_a.to_le_bytes());
                out.extend_from_slice(&line.master_bright_b.to_le_bytes());
                out.extend_from_slice(&line.disp_flags.to_le_bytes());
                out.extend_from_slice(&line.cap_b_offset.to_le_bytes());
                out.extend_from_slice(&line.reserved.to_le_bytes());
            }
            for &px in self.engine_a_no3d.iter() {
                out.extend_from_slice(&px.to_le_bytes());
            }
            for &px in self.engine_a_3d_info.iter() {
                out.extend_from_slice(&px.to_le_bytes());
            }
            for &px in self.engine_b.iter() {
                out.extend_from_slice(&px.to_le_bytes());
            }
        }

        if has_3d {
            self.display_3d.dirty = false;
            self.display_3d.clear_vram_spans();
        }
        self.reset_captures_flag = false;
        self.capture_dst_bank = 0xFF;

        (out_w, out_h)
    }
}

impl HwGraphicsBackend for PacketGpuBackend {
    fn reset(&mut self) {
        self.captures = [CachedCapture::default(); 4];
        self.force_rerender_3d = true;
        self.need_full_vram_sync = true;
        self.reset_captures_flag = true;
        self.pending_tex_dirty = [u64::MAX; 16];
        self.pending_pal_dirty = [u64::MAX; 4];
        self.display_3d.clear_state();
        self.next_3d.clear_state();
        self.has_pending_next_3d = false;
        self.has_2d = false;
    }

    fn uses_cpu_readback_3d(&self) -> bool {
        true
    }

    fn render_3d(&mut self, gpu3d: &Gpu3d, vram: &Vram, tex_vram_dirty: bool) {
        if tex_vram_dirty {
            for (dst, &src) in self.pending_tex_dirty.iter_mut().zip(vram.dirty_tex_blocks.iter()) {
                *dst |= src;
            }
            for (dst, &src) in
                self.pending_pal_dirty.iter_mut().zip(vram.dirty_tex_pal_blocks.iter())
            {
                *dst |= src;
            }
        }
        let any_vram_dirty = self.need_full_vram_sync
            || self.pending_tex_dirty.iter().any(|&w| w != 0)
            || self.pending_pal_dirty.iter().any(|&w| w != 0);

        if gpu3d.render_frame_identical && !any_vram_dirty && !self.force_rerender_3d {
            return;
        }
        self.force_rerender_3d = false;

        self.next_3d.pack_from(gpu3d);
        if any_vram_dirty {
            let full = self.need_full_vram_sync;
            Self::collect_dirty_spans(
                &vram.flat_texture[..],
                &self.pending_tex_dirty,
                full,
                &mut self.next_3d.tex_spans,
                &mut self.next_3d.tex_span_bytes,
            );
            Self::collect_dirty_spans(
                &vram.flat_tex_pal[..],
                &self.pending_pal_dirty,
                full,
                &mut self.next_3d.pal_spans,
                &mut self.next_3d.pal_span_bytes,
            );
            self.need_full_vram_sync = false;
            self.pending_tex_dirty = [0; 16];
            self.pending_pal_dirty = [0; 4];
        } else {
            self.next_3d.clear_vram_spans();
        }
        self.has_pending_next_3d = true;
    }

    fn readback_3d_1x(&mut self, out: &mut [u32; SCREEN_PIXELS]) {
        // Handled in `dsemu-core` via `uses_cpu_readback_3d() == true`.
        out.fill(0);
    }

    fn finish_frame(&mut self, frame_2d: &HwFrame2d, vram: &Vram) {
        // Promote the 3D scene latched at the previous frame's `VCOUNT == 215` so it pairs with
        // this frame's `VCOUNT == 0..191` 2D layers (preserving exact DS hardware 3D/2D phase).
        if self.has_pending_next_3d {
            if self.display_3d.dirty
                && (!self.display_3d.tex_spans.is_empty() || !self.display_3d.pal_spans.is_empty())
            {
                self.need_full_vram_sync = true;
            }
            core::mem::swap(&mut self.display_3d, &mut self.next_3d);
            self.has_pending_next_3d = false;
        }

        self.valid_capture_mask = self.valid_capture_mask(vram);
        self.capture_dst_bank = 0xFF;
        self.capture_flags = 0;

        if let Some(cap) = frame_2d.capture {
            if cap.dst_bank < 4
                && cap.dst_offset == 0
                && cap.width == 256
                && cap.height == 192
                && cap.mode != 1
            {
                self.capture_dst_bank = u32::from(cap.dst_bank);
                let src_b_bank =
                    if cap.src_b_is_fifo || cap.src_b_bank >= 4 || cap.src_b_offset != 0 {
                        0xFu32
                    } else {
                        u32::from(cap.src_b_bank)
                    };
                self.capture_flags = u32::from(cap.src_a_is_3d)
                    | (u32::from(cap.mode) << 1)
                    | (u32::from(cap.eva) << 8)
                    | (u32::from(cap.evb) << 16)
                    | (src_b_bank << 24);
                self.captures[usize::from(cap.dst_bank)] =
                    CachedCapture { valid: true, cpu_gen: cap.bank_cpu_gen };
            } else if cap.dst_bank < 4 {
                self.captures[usize::from(cap.dst_bank)].valid = false;
            }
        }

        self.scanlines.copy_from_slice(&frame_2d.scanlines[..]);
        self.engine_a_no3d.copy_from_slice(&frame_2d.engine_a_no3d[..]);
        self.engine_a_3d_info.copy_from_slice(&frame_2d.engine_a_3d_info[..]);
        self.engine_b.copy_from_slice(&frame_2d.engine_b[..]);
        self.has_2d = true;
    }
}

#[cfg(test)]
mod tests {
    use dsemu_core::gpu::Gpu;

    use super::*;

    #[test]
    fn packet_backend_emits_valid_ds3d_header_vram_spans_and_2d_layers() {
        let mut gpu = Gpu::new();
        let mut backend = PacketGpuBackend::new(PacketConfig {
            render_scale: 4,
            tex_filter: PacketTexFilter::Bilinear,
            fxaa: true,
        });

        // Frame 1 latches 3D at VCOUNT 215; Frame 2 promotes it at VCOUNT 192 to pair with Frame 2's 2D.
        for _ in 0..2 {
            let _ = gpu.start_frame_with_hw(1, false, Some(&mut backend));
            for line in 0..263u32 {
                let _ = gpu.start_hblank_with_hw(line, Some(&mut backend));
                if line < 262 {
                    let _ = gpu.start_scanline_with_hw(line + 1, Some(&mut backend));
                }
            }
            gpu.finish_frame_with_hw(263, Some(&mut backend));
        }

        assert!(backend.has_frame());
        let mut pkt = Vec::new();
        let (w, h) = backend.write_packet(PresentLayout::default(), &mut pkt);
        assert_eq!((w, h), (1024, 1536));
        assert_eq!(&pkt[0..4], b"DS3D");
        let version = u32::from_le_bytes(pkt[4..8].try_into().unwrap());
        let flags = u32::from_le_bytes(pkt[8..12].try_into().unwrap());
        let scale = u32::from_le_bytes(pkt[12..16].try_into().unwrap());
        let out_w = u32::from_le_bytes(pkt[36..40].try_into().unwrap());
        let out_h = u32::from_le_bytes(pkt[40..44].try_into().unwrap());
        let tex_spans = u32::from_le_bytes(pkt[76..80].try_into().unwrap());
        let pal_spans = u32::from_le_bytes(pkt[80..84].try_into().unwrap());
        assert_eq!(version, DS3D_VERSION);
        assert_ne!(flags & DS3D_FLAG_HAS_3D, 0);
        assert_ne!(flags & DS3D_FLAG_HAS_2D, 0);
        assert_ne!(flags & DS3D_FLAG_FXAA, 0);
        assert_eq!(scale, 4);
        assert_eq!((out_w, out_h), (1024, 1536));
        assert_eq!(tex_spans, 1);
        assert_eq!(pal_spans, 1);
        assert_eq!(pkt.len() % 4, 0);
    }

    #[test]
    fn dirty_span_coalescing_tracks_exact_512_byte_blocks() {
        let mut data = vec![0u8; 4096];
        data[512..1536].fill(0xAA);
        data[3072..3584].fill(0x55);
        let dirty = [(1u64 << 1) | (1u64 << 2) | (1u64 << 6)];
        let mut spans = Vec::new();
        let mut bytes = Vec::new();
        PacketGpuBackend::collect_dirty_spans(&data, &dirty, false, &mut spans, &mut bytes);
        assert_eq!(spans, vec![(512, 1024), (3072, 512)]);
        assert_eq!(bytes.len(), 1536);
        assert!(bytes[..1024].iter().all(|&b| b == 0xAA));
        assert!(bytes[1024..].iter().all(|&b| b == 0x55));
    }
}
