#!/usr/bin/env bash
# Compiles GLSL 450 uber-shaders in crates/dsemu-vulkan/shaders/ to SPIR-V.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p spv

for src in clear3d.vert clear3d.frag poly3d.vert poly3d.frag post3d.vert post3d.frag composite2d.comp present.comp; do
    glslc --target-env=vulkan1.0 -O "$src" -o "spv/${src}.spv"
done
echo "Compiled all dsemu-vulkan shaders to spv/"
