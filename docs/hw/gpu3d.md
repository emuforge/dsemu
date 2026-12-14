# 3D Geometry Engine, Software Rasterizer, and Vulkan

The Nintendo DS 3D pipeline separates fixed-function vertex transformation and clipping
(`crates/dsemu-core/src/gpu/gpu3d.rs`) from scanline rasterization, which runs either on the
exact CPU software rasterizer (`SoftRenderer3d`) or on the optional Vulkan hardware backend
(`crates/dsemu-vulkan`).

## Geometry Engine (`gpu3d.rs`)

ARM9 submits packed 32-bit geometry commands to `GXFIFO` (`0x0400_0400`..`0x0400_043F`) or direct
command ports (`0x0400_0440`..`0x0400_05FF`), often fed by ARM9 DMA channel mode `0x07`
(112-word bursts):

- **FIFO & stalls:** 256-entry `GXFIFO`, 4-entry command pipe, and 64-entry stall queue. Filling
  the FIFO stalls ARM9 until `Gpu3d` drains commands; `GXSTAT` (`0x0400_0600`) drives
  `IRQ_GXFIFO` (bit 21) when the FIFO is empty or under half full.
- **Matrix stacks:** 4x4 fixed-point (`4.12`) stacks for Projection (depth 1), Position/Vector
  (depth 32, shared index), and Texture (depth 1), with a dirty-tracked clip matrix (`Pos * Proj`)
  and hardware `BOX_TEST`, `POS_TEST`, and `VEC_TEST` queries.
- **Lighting & materials:** 4 directional lights (`LIGHT_VECTOR`, `LIGHT_COLOR`), diffuse,
  ambient, specular (with 128-byte shininess table), and emission terms, plus normal/texcoord
  transform modes (modes 0..3).
- **Primitive assembly & clipping:** Triangles, quads, triangle strips, and quad strips; 6-plane
  view-frustum clipping; front/back culling; viewport transform; W/Z depth normalization; and
  opaque/translucent Y-sorting into double-buffered **Vertex RAM** (`6,144` vertices/bank) and
  **Polygon RAM** (`2,048` polygons/bank).
- **Safe Rust storage:** Vertex and polygon links use `u32` indices into boxed arrays rather than
  raw pointers, keeping `dsemu-core` under `#![forbid(unsafe_code)]`.

## Exact CPU software rasterizer (`SoftRenderer3d`)

Implements `Gpu3dRenderer` (`gpu/gpu3d_soft.rs`) at native `256 x 192` fixed-point precision:

- Perspective-correct (`W`-weighted) and linear `Interpolator` units plus hardware `Slope` edge
  stepping and X-major / Y-major anti-aliasing coverage.
- All 7 Nintendo DS texture formats: A3I5, 4-color, 16-color, 256-color, 4x4 compressed texels
  (with Slot 1 palette-info modes 0..3), A5I3, and 15-bit direct color.
- Modulate, decal, toon (32-entry `TOON_TABLE`), highlight, wireframe, shadow-mask stencil, and
  shadow-volume (`poly_id = 0` mask + shadow volume) blending modes.
- Two-layer `258 x 194` (1-pixel border) color/depth/attribute buffers supporting edge marking
  (`EDGE_COLOR`), depth fog (`FOG_TABLE`), and edge anti-aliasing.
- Frame-identical detection skips re-rasterization when neither geometry/render registers nor
  texture VRAM changed.

## Hardware Vulkan renderer and layered compositor (`crates/dsemu-vulkan`)

Implements `HwGraphicsBackend` (`gpu::hw`) on `ash` (Vulkan 1.1+, with bundled MoltenVK on macOS
and iOS):

- **Uber-shader 3D pipeline:** Renders the `Gpu3d` polygon list directly at `1x` (`256x192`)
  through `8x` (`2048x1536`) internal resolution, decoding all 7 DS texture formats from
  incrementally uploaded dirty 512-byte VRAM blocks and supporting nearest, bilinear, and
  anisotropic (`4x`/`16x`) texture filtering.
- **Layered 2D/3D compositor:** Composites scaled 3D output with Engine A and Engine B 2D layers
  (preserving 2D-over-3D and 3D-over-2D priority, windows, alpha blending, and `MASTER_BRIGHT`),
  tracks hi-res `DISPCAPCNT` captures for dual-screen 3D titles, applies optional FXAA, and lays
  out both screens in Vertical, Horizontal, Hybrid Top/Bottom, or single-screen layouts with
  screen gap, swap, and `0`/`90`/`180`/`270`-degree rotation.
- **Zero-copy presentation:** On Unix hosts supporting external memory/semaphore FDs, exports
  rendered images directly to `forge-app`'s OpenGL presenter (`share.rs`); otherwise reads back
  or falls back automatically to `SoftRenderer3d` when no Vulkan GPU is available.

### Step-by-step: from `SwapBuffers` to presented Vulkan frame

1. ARM9 finishes submitting polygons and writes `SWAP_BUFFERS` (`0x0400_0540`, choosing W-buffering
   and translucent Y-sorting flags). `Gpu3d` stalls further geometry until VBlank.
2. At `VCOUNT = 192`, `gpu.rs` swaps the active/render Vertex and Polygon RAM banks and latches
   `DISP3DCNT`, toon/edge/fog tables, and clear color/depth.
3. Under `SoftRenderer3d`, line `215` HBlank rasterizes the polygons into the 256x192 3D line
   buffer for the next frame's 2D Engine A compositor.
4. Under `dsemu-vulkan`, `Vram` uploads only dirty 512-byte texture/palette blocks, the GPU
   rasterizes the scaled 3D scene and composites it with the 2D Engine A/B layers (plus any
   tracked hi-res `DISPCAPCNT` target), runs optional FXAA, and presents the final layout in a
   batched submit.

## Sources and known gaps

- **Sources:** Ported from melonDS (`GPU3D.cpp`, `GPU3D_Soft.cpp`) and GBATEK; `dsemu-vulkan`
  was written specifically for dsemu.
- **Known gaps:** Hardware Vulkan rasterization can differ by single edge pixels from
  `SoftRenderer3d`'s exact fixed-point integer coverage rules (`dsemu-dev vk-compare` measures
  1x parity); WebAssembly uses `SoftRenderer3d` exclusively.
