# 2D Graphics, VRAM, and Display Timing

The Nintendo DS drives two `256 x 192` 18-bit RGB666 LCDs using two independent 2D engines
(Engine A and Engine B), `656 KiB` of remappable VRAM across nine banks (`A`..`I`), `2 KiB` of
Palette RAM, and `2 KiB` of OAM (`crates/dsemu-core/src/gpu/mod.rs`, `gpu2d.rs`, `vram.rs`).

## Scanline and frame timing

Each frame spans `263` scanlines at `2,130` system cycles (`33.513982 MHz`) per line =
`560,190` system cycles per frame (`~59.8261 Hz`):

| Phase | `VCOUNT` | Key hardware actions |
|---|---|---|
| Active HDraw | `0..=191` (`0..1584` ticks) | Active pixel output (`48 + 256 * 6 = 1,584` ticks); Engine A/B render line `y` |
| Active HBlank | `0..=191` (`1584..2130` ticks) | HBlank flag/IRQ/DMA fire; sprites for line `y + 1` pre-render; affine BGs step |
| VBlank entry | `192` | VBlank flag/IRQ/DMA fire; `Gpu3d` swaps vertex/polygon RAM and latches render registers; `DISPCAPCNT` capture finishes; `dsemu-vulkan` composites frame |
| 3D rasterization start | `215` HBlank | `SoftRenderer3d` rasterizes latched 3D polygons so scanline 0 is ready |
| Last VBlank line | `262` HBlank | Sprites for scanline `0` pre-render; `LCD_FINISH_FRAME` swaps front/back buffers |

## VRAM bank map (`VRAMCNT_A..I` at `0x0400_0240`..`0x0400_0249`)

| Bank | Size | Possible mappings |
|---|---:|---|
| A, B | 128 KiB each | LCDC, Engine A BG, Engine A OBJ, 3D Texture slots 0..3 |
| C | 128 KiB | LCDC, Engine A BG, Engine B BG, 3D Texture, ARM7 VRAM (`0x0600_0000`) |
| D | 128 KiB | LCDC, Engine A BG, Engine B OBJ, 3D Texture, ARM7 VRAM (`0x0600_0000`) |
| E | 64 KiB | LCDC, Engine A BG, Engine A OBJ, Engine A BG Ext Palette, 3D Texture Palette |
| F, G | 16 KiB each | LCDC, Engine A BG/OBJ, Engine A BG/OBJ Ext Palette, 3D Texture Palette |
| H | 32 KiB | LCDC, Engine B BG, Engine B BG Ext Palette |
| I | 16 KiB | LCDC, Engine B BG, Engine B OBJ, Engine B OBJ Ext Palette |

### Dirty-tracked coherent flat mirrors (`vram.rs`)

Because multiple banks can overlap in the same logical region (hardware ORs overlapping reads),
every CPU or display-capture write marks a **512-byte dirty bit** on the target bank. Before a
scanline or 3D frame reads a region, `Vram` synchronizes only the dirty 512-byte blocks or
remapped slices into linear flat buffers (`flat_abg`, `flat_bbg`, `flat_aobj`, `flat_bobj`,
`flat_*_ext_pal`, `flat_texture`, `flat_tex_pal`), and `dsemu-vulkan` uploads only dirty blocks
to GPU memory.

## 2D Engines A and B (`gpu2d.rs`)

Engine A (`0x0400_0000`) and Engine B (`0x0400_1000`) implement:

- **Delayed `DISPCNT` latching:** layer enables, OBJ enable, and forced blank apply across
  scanline boundaries matching hardware.
- **BG modes 0..7:** Text (4bpp/8bpp + extended palettes), Affine, Extended (16-bit affine
  tilemap, 256-color bitmap, or 15-bit direct bitmap), Large `512x1024` 256-color bitmap
  (Engine A Mode 6), and 3D BG0 compositing (Engine A when `DISPCNT` bit 3 is set).
- **Sprites (OAM):** Normal, rotscale (32 affine matrices), direct-color bitmap sprites,
  OBJ-window sprites, 1D/2D mapping, and horizontal/vertical mosaic, backed by RGB18 palette and
  OAM caches.
- **Windows and color effects:** `WIN0`, `WIN1`, `OBJWIN`, `WINOUT`, 4-bit 2D alpha blending,
  5-bit 3D-over-2D alpha blending, brightness increase/decrease, and per-screen `MASTER_BRIGHT`.
- **Engine A display modes:** `0` Display off, `1` Normal 2D/3D, `2` Direct LCDC VRAM display
  (banks A..D), `3` Main-memory `DISP_MMEM_FIFO` display, plus `POWCNT1` bit 15 (`screen_swap`)
  choosing which engine feeds the top versus bottom LCD.

### Step-by-step: dual-screen 3D via `DISPCAPCNT` display capture

Many Nintendo DS titles render 3D scenes on both screens by alternating the single 3D engine each
frame and capturing Engine A into VRAM:

1. On frame `N`, the game points Engine A to the top screen (`POWCNT1`), enables `DISPCAPCNT`
   (`0x0400_0064`) targeting VRAM Bank C (mapped as LCDC), and renders top-screen 3D.
2. During scanlines `0..=191`, `gpu.rs` captures each composited 2D+3D (or 3D-only) scanline into
   Bank C (and under `dsemu-vulkan`, tracks a high-resolution captured texture alongside the raw
   VRAM capture so dual-screen 3D stays sharp at 2x..8x scale).
3. On frame `N + 1`, the game maps Bank C as Engine B's bitmap background (displaying the captured
   top/bottom frame) while Engine A renders the other screen's 3D scene.

## Sources and known gaps

- **Sources:** Ported from melonDS (`GPU.cpp`, `GPU2D.cpp`, `GPU2D_Soft.cpp`) and GBATEK.
- **Known gaps:** Mid-scanline 2D register changes take effect at scanline granularity; under
  `dsemu-vulkan`, 2D layers remain natively crisp while 3D layers and tracked `DISPCAPCNT`
  captures scale up to 8x.
