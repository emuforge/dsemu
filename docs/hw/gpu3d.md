# 3D Geometry Engine and Software Rasterizer

The Nintendo DS 3D hardware splits into a fixed-function Geometry Engine (`gpu::gpu3d::Gpu3d`) and a scanline rasterizer behind the pluggable `gpu::gpu3d_soft::Gpu3dRenderer` trait.

## Geometry Engine

`Gpu3d` faithfully ports melonDS's command pipeline and fixed-point math:

- **GXFIFO and stall handling:** 256-entry command FIFO, 4-entry command pipe, and 64-entry stall queue, with ARM9 GXFIFO DMA (mode `0x07`) and `IRQ_GXFIFO` (bit 21) support.
- **Matrix stacks:** Projection (depth 1), Position/Vector (depth 32), and Texture (depth 1) 4x4 fixed-point (4.12) matrices with dirty-tracked clip matrix (`Pos * Proj`).
- **Lighting and material pipeline:** 4 directional lights, diffuse/ambient/specular/emission terms, 128-byte shininess table, and hardware normal/texcoord transform modes.
- **Primitive assembly and clipping:** Triangles, quads, triangle strips, and quad strips; 6-plane frustum clipping; front/back culling; viewport transform; Z/W normalization; and Y-sorting into double-buffered Vertex RAM (6,144 vertices per bank) and Polygon RAM (2,048 polygons per bank).

All vertex and polygon references use `u32` indices into boxed arrays rather than raw pointers, keeping `dsemu-core` under `#![forbid(unsafe_code)]`.

## Pluggable `Gpu3dRenderer` and Software Rasterizer

`SoftRenderer3d` implements `Gpu3dRenderer` with hardware-accurate 256x192 fixed-point rasterization:

- Perspective-correct (`W`-weighted) and linear `Interpolator` units matching hardware precision, plus `Slope` edge stepping and X-major / Y-major anti-aliasing coverage.
- All 7 Nintendo DS texture formats: A3I5, 4-color, 16-color, 256-color, 4x4 texel compressed (with Slot 1 palette info modes 0..3), A5I3, and 15-bit direct color.
- Modulate, decal, toon, highlight, wireframe, shadow-mask stencil, and shadow-volume blending modes.
- Two-layer color/depth/attribute buffers (258x194 with a 1-pixel border) for edge marking, depth fog, and edge anti-aliasing.
- Frame-identical detection skipping re-rasterization when neither geometry/render registers nor texture VRAM changed.

Because `Gpu3dRenderer` consumes only `&Gpu3d` and `&mut Vram`, a future ground-up Vulkan 3D renderer can be added as an optional backend without changing the Geometry Engine.
