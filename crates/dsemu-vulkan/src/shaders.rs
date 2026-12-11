//! Pre-compiled SPIR-V shaders for `dsemu-vulkan`.
//!
//! Run `shaders/build.sh` (requires `glslc`) after modifying any `.vert`, `.frag`, or `.comp` file.

macro_rules! shader {
    ($name:ident, $file:literal) => {
        pub(crate) const $name: &[u8] = include_bytes!(concat!("../shaders/spv/", $file, ".spv"));
    };
}

shader!(CLEAR3D_VERT, "clear3d.vert");
shader!(CLEAR3D_FRAG, "clear3d.frag");
shader!(POLY3D_VERT, "poly3d.vert");
shader!(POLY3D_FRAG, "poly3d.frag");
shader!(POST3D_VERT, "post3d.vert");
shader!(POST3D_FRAG, "post3d.frag");
shader!(COMPOSITE2D_COMP, "composite2d.comp");
shader!(PRESENT_COMP, "present.comp");

/// Converts an embedded SPIR-V byte slice into aligned `u32` words for Vulkan.
#[must_use]
pub(crate) fn spirv_words(bytes: &[u8]) -> Vec<u32> {
    assert!(bytes.len().is_multiple_of(4), "SPIR-V byte length must be a multiple of 4");
    bytes.as_chunks::<4>().0.iter().copied().map(u32::from_le_bytes).collect()
}
