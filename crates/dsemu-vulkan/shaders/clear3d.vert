#version 450

// Full-screen triangle for 3D clear pass (solid clear or VRAM C/D Clear Image).
layout(location = 0) out vec2 vUv;

void main() {
    vec2 pos = vec2((gl_VertexIndex == 1) ? 3.0 : -1.0, (gl_VertexIndex == 2) ? 3.0 : -1.0);
    vUv = pos * 0.5 + 0.5;
    gl_Position = vec4(pos, 0.0, 1.0);
}
