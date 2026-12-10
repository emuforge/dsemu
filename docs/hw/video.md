# 2D Graphics, VRAM, and Display Timing

The Nintendo DS has two 256x192 18-bit LCD screens driven by two independent 2D graphics engines (Engine A and Engine B), 656 KB of remappable VRAM across nine banks (A through I), 2 KB of Palette RAM, and 2 KB of OAM.

## Scanline Timing

Each standard frame consists of 263 scanlines at 2,130 master cycles (33.513982 MHz) per scanline, for 560,190 master cycles per frame (~59.826 Hz):

- **Active display:** `VCOUNT` 0..191. HBlank starts 1,584 master cycles (`48 + 256 * 6`) after scanline start.
- **VBlank:** `VCOUNT` 192..262. At line 192, VBlank flags and IRQs fire, VBlank DMAs start, the 3D geometry engine swaps polygon/vertex RAM banks and latches render registers, and display capture completes.
- **3D rendering start:** At HBlank of `VCOUNT` 215, the 3D renderer draws the latched frame so scanlines are ready for line 0.
- **Sprite pre-rendering:** Sprites are rendered one scanline ahead (line 0 sprites at `VCOUNT` 262 HBlank; line `n + 1` sprites at line `n` HBlank).

## VRAM Banks and Coherent Flat Mirrors

`dsemu-core` (`gpu::vram::Vram`) implements all nine VRAM banks (A-D 128 KB, E 64 KB, F/G/I 16 KB, H 32 KB) with bitmask mapping tables for LCDC, Engine A/B BG and OBJ, extended palettes, 3D textures, 3D texture palettes, and ARM7 VRAM.

To keep the software 2D and 3D renderers fast without losing bank-overlap semantics, every CPU or capture write sets a 512-byte dirty bit on the target bank. Before a scanline or 3D frame reads a VRAM region, `Vram` synchronizes only the dirty 512-byte blocks or remapped slices into linear flat buffers (`flat_abg`, `flat_bbg`, `flat_aobj`, `flat_bobj`, `flat_*_ext_pal`, `flat_texture`, `flat_tex_pal`).

## 2D Engines A and B

`gpu::gpu2d::Gpu2d` implements:

- Delayed `DISPCNT` layer/OBJ/forced-blank latching across scanlines.
- BG modes 0 through 7 (Text, Affine, Extended affine/256-color bitmap/direct-color bitmap, Large 512x1024 bitmap on Engine A, and 3D BG0 compositing on Engine A).
- Normal, rotscale, bitmap, and OBJ-window sprites with horizontal and vertical mosaic.
- Window 0, Window 1, OBJ window, and outside window masking.
- 4-bit alpha blending, 5-bit 3D-over-2D blending, brightness increase/decrease, and per-screen `MASTER_BRIGHT`.
- Engine A display modes 0 (off), 1 (normal 2D/3D), 2 (LCDC VRAM direct), and 3 (main-memory `DISP_MMEM_FIFO`), plus `DISPCAPCNT` display capture back into VRAM banks A-D.
