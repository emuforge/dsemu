//! Low-level Vulkan backend built on `ash` (`#![allow(unsafe_code)]` isolated to this module).
//!
//! Uses a lean uber-shader pipeline compiled once at startup, pre-allocated persistent
//! buffers, and explicit pipeline barriers. Dynamically loads Vulkan (or MoltenVK on macOS)
//! with no compile-time SDK link dependency.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char};
use std::ptr::NonNull;
use std::slice;
use std::sync::{Arc, Mutex, OnceLock};

use ash::vk;
use dsemu_core::gpu::hw::{HwFrame2d, ScanlineMeta};
use dsemu_core::gpu::vram::Vram;
use dsemu_core::gpu::{
    DsScreen, SCREEN_HEIGHT, SCREEN_PIXELS, SCREEN_WIDTH, ScreenLayout, ScreenRotation,
};

use crate::geometry::{
    BatchKind, DrawBatch, GpuPolygon, GpuVertex, MAX_GPU_INDICES, MAX_GPU_POLYGONS,
    MAX_GPU_VERTICES, PackedFrame3d, Uniforms3d,
};
use crate::shaders::{self, spirv_words};
use crate::{DeviceInfo, DeviceKind, Error};

/// Push constants for `poly3d.frag`.
#[repr(C)]
#[derive(Clone, Copy)]
struct PolyPush {
    pass_mode: u32,
    alpha_blend: u32,
}

/// Push constants for `composite2d.comp`.
#[repr(C)]
#[derive(Clone, Copy)]
struct CompositePush {
    scale: u32,
    valid_capture_mask: u32,
    capture_dst_bank: u32,
    capture_flags: u32,
}

/// Presentation parameters for `present.comp`.
#[derive(Clone, Copy)]
pub(crate) struct PresentParams {
    pub layout: ScreenLayout,
    pub gap: u32,
    pub rotation: ScreenRotation,
    pub swap_screens: bool,
    pub fxaa: bool,
}

/// Uniform buffer for `present.comp` (`std140`, 96 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct PresentUniforms {
    pub out_w: u32,
    pub out_h: u32,
    pub stride_u32: u32,
    pub fxaa_enabled: u32,
    pub num_rects: u32,
    pub rotation: u32,
    pub pad1: u32,
    pub pad2: u32,
    pub rects: [[i32; 4]; 3],
    pub screens: [u32; 4],
}

fn vk_err(what: &str, r: vk::Result) -> Error {
    Error { device_lost: r == vk::Result::ERROR_DEVICE_LOST, message: format!("{what}: {r:?}") }
}

fn msg_err(what: impl Into<String>) -> Error {
    Error { device_lost: false, message: what.into() }
}

/// Converts a `#[repr(C)]` slice to bytes without copying.
fn slice_as_bytes<T: Copy>(data: &[T]) -> &[u8] {
    // SAFETY: `T` is `Copy` and `#[repr(C)]` with no padding reads from uninitialized memory
    // (all structs passed here are fully initialized plain-old-data fields).
    unsafe { slice::from_raw_parts(data.as_ptr().cast::<u8>(), std::mem::size_of_val(data)) }
}

/// Process-wide Vulkan instance (shared across all devices/renderers so the Vulkan loader
/// never concurrently `dlopen`/`dlclose`s ICDs during instance creation/destruction).
static VULKAN_INSTANCE: OnceLock<Result<Arc<VkInstance>, String>> = OnceLock::new();
/// Serializes logical device creation and destruction against non-thread-safe ICD global state.
static DEVICE_LIFECYCLE_LOCK: Mutex<()> = Mutex::new(());

pub(crate) struct VkInstance {
    pub instance: ash::Instance,
    _entry: ash::Entry,
}

fn shared_instance() -> Result<Arc<VkInstance>, Error> {
    let res = VULKAN_INSTANCE.get_or_init(|| {
        let entry = load_entry_uncached().map_err(|e| e.message)?;
        // SAFETY: Queries loader version with valid entry.
        let api_version = unsafe { entry.try_enumerate_instance_version() }
            .ok()
            .flatten()
            .unwrap_or(vk::API_VERSION_1_0);
        let target_version = if api_version >= vk::API_VERSION_1_1 {
            vk::API_VERSION_1_1
        } else {
            vk::API_VERSION_1_0
        };

        let app_name = CString::new("dsemu").unwrap();
        let app_info = vk::ApplicationInfo::default()
            .application_name(&app_name)
            .engine_name(&app_name)
            .api_version(target_version);

        // SAFETY: Queries available instance extensions.
        let available =
            unsafe { entry.enumerate_instance_extension_properties(None) }.unwrap_or_default();
        let has_ext = |name: &CStr| {
            available.iter().any(|p| {
                // SAFETY: Vulkan guarantees null-terminated UTF-8 extension names.
                unsafe { CStr::from_ptr(p.extension_name.as_ptr()) == name }
            })
        };

        let mut exts: Vec<*const c_char> = Vec::new();
        let mut flags = vk::InstanceCreateFlags::empty();
        let portability = ash::khr::portability_enumeration::NAME;
        if has_ext(portability) {
            exts.push(portability.as_ptr());
            flags |= vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR;
        }

        let create_info = vk::InstanceCreateInfo::default()
            .application_info(&app_info)
            .enabled_extension_names(&exts)
            .flags(flags);

        // SAFETY: All pointers in `create_info` live through `create_instance`.
        let instance = unsafe { entry.create_instance(&create_info, None) }
            .map_err(|e| format!("vkCreateInstance: {e:?}"))?;
        Ok(Arc::new(VkInstance { instance, _entry: entry }))
    });
    res.clone().map_err(msg_err)
}

fn load_entry_uncached() -> Result<ash::Entry, Error> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        let mut paths = Vec::new();
        #[cfg(target_os = "macos")]
        {
            if let Ok(exe) = std::env::current_exe()
                && let Some(contents) = exe.parent().and_then(std::path::Path::parent)
            {
                paths.push(contents.join("Frameworks/libMoltenVK.dylib"));
            }
            paths.extend(
                [
                    "libvulkan.1.dylib",
                    "libvulkan.dylib",
                    "/opt/homebrew/lib/libvulkan.1.dylib",
                    "/opt/homebrew/opt/molten-vk/lib/libMoltenVK.dylib",
                    "/usr/local/lib/libvulkan.1.dylib",
                    "/usr/local/lib/libMoltenVK.dylib",
                ]
                .map(std::path::PathBuf::from),
            );
        }
        #[cfg(target_os = "ios")]
        {
            if let Ok(exe) = std::env::current_exe()
                && let Some(dir) = exe.parent()
            {
                paths.push(dir.join("Frameworks/MoltenVK.framework/MoltenVK"));
                paths.push(dir.join("Frameworks/libMoltenVK.dylib"));
            }
            paths.extend(
                ["MoltenVK.framework/MoltenVK", "libMoltenVK.dylib"].map(std::path::PathBuf::from),
            );
        }
        let mut last = None;
        for path in paths {
            if path.is_absolute() && !path.exists() {
                continue;
            }
            // SAFETY: Loads a trusted Vulkan loader or MoltenVK library; kept alive by `VULKAN_INSTANCE`.
            match unsafe { ash::Entry::load_from(&path) } {
                Ok(entry) => return Ok(entry),
                Err(e) => last = Some(e),
            }
        }
        Err(msg_err(match last {
            Some(e) => format!("no Vulkan loader or MoltenVK found: {e}"),
            None => "no Vulkan loader or MoltenVK found".into(),
        }))
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        // SAFETY: Loads the system Vulkan loader; kept alive by `VULKAN_INSTANCE`.
        unsafe { ash::Entry::load() }.map_err(|e| msg_err(format!("no Vulkan loader: {e}")))
    }
}

fn create_instance() -> Result<Arc<VkInstance>, Error> {
    shared_instance()
}

fn find_graphics_compute_queue(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
) -> Option<u32> {
    // SAFETY: `physical` belongs to `instance`.
    let families = unsafe { instance.get_physical_device_queue_family_properties(physical) };
    let needed = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE;
    families
        .iter()
        .enumerate()
        .find(|(_, props)| props.queue_count > 0 && props.queue_flags.contains(needed))
        .map(|(i, _)| i as u32)
}

fn query_device_uuids(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    api_version: u32,
) -> ([u8; 16], [u8; 16]) {
    if api_version < vk::API_VERSION_1_1 {
        return ([0; 16], [0; 16]);
    }
    let mut id_props = vk::PhysicalDeviceIDProperties::default();
    let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut id_props);
    // SAFETY: Vulkan 1.1+ guarantees `get_physical_device_properties2`; `id_props` lives through call.
    unsafe { instance.get_physical_device_properties2(physical, &mut props2) };
    (id_props.device_uuid, id_props.driver_uuid)
}

/// Enumerates all Vulkan devices supporting graphics and compute queues.
pub(crate) fn enumerate_devices() -> Result<Vec<DeviceInfo>, Error> {
    let inst = create_instance()?;
    // SAFETY: Valid instance.
    let physicals = unsafe { inst.instance.enumerate_physical_devices() }
        .map_err(|e| vk_err("vkEnumeratePhysicalDevices", e))?;

    let mut result = Vec::new();
    for physical in physicals {
        if find_graphics_compute_queue(&inst.instance, physical).is_none() {
            continue;
        }
        // SAFETY: Valid physical device.
        let props = unsafe { inst.instance.get_physical_device_properties(physical) };
        // SAFETY: Vulkan guarantees null-terminated ASCII/UTF-8 device name.
        let name =
            unsafe { CStr::from_ptr(props.device_name.as_ptr()) }.to_string_lossy().into_owned();
        let kind = match props.device_type {
            vk::PhysicalDeviceType::DISCRETE_GPU => DeviceKind::Discrete,
            vk::PhysicalDeviceType::INTEGRATED_GPU => DeviceKind::Integrated,
            vk::PhysicalDeviceType::CPU => DeviceKind::Cpu,
            _ => DeviceKind::Other,
        };
        let (device_uuid, driver_uuid) =
            query_device_uuids(&inst.instance, physical, props.api_version);
        result.push(DeviceInfo {
            name,
            kind,
            is_cpu: kind == DeviceKind::Cpu,
            device_uuid,
            driver_uuid,
        });
    }
    Ok(result)
}

/// Owned Vulkan buffer with bound memory and optional persistent host mapping.
pub(crate) struct GpuBuffer {
    device: Arc<VkDeviceInner>,
    pub buffer: vk::Buffer,
    pub memory: vk::DeviceMemory,
    pub size: u64,
    mapped: Option<NonNull<u8>>,
}

// SAFETY: `GpuBuffer` is owned exclusively (never shared across threads without `&mut` or sync).
unsafe impl Send for GpuBuffer {}

impl Drop for GpuBuffer {
    fn drop(&mut self) {
        // SAFETY: Caller waits for device idle or fence before dropping resources.
        unsafe {
            if self.mapped.is_some() {
                self.device.device.unmap_memory(self.memory);
            }
            self.device.device.destroy_buffer(self.buffer, None);
            self.device.device.free_memory(self.memory, None);
        }
    }
}

impl GpuBuffer {
    pub(crate) fn write_bytes(&mut self, offset: usize, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        assert!(offset + bytes.len() <= self.size as usize, "GpuBuffer write out of bounds");
        let ptr = self.mapped.expect("GpuBuffer is not host-mapped");
        // SAFETY: `ptr` points to a persistently mapped region of `self.size` bytes; bounds checked above.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.as_ptr().add(offset), bytes.len());
        }
    }

    pub(crate) fn read_bytes(&self, offset: usize, dst: &mut [u8]) {
        if dst.is_empty() {
            return;
        }
        assert!(offset + dst.len() <= self.size as usize, "GpuBuffer read out of bounds");
        let ptr = self.mapped.expect("GpuBuffer is not host-mapped");
        // SAFETY: `ptr` points to a persistently mapped region of `self.size` bytes; bounds checked above.
        unsafe {
            std::ptr::copy_nonoverlapping(ptr.as_ptr().add(offset), dst.as_mut_ptr(), dst.len());
        }
    }
}

/// Owned Vulkan 2D image + memory + primary view (and optional secondary depth-only view).
pub(crate) struct GpuImage {
    device: Arc<VkDeviceInner>,
    pub image: vk::Image,
    pub memory: vk::DeviceMemory,
    pub view: vk::ImageView,
    pub depth_view: Option<vk::ImageView>,
    pub layout: vk::ImageLayout,
}

impl Drop for GpuImage {
    fn drop(&mut self) {
        // SAFETY: Device is idle before tearing down images.
        unsafe {
            if let Some(dv) = self.depth_view {
                self.device.device.destroy_image_view(dv, None);
            }
            self.device.device.destroy_image_view(self.view, None);
            self.device.device.destroy_image(self.image, None);
            self.device.device.free_memory(self.memory, None);
        }
    }
}

/// Shared logical device handle so buffers, images, and shared slots outlive/drop cleanly.
pub(crate) struct VkDeviceInner {
    pub _instance: Arc<VkInstance>,
    pub device: ash::Device,
    #[cfg(unix)]
    pub queue_family: u32,
    pub queue: vk::Queue,
    pub mem_props: vk::PhysicalDeviceMemoryProperties,
    pub device_info: DeviceInfo,
    pub depth_format: vk::Format,
    #[cfg(unix)]
    pub external_memory_fd: Option<ash::khr::external_memory_fd::Device>,
    #[cfg(unix)]
    pub external_semaphore_fd: Option<ash::khr::external_semaphore_fd::Device>,
    #[cfg(unix)]
    pub can_dmabuf: bool,
    #[cfg(any(target_os = "android", target_os = "macos"))]
    physical: vk::PhysicalDevice,
    /// Whether what [`forge_gpu_picture`] needs is on.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub shows_pictures: bool,
}

impl Drop for VkDeviceInner {
    fn drop(&mut self) {
        let _guard = DEVICE_LIFECYCLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: All child buffers/images/pipelines hold `Arc<VkDeviceInner>` and drop first.
        unsafe {
            let _ = self.device.device_wait_idle();
            self.device.destroy_device(None);
        }
    }
}

impl VkDeviceInner {
    pub(crate) fn find_memory_type(
        &self,
        type_bits: u32,
        flags: vk::MemoryPropertyFlags,
    ) -> Result<u32, Error> {
        for i in 0..self.mem_props.memory_type_count {
            if (type_bits & (1 << i)) != 0
                && self.mem_props.memory_types[i as usize].property_flags.contains(flags)
            {
                return Ok(i);
            }
        }
        Err(msg_err(format!("no suitable Vulkan memory type for flags {flags:?}")))
    }

    pub(crate) fn create_buffer(
        self: &Arc<Self>,
        size: u64,
        usage: vk::BufferUsageFlags,
        host_visible: bool,
    ) -> Result<GpuBuffer, Error> {
        let info = vk::BufferCreateInfo::default()
            .size(size.max(4))
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: Valid device and create info.
        let buffer = unsafe { self.device.create_buffer(&info, None) }
            .map_err(|e| vk_err("vkCreateBuffer", e))?;
        // SAFETY: Valid buffer.
        let reqs = unsafe { self.device.get_buffer_memory_requirements(buffer) };
        let wanted = if host_visible {
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT
        } else {
            vk::MemoryPropertyFlags::DEVICE_LOCAL
        };
        let mem_type = self.find_memory_type(reqs.memory_type_bits, wanted).or_else(|_| {
            // Fallback to host-visible if device-local isn't distinct (e.g., integrated/llvmpipe).
            self.find_memory_type(
                reqs.memory_type_bits,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            )
        })?;
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(reqs.size)
            .memory_type_index(mem_type);
        // SAFETY: Valid allocation info.
        let memory = unsafe { self.device.allocate_memory(&alloc, None) }.map_err(|e| {
            // SAFETY: Clean up newly created unused buffer on allocation failure.
            unsafe { self.device.destroy_buffer(buffer, None) };
            vk_err("vkAllocateMemory(buffer)", e)
        })?;
        // SAFETY: Offset 0 satisfies alignment; memory matches `reqs`.
        unsafe { self.device.bind_buffer_memory(buffer, memory, 0) }.map_err(|e| {
            // SAFETY: Clean up newly created unused buffer and memory on bind failure.
            unsafe {
                self.device.destroy_buffer(buffer, None);
                self.device.free_memory(memory, None);
            }
            vk_err("vkBindBufferMemory", e)
        })?;
        let mapped = if host_visible {
            // SAFETY: Memory is HOST_VISIBLE; mapping lives until `GpuBuffer::drop`.
            let ptr = unsafe {
                self.device.map_memory(memory, 0, reqs.size, vk::MemoryMapFlags::empty())
            }
            .map_err(|e| {
                // SAFETY: Clean up newly created unused buffer and memory on map failure.
                unsafe {
                    self.device.destroy_buffer(buffer, None);
                    self.device.free_memory(memory, None);
                }
                vk_err("vkMapMemory", e)
            })?;
            NonNull::new(ptr.cast::<u8>())
        } else {
            None
        };
        Ok(GpuBuffer { device: Arc::clone(self), buffer, memory, size: size.max(4), mapped })
    }

    pub(crate) fn create_image(
        self: &Arc<Self>,
        width: u32,
        height: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        aspect: vk::ImageAspectFlags,
        with_depth_only_view: bool,
    ) -> Result<GpuImage, Error> {
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D { width, height, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: Valid device and image info.
        let image = unsafe { self.device.create_image(&info, None) }
            .map_err(|e| vk_err("vkCreateImage", e))?;
        // SAFETY: Valid image.
        let reqs = unsafe { self.device.get_image_memory_requirements(image) };
        let mem_type = self
            .find_memory_type(reqs.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
            .or_else(|_| {
                self.find_memory_type(reqs.memory_type_bits, vk::MemoryPropertyFlags::empty())
            })?;
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(reqs.size)
            .memory_type_index(mem_type);
        // SAFETY: Valid memory allocation.
        let memory = unsafe { self.device.allocate_memory(&alloc, None) }.map_err(|e| {
            // SAFETY: Clean up newly created unused image on allocation failure.
            unsafe { self.device.destroy_image(image, None) };
            vk_err("vkAllocateMemory(image)", e)
        })?;
        // SAFETY: Offset 0 matches `reqs`.
        unsafe { self.device.bind_image_memory(image, memory, 0) }.map_err(|e| {
            // SAFETY: Clean up newly created unused image and memory on bind failure.
            unsafe {
                self.device.destroy_image(image, None);
                self.device.free_memory(memory, None);
            }
            vk_err("vkBindImageMemory", e)
        })?;

        let view_info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: aspect,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        // SAFETY: Valid image and view info.
        let view = unsafe { self.device.create_image_view(&view_info, None) }.map_err(|e| {
            // SAFETY: Clean up newly created unused image and memory on view creation failure.
            unsafe {
                self.device.destroy_image(image, None);
                self.device.free_memory(memory, None);
            }
            vk_err("vkCreateImageView", e)
        })?;

        let depth_view = if with_depth_only_view {
            let dv_info = vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(format)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::DEPTH,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                });
            // SAFETY: Valid depth-stencil image; DEPTH aspect view for sampling depth in post3d.
            let dv = unsafe { self.device.create_image_view(&dv_info, None) }.map_err(|e| {
                // SAFETY: Clean up newly created unused image, view, and memory on failure.
                unsafe {
                    self.device.destroy_image_view(view, None);
                    self.device.destroy_image(image, None);
                    self.device.free_memory(memory, None);
                }
                vk_err("vkCreateImageView(depth)", e)
            })?;
            Some(dv)
        } else {
            None
        };

        Ok(GpuImage {
            device: Arc::clone(self),
            image,
            memory,
            view,
            depth_view,
            layout: vk::ImageLayout::UNDEFINED,
        })
    }

    /// The ring of the pictures that the system shows from where they are.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub(crate) fn picture_ring(&self) -> Option<forge_gpu_picture::Ring> {
        if !self.shows_pictures {
            return None;
        }
        // SAFETY: The device was made from this instance with the extensions, and
        // `pictures::Pictures` frees the ring before it.
        unsafe {
            forge_gpu_picture::Ring::new(&self._instance.instance, self.physical, &self.device)
        }
    }

    #[cfg(unix)]
    pub(crate) fn can_share(&self) -> bool {
        self.external_memory_fd.is_some() && self.external_semaphore_fd.is_some()
    }

    #[cfg(unix)]
    pub(crate) fn can_export_dmabuf(&self) -> bool {
        self.external_memory_fd.is_some() && self.can_dmabuf
    }
}

/// Resolution-dependent render targets & framebuffers (rebuilt only when `render_scale` changes).
struct ScaleTargets {
    scale: u32,
    width: u32,
    height: u32,
    color3d: GpuImage,
    attr3d: GpuImage,
    depth3d: GpuImage,
    /// Double-buffered post-3D outputs so `render_3d` at VCOUNT 215 can render frame N+1
    /// while frame N's pending 2D composite + present still references frame N's 3D output.
    post3d: [GpuImage; 2],
    top_screen: GpuImage,
    bot_screen: GpuImage,
    capture_out: GpuImage,
    capture_banks: [GpuImage; 4],
    fb_pass1: vk::Framebuffer,
    fb_pass2: vk::Framebuffer,
    fb_post3d: [vk::Framebuffer; 2],
}

impl ScaleTargets {
    fn destroy(&mut self, device: &ash::Device) {
        // SAFETY: Caller waits for device idle before destroying framebuffers.
        unsafe {
            device.destroy_framebuffer(self.fb_pass1, None);
            device.destroy_framebuffer(self.fb_pass2, None);
            device.destroy_framebuffer(self.fb_post3d[0], None);
            device.destroy_framebuffer(self.fb_post3d[1], None);
        }
    }
}

/// Pre-built uber-shader pipelines (compiled once at device startup).
struct Pipelines {
    // Layouts & render passes
    dsl_3d: vk::DescriptorSetLayout,
    dsl_post3d: vk::DescriptorSetLayout,
    dsl_comp2d: vk::DescriptorSetLayout,
    dsl_present: vk::DescriptorSetLayout,

    pl_3d: vk::PipelineLayout,
    pl_post3d: vk::PipelineLayout,
    pl_comp2d: vk::PipelineLayout,
    pl_present: vk::PipelineLayout,

    rp_pass1: vk::RenderPass,
    rp_pass2: vk::RenderPass,
    rp_post3d: vk::RenderPass,

    // Pass 1 (Clear + Opaque)
    pipe_clear: vk::Pipeline,
    pipe_opaque_tri_less: vk::Pipeline,
    pipe_opaque_tri_lequal: vk::Pipeline,
    pipe_opaque_line_less: vk::Pipeline,
    pipe_opaque_line_lequal: vk::Pipeline,

    // Pass 2 (Shadow + Translucent)
    pipe_shadow_clear: vk::Pipeline,
    pipe_shadow_mask_tri: vk::Pipeline,
    pipe_shadow_mask_line: vk::Pipeline,
    pipe_shadow_poly_tri: vk::Pipeline,
    pipe_shadow_poly_line: vk::Pipeline,
    // Indexed by: [is_line][depth_equal][depth_write][mode: 0=empty, 1=blend, 2=replace_no_blend]
    pipe_trans: [[[[vk::Pipeline; 3]; 2]; 2]; 2],

    // Pass 3 (Post-3D Edge + Fog)
    pipe_post3d: vk::Pipeline,

    // Pass 4 (2D+3D Compositor) & Pass 5 (Layout + FXAA Present)
    pipe_comp2d: vk::Pipeline,
    pipe_present: vk::Pipeline,
}

impl Pipelines {
    fn destroy(&self, device: &ash::Device) {
        // SAFETY: Device is idle before tearing down pipelines.
        unsafe {
            device.destroy_pipeline(self.pipe_clear, None);
            device.destroy_pipeline(self.pipe_opaque_tri_less, None);
            device.destroy_pipeline(self.pipe_opaque_tri_lequal, None);
            device.destroy_pipeline(self.pipe_opaque_line_less, None);
            device.destroy_pipeline(self.pipe_opaque_line_lequal, None);
            device.destroy_pipeline(self.pipe_shadow_clear, None);
            device.destroy_pipeline(self.pipe_shadow_mask_tri, None);
            device.destroy_pipeline(self.pipe_shadow_mask_line, None);
            device.destroy_pipeline(self.pipe_shadow_poly_tri, None);
            device.destroy_pipeline(self.pipe_shadow_poly_line, None);
            for a in &self.pipe_trans {
                for b in a {
                    for c in b {
                        for &p in c {
                            device.destroy_pipeline(p, None);
                        }
                    }
                }
            }
            device.destroy_pipeline(self.pipe_post3d, None);
            device.destroy_pipeline(self.pipe_comp2d, None);
            device.destroy_pipeline(self.pipe_present, None);

            device.destroy_render_pass(self.rp_pass1, None);
            device.destroy_render_pass(self.rp_pass2, None);
            device.destroy_render_pass(self.rp_post3d, None);

            device.destroy_pipeline_layout(self.pl_3d, None);
            device.destroy_pipeline_layout(self.pl_post3d, None);
            device.destroy_pipeline_layout(self.pl_comp2d, None);
            device.destroy_pipeline_layout(self.pl_present, None);

            device.destroy_descriptor_set_layout(self.dsl_3d, None);
            device.destroy_descriptor_set_layout(self.dsl_post3d, None);
            device.destroy_descriptor_set_layout(self.dsl_comp2d, None);
            device.destroy_descriptor_set_layout(self.dsl_present, None);
        }
    }
}

/// Complete Vulkan graphics context for `dsemu-vulkan`.
pub(crate) struct VkContext {
    pub dev: Arc<VkDeviceInner>,
    cmd_pool: vk::CommandPool,
    cmd_3d: vk::CommandBuffer,
    cmd_2d: vk::CommandBuffer,
    fence_3d: vk::Fence,
    fence_2d: vk::Fence,
    desc_pool: vk::DescriptorPool,

    sampler_nearest: vk::Sampler,
    sampler_linear: vk::Sampler,

    pipelines: Pipelines,

    // Persistent descriptor sets (updated only on scale change or shared buffer switch).
    ds_3d_pass1: vk::DescriptorSet,
    ds_3d_pass2: vk::DescriptorSet,
    ds_post3d: vk::DescriptorSet,
    ds_comp2d: [vk::DescriptorSet; 2],
    ds_present: vk::DescriptorSet,

    // Persistent host-visible buffers (zero per-frame allocations).
    buf_uniforms_3d: GpuBuffer,
    buf_tex_vram: GpuBuffer,
    buf_tex_pal: GpuBuffer,
    buf_polygons: GpuBuffer,
    buf_vertices: GpuBuffer,
    buf_indices: GpuBuffer,

    buf_eng_a_no3d: GpuBuffer,
    buf_eng_a_info: GpuBuffer,
    buf_eng_b: GpuBuffer,
    buf_scanlines: GpuBuffer,

    buf_present_uniforms: GpuBuffer,
    buf_present_staging: GpuBuffer,

    // 1x 256x192 readback image + host buffer (used only on DISPCAPCNT frames).
    img_readback_1x: GpuImage,
    buf_readback_1x: GpuBuffer,
    img_dummy_attr: GpuImage,

    targets: ScaleTargets,

    // Tracks whether initial 3D clear has happened so `composite_2d` always sees valid images.
    has_rendered_3d: bool,
    // Index (0 or 1) of the most recently rendered `targets.post3d` slot.
    latest_post3d: usize,
    // Pending 2D composite recorded at VCOUNT 192 and batched into `present`'s single submit.
    pending_composite: Option<(usize, CompositePush)>,
    // Which `post3d` slot (if any) is currently being read by an in-flight `cmd_2d` submission.
    in_flight_post3d: Option<usize>,
    // Tracks whether a 3D frame submission is in flight on `fence_3d`.
    in_flight_3d: bool,
    // Tracks whether a 2D/present submission is in flight on `fence_2d`.
    in_flight_2d: bool,
    // Remember which buffer is currently bound at present binding 3 to avoid redundant updates.
    bound_present_buf: vk::Buffer,
}

impl Drop for VkContext {
    fn drop(&mut self) {
        // SAFETY: Wait for all GPU work to finish before destroying Vulkan handles.
        unsafe {
            let _ = self.dev.device.device_wait_idle();
            self.targets.destroy(&self.dev.device);
            self.pipelines.destroy(&self.dev.device);
            self.dev.device.destroy_sampler(self.sampler_nearest, None);
            self.dev.device.destroy_sampler(self.sampler_linear, None);
            self.dev.device.destroy_descriptor_pool(self.desc_pool, None);
            self.dev.device.destroy_fence(self.fence_3d, None);
            self.dev.device.destroy_fence(self.fence_2d, None);
            self.dev.device.destroy_command_pool(self.cmd_pool, None);
        }
    }
}

impl VkContext {
    /// Opens a Vulkan device (selecting `preferred_name` if given, else best non-CPU GPU,
    /// falling back to any available device) and initializes all pipelines at `scale`.
    pub(crate) fn new(preferred_name: Option<&str>, scale: u32) -> Result<Self, Error> {
        let inst = create_instance()?;
        // SAFETY: Valid instance.
        let physicals = unsafe { inst.instance.enumerate_physical_devices() }
            .map_err(|e| vk_err("vkEnumeratePhysicalDevices", e))?;

        let mut candidates = Vec::new();
        for physical in physicals {
            let Some(qf) = find_graphics_compute_queue(&inst.instance, physical) else {
                continue;
            };
            // SAFETY: Valid physical device.
            let props = unsafe { inst.instance.get_physical_device_properties(physical) };
            // SAFETY: Null-terminated device name from Vulkan.
            let name = unsafe { CStr::from_ptr(props.device_name.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            let kind = match props.device_type {
                vk::PhysicalDeviceType::DISCRETE_GPU => DeviceKind::Discrete,
                vk::PhysicalDeviceType::INTEGRATED_GPU => DeviceKind::Integrated,
                vk::PhysicalDeviceType::CPU => DeviceKind::Cpu,
                _ => DeviceKind::Other,
            };
            let (device_uuid, driver_uuid) =
                query_device_uuids(&inst.instance, physical, props.api_version);
            let info = DeviceInfo {
                name,
                kind,
                is_cpu: kind == DeviceKind::Cpu,
                device_uuid,
                driver_uuid,
            };
            candidates.push((physical, qf, info));
        }

        if candidates.is_empty() {
            return Err(msg_err("no Vulkan device with graphics and compute support found"));
        }

        let chosen = if let Some(wanted) = preferred_name {
            candidates
                .iter()
                .find(|(_, _, info)| info.name == wanted)
                .ok_or_else(|| msg_err(format!("Vulkan device '{wanted}' not found")))?
        } else {
            candidates
                .iter()
                .find(|(_, _, info)| info.kind == DeviceKind::Discrete)
                .or_else(|| {
                    candidates.iter().find(|(_, _, info)| info.kind == DeviceKind::Integrated)
                })
                .or_else(|| candidates.iter().find(|(_, _, info)| !info.is_cpu))
                .unwrap_or(&candidates[0])
        };

        let (physical, queue_family, device_info) = (chosen.0, chosen.1, chosen.2.clone());

        // Check available device extensions (external memory/semaphore on Unix + portability subset on macOS).
        // SAFETY: Valid physical device.
        let dev_exts = unsafe { inst.instance.enumerate_device_extension_properties(physical) }
            .unwrap_or_default();
        let has_dev_ext = |name: &CStr| {
            dev_exts.iter().any(|p| {
                // SAFETY: Vulkan guarantees null-terminated extension name.
                unsafe { CStr::from_ptr(p.extension_name.as_ptr()) == name }
            })
        };

        let mut enabled_exts: Vec<*const c_char> = Vec::new();
        let portability_subset = c"VK_KHR_portability_subset";
        if has_dev_ext(portability_subset) {
            enabled_exts.push(portability_subset.as_ptr());
        }

        #[cfg(unix)]
        let mut enable_sharing = false;
        #[cfg(unix)]
        let mut enable_dmabuf = false;
        #[cfg(unix)]
        {
            let ext_mem = ash::khr::external_memory::NAME;
            let ext_mem_fd = ash::khr::external_memory_fd::NAME;
            let ext_sem = ash::khr::external_semaphore::NAME;
            let ext_sem_fd = ash::khr::external_semaphore_fd::NAME;
            let ext_dmabuf = ash::ext::external_memory_dma_buf::NAME;
            let ded_alloc = ash::khr::dedicated_allocation::NAME;
            let get_mem_req2 = ash::khr::get_memory_requirements2::NAME;
            if has_dev_ext(ext_mem)
                && has_dev_ext(ext_mem_fd)
                && has_dev_ext(ext_sem)
                && has_dev_ext(ext_sem_fd)
            {
                enabled_exts.push(ext_mem.as_ptr());
                enabled_exts.push(ext_mem_fd.as_ptr());
                enabled_exts.push(ext_sem.as_ptr());
                enabled_exts.push(ext_sem_fd.as_ptr());
                if has_dev_ext(ded_alloc) && has_dev_ext(get_mem_req2) {
                    enabled_exts.push(ded_alloc.as_ptr());
                    enabled_exts.push(get_mem_req2.as_ptr());
                }
                if has_dev_ext(ext_dmabuf) {
                    let dma = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
                    let dma_info = vk::PhysicalDeviceExternalBufferInfo::default()
                        .usage(
                            vk::BufferUsageFlags::STORAGE_BUFFER
                                | vk::BufferUsageFlags::TRANSFER_DST,
                        )
                        .handle_type(dma);
                    let mut dma_props = vk::ExternalBufferProperties::default();
                    // SAFETY: Vulkan 1.1 physical-device query on `physical`.
                    unsafe {
                        inst.instance.get_physical_device_external_buffer_properties(
                            physical,
                            &dma_info,
                            &mut dma_props,
                        );
                    }
                    let props = dma_props.external_memory_properties;
                    if props
                        .external_memory_features
                        .contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
                        && props.compatible_handle_types.contains(dma)
                    {
                        enabled_exts.push(ext_dmabuf.as_ptr());
                        enable_dmabuf = true;
                    }
                }
                enable_sharing = true;
            }
        }

        #[cfg(any(target_os = "android", target_os = "macos"))]
        let shows_pictures = forge_gpu_picture::extensions(has_dev_ext).is_some_and(|needed| {
            for name in needed {
                // SAFETY: Every name in the list is a NUL-terminated string.
                let is_on = |on: &*const c_char| unsafe { CStr::from_ptr(*on) } == *name;
                if !enabled_exts.iter().any(is_on) {
                    enabled_exts.push(name.as_ptr());
                }
            }
            true
        });

        let priorities = [1.0f32];
        let queue_infos = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(queue_family)
            .queue_priorities(&priorities)];
        let dev_info_vk = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue_infos)
            .enabled_extension_names(&enabled_exts);

        let device = {
            let _guard = DEVICE_LIFECYCLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: Valid instance, physical device, and create info.
            unsafe { inst.instance.create_device(physical, &dev_info_vk, None) }
        }
        .map_err(|e| vk_err("vkCreateDevice", e))?;
        // SAFETY: Queue index 0 was requested in `queue_infos`.
        let queue = unsafe { device.get_device_queue(queue_family, 0) };
        // SAFETY: Valid physical device.
        let mem_props = unsafe { inst.instance.get_physical_device_memory_properties(physical) };

        // Pick depth-stencil format (prefer D32_SFLOAT_S8_UINT for exact 24-bit DS depth precision).
        let depth_format = pick_depth_format(&inst.instance, physical)?;

        #[cfg(unix)]
        let (external_memory_fd, external_semaphore_fd) = if enable_sharing {
            (
                Some(ash::khr::external_memory_fd::Device::new(&inst.instance, &device)),
                Some(ash::khr::external_semaphore_fd::Device::new(&inst.instance, &device)),
            )
        } else {
            (None, None)
        };

        let dev = Arc::new(VkDeviceInner {
            _instance: inst,
            device,
            #[cfg(unix)]
            queue_family,
            queue,
            mem_props,
            device_info,
            depth_format,
            #[cfg(unix)]
            external_memory_fd,
            #[cfg(unix)]
            external_semaphore_fd,
            #[cfg(unix)]
            can_dmabuf: enable_dmabuf,
            #[cfg(any(target_os = "android", target_os = "macos"))]
            physical,
            #[cfg(any(target_os = "android", target_os = "macos"))]
            shows_pictures,
        });

        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(queue_family)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        // SAFETY: Valid device and queue family.
        let cmd_pool = unsafe { dev.device.create_command_pool(&pool_info, None) }
            .map_err(|e| vk_err("vkCreateCommandPool", e))?;

        let cmd_alloc = vk::CommandBufferAllocateInfo::default()
            .command_pool(cmd_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(2);
        // SAFETY: Valid command pool.
        let cmds = unsafe { dev.device.allocate_command_buffers(&cmd_alloc) }
            .map_err(|e| vk_err("vkAllocateCommandBuffers", e))?;

        let fence_info = vk::FenceCreateInfo::default();
        // SAFETY: Valid device.
        let fence_3d = unsafe { dev.device.create_fence(&fence_info, None) }
            .map_err(|e| vk_err("vkCreateFence(3d)", e))?;
        // SAFETY: Valid device.
        let fence_2d = unsafe { dev.device.create_fence(&fence_info, None) }
            .map_err(|e| vk_err("vkCreateFence(2d)", e))?;

        let sampler_nearest = create_sampler(&dev.device, vk::Filter::NEAREST)?;
        let sampler_linear = create_sampler(&dev.device, vk::Filter::LINEAR)?;

        let pipelines = create_pipelines(&dev.device, dev.depth_format)?;

        // Descriptor pool sized generously for all 6 persistent sets.
        let pool_sizes = [
            vk::DescriptorPoolSize { ty: vk::DescriptorType::UNIFORM_BUFFER, descriptor_count: 8 },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::STORAGE_BUFFER, descriptor_count: 24 },
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                descriptor_count: 24,
            },
            vk::DescriptorPoolSize { ty: vk::DescriptorType::STORAGE_IMAGE, descriptor_count: 12 },
        ];
        let dp_info = vk::DescriptorPoolCreateInfo::default().max_sets(8).pool_sizes(&pool_sizes);
        // SAFETY: Valid device and pool sizes.
        let desc_pool = unsafe { dev.device.create_descriptor_pool(&dp_info, None) }
            .map_err(|e| vk_err("vkCreateDescriptorPool", e))?;

        let set_layouts = [
            pipelines.dsl_3d,
            pipelines.dsl_3d,
            pipelines.dsl_post3d,
            pipelines.dsl_comp2d,
            pipelines.dsl_comp2d,
            pipelines.dsl_present,
        ];
        let ds_alloc = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(desc_pool)
            .set_layouts(&set_layouts);
        // SAFETY: Valid descriptor pool and layouts.
        let sets = unsafe { dev.device.allocate_descriptor_sets(&ds_alloc) }
            .map_err(|e| vk_err("vkAllocateDescriptorSets", e))?;
        let [ds_3d_pass1, ds_3d_pass2, ds_post3d, ds_comp2d_0, ds_comp2d_1, ds_present] =
            [sets[0], sets[1], sets[2], sets[3], sets[4], sets[5]];
        let ds_comp2d = [ds_comp2d_0, ds_comp2d_1];

        // Allocate persistent host-visible buffers.
        let buf_uniforms_3d = dev.create_buffer(
            std::mem::size_of::<Uniforms3d>() as u64,
            vk::BufferUsageFlags::UNIFORM_BUFFER,
            true,
        )?;
        let buf_tex_vram =
            dev.create_buffer(512 * 1024, vk::BufferUsageFlags::STORAGE_BUFFER, true)?;
        let buf_tex_pal =
            dev.create_buffer(128 * 1024, vk::BufferUsageFlags::STORAGE_BUFFER, true)?;
        let buf_polygons = dev.create_buffer(
            (MAX_GPU_POLYGONS * std::mem::size_of::<GpuPolygon>()) as u64,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            true,
        )?;
        let buf_vertices = dev.create_buffer(
            (MAX_GPU_VERTICES * std::mem::size_of::<GpuVertex>()) as u64,
            vk::BufferUsageFlags::VERTEX_BUFFER,
            true,
        )?;
        let buf_indices = dev.create_buffer(
            (MAX_GPU_INDICES * std::mem::size_of::<u32>()) as u64,
            vk::BufferUsageFlags::INDEX_BUFFER,
            true,
        )?;

        let screen_u32_bytes = (SCREEN_PIXELS * 4) as u64;
        let buf_eng_a_no3d =
            dev.create_buffer(screen_u32_bytes, vk::BufferUsageFlags::STORAGE_BUFFER, true)?;
        let buf_eng_a_info =
            dev.create_buffer(screen_u32_bytes, vk::BufferUsageFlags::STORAGE_BUFFER, true)?;
        let buf_eng_b =
            dev.create_buffer(screen_u32_bytes, vk::BufferUsageFlags::STORAGE_BUFFER, true)?;
        let buf_scanlines = dev.create_buffer(
            (SCREEN_HEIGHT * std::mem::size_of::<ScanlineMeta>()) as u64,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            true,
        )?;

        let buf_present_uniforms = dev.create_buffer(
            std::mem::size_of::<PresentUniforms>() as u64,
            vk::BufferUsageFlags::UNIFORM_BUFFER,
            true,
        )?;
        // Initial staging buffer sized for up to 1024x576 (resized dynamically if larger).
        let buf_present_staging =
            dev.create_buffer((1024 * 576 * 4) as u64, vk::BufferUsageFlags::STORAGE_BUFFER, true)?;

        let img_readback_1x = dev.create_image(
            SCREEN_WIDTH as u32,
            SCREEN_HEIGHT as u32,
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC,
            vk::ImageAspectFlags::COLOR,
            false,
        )?;
        let buf_readback_1x =
            dev.create_buffer(screen_u32_bytes, vk::BufferUsageFlags::TRANSFER_DST, true)?;
        let img_dummy_attr = dev.create_image(
            1,
            1,
            vk::Format::R32_UINT,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
            vk::ImageAspectFlags::COLOR,
            false,
        )?;

        let scale = scale.clamp(1, 8);
        let targets = create_scale_targets(&dev, &pipelines, scale)?;
        let bound_present_buf = buf_present_staging.buffer;

        let mut ctx = Self {
            dev,
            cmd_pool,
            cmd_3d: cmds[0],
            cmd_2d: cmds[1],
            fence_3d,
            fence_2d,
            desc_pool,
            sampler_nearest,
            sampler_linear,
            pipelines,
            ds_3d_pass1,
            ds_3d_pass2,
            ds_post3d,
            ds_comp2d,
            ds_present,
            buf_uniforms_3d,
            buf_tex_vram,
            buf_tex_pal,
            buf_polygons,
            buf_vertices,
            buf_indices,
            buf_eng_a_no3d,
            buf_eng_a_info,
            buf_eng_b,
            buf_scanlines,
            buf_present_uniforms,
            buf_present_staging,
            img_readback_1x,
            buf_readback_1x,
            img_dummy_attr,
            targets,
            has_rendered_3d: false,
            latest_post3d: 0,
            pending_composite: None,
            in_flight_post3d: None,
            in_flight_3d: false,
            in_flight_2d: false,
            bound_present_buf,
        };

        ctx.initialize_image_layouts()?;
        ctx.write_all_descriptors();
        Ok(ctx)
    }

    pub(crate) fn scale(&self) -> u32 {
        self.targets.scale
    }

    /// Rebuilds scale-dependent render targets if `new_scale` differs from current scale.
    pub(crate) fn set_scale(&mut self, new_scale: u32) -> Result<bool, Error> {
        let s = new_scale.clamp(1, 8);
        if s == self.targets.scale {
            return Ok(false);
        }
        self.wait_all()?;
        let mut old = create_scale_targets(&self.dev, &self.pipelines, s)?;
        std::mem::swap(&mut self.targets, &mut old);
        old.destroy(&self.dev.device);
        drop(old);
        self.has_rendered_3d = false;
        self.latest_post3d = 0;
        self.pending_composite = None;
        self.initialize_image_layouts()?;
        self.write_all_descriptors();
        Ok(true)
    }

    pub(crate) fn wait_all(&mut self) -> Result<(), Error> {
        self.wait_3d()?;
        self.wait_2d()?;
        // SAFETY: Valid device.
        unsafe { self.dev.device.device_wait_idle() }.map_err(|e| vk_err("vkDeviceWaitIdle", e))
    }

    fn wait_3d(&mut self) -> Result<(), Error> {
        if self.in_flight_3d {
            // SAFETY: `fence_3d` was submitted and not yet reset.
            unsafe {
                self.dev
                    .device
                    .wait_for_fences(&[self.fence_3d], true, u64::MAX)
                    .map_err(|e| vk_err("vkWaitForFences(3d)", e))?;
                self.dev
                    .device
                    .reset_fences(&[self.fence_3d])
                    .map_err(|e| vk_err("vkResetFences(3d)", e))?;
            }
            self.in_flight_3d = false;
        }
        Ok(())
    }

    fn wait_2d(&mut self) -> Result<(), Error> {
        if self.in_flight_2d {
            // SAFETY: `fence_2d` was submitted and not yet reset.
            unsafe {
                self.dev
                    .device
                    .wait_for_fences(&[self.fence_2d], true, u64::MAX)
                    .map_err(|e| vk_err("vkWaitForFences(2d)", e))?;
                self.dev
                    .device
                    .reset_fences(&[self.fence_2d])
                    .map_err(|e| vk_err("vkResetFences(2d)", e))?;
            }
            self.in_flight_2d = false;
            self.in_flight_post3d = None;
        }
        Ok(())
    }

    /// Transitions newly created images (`dummy_attr`, `post3d`, `capture_banks`, `top_screen`, `bot_screen`)
    /// to valid initial `SHADER_READ_ONLY_OPTIMAL` / cleared states so shaders never sample UNDEFINED images.
    fn initialize_image_layouts(&mut self) -> Result<(), Error> {
        self.wait_3d()?;
        let cmd = self.cmd_3d;
        // SAFETY: `cmd_3d` is idle.
        unsafe {
            self.dev
                .device
                .reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .map_err(|e| vk_err("vkResetCommandBuffer(init)", e))?;
            self.dev
                .device
                .begin_command_buffer(
                    cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(|e| vk_err("vkBeginCommandBuffer(init)", e))?;
        }

        // Clear and transition dummy attr + post3d + capture_banks + top/bot screens to SHADER_READ_ONLY_OPTIMAL.
        let clear_zero = vk::ClearColorValue { float32: [0.0, 0.0, 0.0, 0.0] };
        let clear_u32 = vk::ClearColorValue { uint32: [0, 0, 0, 0] };
        let color_range = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        };

        transition_image(
            &self.dev.device,
            cmd,
            &mut self.img_dummy_attr,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            vk::ImageAspectFlags::COLOR,
        );
        // SAFETY: `img_dummy_attr` is in TRANSFER_DST_OPTIMAL.
        unsafe {
            self.dev.device.cmd_clear_color_image(
                cmd,
                self.img_dummy_attr.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &clear_u32,
                &[color_range],
            );
        }
        transition_image(
            &self.dev.device,
            cmd,
            &mut self.img_dummy_attr,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            vk::ImageAspectFlags::COLOR,
        );

        let [p0, p1] = &mut self.targets.post3d;
        let [c0, c1, c2, c3] = &mut self.targets.capture_banks;
        let clear_targets: [&mut GpuImage; 8] =
            [p0, p1, &mut self.targets.top_screen, &mut self.targets.bot_screen, c0, c1, c2, c3];
        for img in clear_targets {
            transition_image(
                &self.dev.device,
                cmd,
                img,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageAspectFlags::COLOR,
            );
            // SAFETY: Image is in TRANSFER_DST_OPTIMAL.
            unsafe {
                self.dev.device.cmd_clear_color_image(
                    cmd,
                    img.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &clear_zero,
                    &[color_range],
                );
            }
            transition_image(
                &self.dev.device,
                cmd,
                img,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::ImageAspectFlags::COLOR,
            );
        }

        // SAFETY: End, submit, and wait on one-time init command buffer.
        unsafe {
            self.dev
                .device
                .end_command_buffer(cmd)
                .map_err(|e| vk_err("vkEndCommandBuffer(init)", e))?;
            let cmds = [cmd];
            let submit = vk::SubmitInfo::default().command_buffers(&cmds);
            self.dev
                .device
                .queue_submit(self.dev.queue, &[submit], self.fence_3d)
                .map_err(|e| vk_err("vkQueueSubmit(init)", e))?;
        }
        self.in_flight_3d = true;
        self.wait_3d()
    }

    fn write_all_descriptors(&self) {
        let u3d_info = [vk::DescriptorBufferInfo {
            buffer: self.buf_uniforms_3d.buffer,
            offset: 0,
            range: vk::WHOLE_SIZE,
        }];
        let tex_info = [vk::DescriptorBufferInfo {
            buffer: self.buf_tex_vram.buffer,
            offset: 0,
            range: vk::WHOLE_SIZE,
        }];
        let pal_info = [vk::DescriptorBufferInfo {
            buffer: self.buf_tex_pal.buffer,
            offset: 0,
            range: vk::WHOLE_SIZE,
        }];
        let poly_info = [vk::DescriptorBufferInfo {
            buffer: self.buf_polygons.buffer,
            offset: 0,
            range: vk::WHOLE_SIZE,
        }];
        let dummy_attr_img = [vk::DescriptorImageInfo {
            sampler: self.sampler_nearest,
            image_view: self.img_dummy_attr.view,
            image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }];
        let real_attr_img = [vk::DescriptorImageInfo {
            sampler: self.sampler_nearest,
            image_view: self.targets.attr3d.view,
            image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }];
        let color3d_img = [vk::DescriptorImageInfo {
            sampler: self.sampler_nearest,
            image_view: self.targets.color3d.view,
            image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }];
        let depth3d_img = [vk::DescriptorImageInfo {
            sampler: self.sampler_nearest,
            image_view: self.targets.depth3d.depth_view.unwrap(),
            image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }];

        let eng_a_no3d_info = [vk::DescriptorBufferInfo {
            buffer: self.buf_eng_a_no3d.buffer,
            offset: 0,
            range: vk::WHOLE_SIZE,
        }];
        let eng_a_info_info = [vk::DescriptorBufferInfo {
            buffer: self.buf_eng_a_info.buffer,
            offset: 0,
            range: vk::WHOLE_SIZE,
        }];
        let eng_b_info = [vk::DescriptorBufferInfo {
            buffer: self.buf_eng_b.buffer,
            offset: 0,
            range: vk::WHOLE_SIZE,
        }];
        let scanlines_info = [vk::DescriptorBufferInfo {
            buffer: self.buf_scanlines.buffer,
            offset: 0,
            range: vk::WHOLE_SIZE,
        }];
        let post3d_img_0 = [vk::DescriptorImageInfo {
            sampler: self.sampler_nearest,
            image_view: self.targets.post3d[0].view,
            image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }];
        let post3d_img_1 = [vk::DescriptorImageInfo {
            sampler: self.sampler_nearest,
            image_view: self.targets.post3d[1].view,
            image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }];
        let capture_imgs = [
            vk::DescriptorImageInfo {
                sampler: self.sampler_nearest,
                image_view: self.targets.capture_banks[0].view,
                image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            },
            vk::DescriptorImageInfo {
                sampler: self.sampler_nearest,
                image_view: self.targets.capture_banks[1].view,
                image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            },
            vk::DescriptorImageInfo {
                sampler: self.sampler_nearest,
                image_view: self.targets.capture_banks[2].view,
                image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            },
            vk::DescriptorImageInfo {
                sampler: self.sampler_nearest,
                image_view: self.targets.capture_banks[3].view,
                image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            },
        ];
        let top_storage = [vk::DescriptorImageInfo {
            sampler: vk::Sampler::null(),
            image_view: self.targets.top_screen.view,
            image_layout: vk::ImageLayout::GENERAL,
        }];
        let bot_storage = [vk::DescriptorImageInfo {
            sampler: vk::Sampler::null(),
            image_view: self.targets.bot_screen.view,
            image_layout: vk::ImageLayout::GENERAL,
        }];
        let cap_out_storage = [vk::DescriptorImageInfo {
            sampler: vk::Sampler::null(),
            image_view: self.targets.capture_out.view,
            image_layout: vk::ImageLayout::GENERAL,
        }];

        let present_u_info = [vk::DescriptorBufferInfo {
            buffer: self.buf_present_uniforms.buffer,
            offset: 0,
            range: vk::WHOLE_SIZE,
        }];
        let top_sampled = [vk::DescriptorImageInfo {
            sampler: self.sampler_linear,
            image_view: self.targets.top_screen.view,
            image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }];
        let bot_sampled = [vk::DescriptorImageInfo {
            sampler: self.sampler_linear,
            image_view: self.targets.bot_screen.view,
            image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }];
        let present_out_info = [vk::DescriptorBufferInfo {
            buffer: self.bound_present_buf,
            offset: 0,
            range: vk::WHOLE_SIZE,
        }];

        let writes = [
            // ds_3d_pass1
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_3d_pass1)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .buffer_info(&u3d_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_3d_pass1)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&tex_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_3d_pass1)
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&pal_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_3d_pass1)
                .dst_binding(3)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&poly_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_3d_pass1)
                .dst_binding(4)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&dummy_attr_img),
            // ds_3d_pass2
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_3d_pass2)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .buffer_info(&u3d_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_3d_pass2)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&tex_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_3d_pass2)
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&pal_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_3d_pass2)
                .dst_binding(3)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&poly_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_3d_pass2)
                .dst_binding(4)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&real_attr_img),
            // ds_post3d
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_post3d)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .buffer_info(&u3d_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_post3d)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&color3d_img),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_post3d)
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&real_attr_img),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_post3d)
                .dst_binding(3)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&depth3d_img),
            // ds_comp2d[0] (reads post3d[0])
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[0])
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&eng_a_no3d_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[0])
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&eng_a_info_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[0])
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&eng_b_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[0])
                .dst_binding(3)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&scanlines_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[0])
                .dst_binding(4)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&post3d_img_0),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[0])
                .dst_binding(5)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&capture_imgs),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[0])
                .dst_binding(6)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&top_storage),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[0])
                .dst_binding(7)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&bot_storage),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[0])
                .dst_binding(8)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&cap_out_storage),
            // ds_comp2d[1] (reads post3d[1])
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[1])
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&eng_a_no3d_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[1])
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&eng_a_info_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[1])
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&eng_b_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[1])
                .dst_binding(3)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&scanlines_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[1])
                .dst_binding(4)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&post3d_img_1),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[1])
                .dst_binding(5)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&capture_imgs),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[1])
                .dst_binding(6)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&top_storage),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[1])
                .dst_binding(7)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&bot_storage),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_comp2d[1])
                .dst_binding(8)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&cap_out_storage),
            // ds_present
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_present)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .buffer_info(&present_u_info),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_present)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&top_sampled),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_present)
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&bot_sampled),
            vk::WriteDescriptorSet::default()
                .dst_set(self.ds_present)
                .dst_binding(3)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&present_out_info),
        ];

        // SAFETY: All referenced buffers, image views, and samplers are alive and match layouts.
        unsafe { self.dev.device.update_descriptor_sets(&writes, &[]) };
    }

    fn bind_present_output_buffer(&mut self, buffer: vk::Buffer) {
        if self.bound_present_buf == buffer {
            return;
        }
        let info = [vk::DescriptorBufferInfo { buffer, offset: 0, range: vk::WHOLE_SIZE }];
        let write = [vk::WriteDescriptorSet::default()
            .dst_set(self.ds_present)
            .dst_binding(3)
            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
            .buffer_info(&info)];
        // SAFETY: `buffer` is valid and `cmd_2d` is idle before calling this.
        unsafe { self.dev.device.update_descriptor_sets(&write, &[]) };
        self.bound_present_buf = buffer;
    }

    /// Renders Pass 1 (Clear + Opaque), Pass 2 (Shadow + Translucent), and Pass 3 (Edge + Fog)
    /// into the next `targets.post3d` slot asynchronously on `cmd_3d`.
    pub(crate) fn render_3d(
        &mut self,
        packed: &PackedFrame3d,
        vram: &Vram,
        upload_vram: bool,
    ) -> Result<(), Error> {
        self.wait_3d()?;

        let target_post = if self.has_rendered_3d { self.latest_post3d ^ 1 } else { 0 };
        // Only synchronize with 2D/present if it still needs `target_post`.
        if self.pending_composite.is_some_and(|(p, _)| p == target_post) {
            self.flush_pending_composite()?;
            self.wait_2d()?;
        } else if self.in_flight_post3d == Some(target_post) {
            self.wait_2d()?;
        }

        self.buf_uniforms_3d.write_bytes(0, slice_as_bytes(std::slice::from_ref(&packed.uniforms)));
        if !self.has_rendered_3d {
            self.buf_tex_vram.write_bytes(0, &vram.flat_texture[..]);
            self.buf_tex_pal.write_bytes(0, &vram.flat_tex_pal[..]);
        } else if upload_vram {
            upload_dirty_vram(
                &mut self.buf_tex_vram,
                &vram.flat_texture[..],
                &vram.dirty_tex_blocks,
            );
            upload_dirty_vram(
                &mut self.buf_tex_pal,
                &vram.flat_tex_pal[..],
                &vram.dirty_tex_pal_blocks,
            );
        }
        if !packed.polygons.is_empty() {
            self.buf_polygons.write_bytes(0, slice_as_bytes(&packed.polygons));
        }
        if !packed.vertices.is_empty() {
            self.buf_vertices.write_bytes(0, slice_as_bytes(&packed.vertices));
        }
        if !packed.indices.is_empty() {
            self.buf_indices.write_bytes(0, slice_as_bytes(&packed.indices));
        }

        let cmd = self.cmd_3d;
        let w = self.targets.width;
        let h = self.targets.height;
        let viewport = vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: w as f32,
            height: h as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        let scissor = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D { width: w, height: h },
        };

        // SAFETY: `cmd_3d` is idle; all bound buffers and images are owned by `self`.
        unsafe {
            self.dev
                .device
                .reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .map_err(|e| vk_err("vkResetCommandBuffer(3d)", e))?;
            self.dev
                .device
                .begin_command_buffer(
                    cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(|e| vk_err("vkBeginCommandBuffer(3d)", e))?;
        }

        // Transition Pass 1 attachments.
        transition_image(
            &self.dev.device,
            cmd,
            &mut self.targets.color3d,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::ImageAspectFlags::COLOR,
        );
        transition_image(
            &self.dev.device,
            cmd,
            &mut self.targets.attr3d,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::ImageAspectFlags::COLOR,
        );
        transition_image(
            &self.dev.device,
            cmd,
            &mut self.targets.depth3d,
            vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
            vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        );

        // ---- Pass 1: Clear + Opaque ----
        let rp1_begin = vk::RenderPassBeginInfo::default()
            .render_pass(self.pipelines.rp_pass1)
            .framebuffer(self.targets.fb_pass1)
            .render_area(scissor);
        // SAFETY: Attachments are in matching layouts; `fb_pass1` matches `rp_pass1`.
        unsafe {
            let d = &self.dev.device;
            d.cmd_begin_render_pass(cmd, &rp1_begin, vk::SubpassContents::INLINE);
            d.cmd_set_viewport(cmd, 0, &[viewport]);
            d.cmd_set_scissor(cmd, 0, &[scissor]);
            d.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::GRAPHICS,
                self.pipelines.pl_3d,
                0,
                &[self.ds_3d_pass1],
                &[],
            );

            // Clear full-screen triangle (initializes color, depth, attr, and stencil).
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.pipelines.pipe_clear);
            d.cmd_set_stencil_reference(
                cmd,
                vk::StencilFaceFlags::FRONT_AND_BACK,
                u32::from(packed.clear_stencil),
            );
            d.cmd_draw(cmd, 3, 1, 0, 0);

            if !packed.opaque_batches.is_empty() {
                d.cmd_bind_vertex_buffers(cmd, 0, &[self.buf_vertices.buffer], &[0]);
                d.cmd_bind_index_buffer(cmd, self.buf_indices.buffer, 0, vk::IndexType::UINT32);
                let push = PolyPush { pass_mode: 0, alpha_blend: 0 };
                d.cmd_push_constants(
                    cmd,
                    self.pipelines.pl_3d,
                    vk::ShaderStageFlags::FRAGMENT,
                    0,
                    slice_as_bytes(std::slice::from_ref(&push)),
                );
                d.cmd_set_stencil_reference(cmd, vk::StencilFaceFlags::FRONT_AND_BACK, 0x80);

                let mut last_pipe = vk::Pipeline::null();
                for batch in &packed.opaque_batches {
                    let pipe = match (batch.is_line, batch.depth_equal) {
                        (false, false) => self.pipelines.pipe_opaque_tri_less,
                        (false, true) => self.pipelines.pipe_opaque_tri_lequal,
                        (true, false) => self.pipelines.pipe_opaque_line_less,
                        (true, true) => self.pipelines.pipe_opaque_line_lequal,
                    };
                    if pipe != last_pipe {
                        d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipe);
                        last_pipe = pipe;
                    }
                    d.cmd_draw_indexed(cmd, batch.index_count, 1, batch.first_index, 0, 0);
                }
            }
            d.cmd_end_render_pass(cmd);
        }

        // Transition `attr3d` to SHADER_READ_ONLY_OPTIMAL (used by Shadow Poly in Pass 2 and by Post-3D).
        transition_image(
            &self.dev.device,
            cmd,
            &mut self.targets.attr3d,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            vk::ImageAspectFlags::COLOR,
        );

        // ---- Pass 2: Shadow Volumes + Translucent Polygons ----
        if !packed.pass2_batches.is_empty() {
            let rp2_begin = vk::RenderPassBeginInfo::default()
                .render_pass(self.pipelines.rp_pass2)
                .framebuffer(self.targets.fb_pass2)
                .render_area(scissor);
            let alpha_blend_on = (packed.uniforms.disp_cnt & (1 << 3)) != 0;

            // SAFETY: `color3d` and `depth3d` remain in attachment layouts; `attr3d` is SHADER_READ_ONLY.
            unsafe {
                let d = &self.dev.device;
                d.cmd_begin_render_pass(cmd, &rp2_begin, vk::SubpassContents::INLINE);
                d.cmd_set_viewport(cmd, 0, &[viewport]);
                d.cmd_set_scissor(cmd, 0, &[scissor]);
                d.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::GRAPHICS,
                    self.pipelines.pl_3d,
                    0,
                    &[self.ds_3d_pass2],
                    &[],
                );
                d.cmd_bind_vertex_buffers(cmd, 0, &[self.buf_vertices.buffer], &[0]);
                d.cmd_bind_index_buffer(cmd, self.buf_indices.buffer, 0, vk::IndexType::UINT32);

                for batch in &packed.pass2_batches {
                    record_pass2_batch(
                        d,
                        cmd,
                        &self.pipelines,
                        batch,
                        alpha_blend_on,
                        packed.clear_has_zero_alpha,
                    );
                }
                d.cmd_end_render_pass(cmd);
            }
        }

        // ---- Pass 3: Post-3D Edge Marking + Depth Fog ----
        transition_image(
            &self.dev.device,
            cmd,
            &mut self.targets.color3d,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            vk::ImageAspectFlags::COLOR,
        );
        transition_image(
            &self.dev.device,
            cmd,
            &mut self.targets.depth3d,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        );
        transition_image(
            &self.dev.device,
            cmd,
            &mut self.targets.post3d[target_post],
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::ImageAspectFlags::COLOR,
        );

        let rp3_begin = vk::RenderPassBeginInfo::default()
            .render_pass(self.pipelines.rp_post3d)
            .framebuffer(self.targets.fb_post3d[target_post])
            .render_area(scissor);
        // SAFETY: `color3d`, `attr3d`, `depth3d` are SHADER_READ_ONLY; `post3d` is COLOR_ATTACHMENT.
        unsafe {
            let d = &self.dev.device;
            d.cmd_begin_render_pass(cmd, &rp3_begin, vk::SubpassContents::INLINE);
            d.cmd_set_viewport(cmd, 0, &[viewport]);
            d.cmd_set_scissor(cmd, 0, &[scissor]);
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.pipelines.pipe_post3d);
            d.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::GRAPHICS,
                self.pipelines.pl_post3d,
                0,
                &[self.ds_post3d],
                &[],
            );
            d.cmd_draw(cmd, 3, 1, 0, 0);
            d.cmd_end_render_pass(cmd);
        }

        transition_image(
            &self.dev.device,
            cmd,
            &mut self.targets.post3d[target_post],
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            vk::ImageAspectFlags::COLOR,
        );

        // SAFETY: Submit asynchronously on `fence_3d`.
        unsafe {
            self.dev
                .device
                .end_command_buffer(cmd)
                .map_err(|e| vk_err("vkEndCommandBuffer(3d)", e))?;
            let cmds = [cmd];
            let submit = vk::SubmitInfo::default().command_buffers(&cmds);
            self.dev
                .device
                .queue_submit(self.dev.queue, &[submit], self.fence_3d)
                .map_err(|e| vk_err("vkQueueSubmit(3d)", e))?;
        }
        self.in_flight_3d = true;
        self.has_rendered_3d = true;
        self.latest_post3d = target_post;
        Ok(())
    }

    /// Hardware downscales the latest `targets.post3d` to 256x192 and reads back packed DS 6-bit RGB
    /// + 5-bit A pixels for `DISPCAPCNT` CPU VRAM feedback. Only called when capture is enabled.
    pub(crate) fn readback_3d_1x(&mut self, out: &mut [u32; SCREEN_PIXELS]) -> Result<(), Error> {
        if !self.has_rendered_3d {
            out.fill(0);
            return Ok(());
        }
        let post_idx = self.latest_post3d;
        self.wait_3d()?;
        if self.in_flight_post3d == Some(post_idx) {
            self.wait_2d()?;
        }
        let cmd = self.cmd_3d;

        // SAFETY: `cmd_3d` is idle and `post3d[post_idx]` holds the latest rendered 3D frame.
        unsafe {
            self.dev
                .device
                .reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .map_err(|e| vk_err("vkResetCommandBuffer(rb)", e))?;
            self.dev
                .device
                .begin_command_buffer(
                    cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(|e| vk_err("vkBeginCommandBuffer(rb)", e))?;
        }

        transition_image(
            &self.dev.device,
            cmd,
            &mut self.targets.post3d[post_idx],
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::ImageAspectFlags::COLOR,
        );
        transition_image(
            &self.dev.device,
            cmd,
            &mut self.img_readback_1x,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            vk::ImageAspectFlags::COLOR,
        );

        let blit = vk::ImageBlit {
            src_subresource: vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            },
            src_offsets: [
                vk::Offset3D { x: 0, y: 0, z: 0 },
                vk::Offset3D { x: self.targets.width as i32, y: self.targets.height as i32, z: 1 },
            ],
            dst_subresource: vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            },
            dst_offsets: [
                vk::Offset3D { x: 0, y: 0, z: 0 },
                vk::Offset3D { x: SCREEN_WIDTH as i32, y: SCREEN_HEIGHT as i32, z: 1 },
            ],
        };
        // SAFETY: Images are in TRANSFER_SRC and TRANSFER_DST layouts.
        unsafe {
            self.dev.device.cmd_blit_image(
                cmd,
                self.targets.post3d[post_idx].image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                self.img_readback_1x.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[blit],
                vk::Filter::LINEAR,
            );
        }

        transition_image(
            &self.dev.device,
            cmd,
            &mut self.targets.post3d[post_idx],
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            vk::ImageAspectFlags::COLOR,
        );
        transition_image(
            &self.dev.device,
            cmd,
            &mut self.img_readback_1x,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::ImageAspectFlags::COLOR,
        );

        let copy = vk::BufferImageCopy {
            buffer_offset: 0,
            buffer_row_length: 0,
            buffer_image_height: 0,
            image_subresource: vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            },
            image_offset: vk::Offset3D { x: 0, y: 0, z: 0 },
            image_extent: vk::Extent3D {
                width: SCREEN_WIDTH as u32,
                height: SCREEN_HEIGHT as u32,
                depth: 1,
            },
        };
        // SAFETY: `img_readback_1x` is TRANSFER_SRC and `buf_readback_1x` is TRANSFER_DST.
        unsafe {
            self.dev.device.cmd_copy_image_to_buffer(
                cmd,
                self.img_readback_1x.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                self.buf_readback_1x.buffer,
                &[copy],
            );
            self.dev
                .device
                .end_command_buffer(cmd)
                .map_err(|e| vk_err("vkEndCommandBuffer(rb)", e))?;
            let cmds = [cmd];
            let submit = vk::SubmitInfo::default().command_buffers(&cmds);
            self.dev
                .device
                .queue_submit(self.dev.queue, &[submit], self.fence_3d)
                .map_err(|e| vk_err("vkQueueSubmit(rb)", e))?;
        }
        self.in_flight_3d = true;
        self.wait_3d()?;

        let mut raw = vec![0u8; SCREEN_PIXELS * 4];
        self.buf_readback_1x.read_bytes(0, &mut raw);
        for (dst, chunk) in out.iter_mut().zip(raw.as_chunks::<4>().0.iter()) {
            let r6 = (u32::from(chunk[0]) * 63 + 127) / 255;
            let g6 = (u32::from(chunk[1]) * 63 + 127) / 255;
            let b6 = (u32::from(chunk[2]) * 63 + 127) / 255;
            let a5 = (u32::from(chunk[3]) * 31 + 127) / 255;
            *dst = r6 | (g6 << 8) | (b6 << 16) | (a5 << 24);
        }
        Ok(())
    }

    /// Uploads split 2D frame buffers and queues `composite2d.comp` to be batched into
    /// the same `vkQueueSubmit` as `present` (cutting per-frame kernel submits from 3 to 2).
    pub(crate) fn composite_2d(
        &mut self,
        frame_2d: &HwFrame2d,
        valid_capture_mask: u32,
        capture_dst_bank: u32,
        capture_flags: u32,
    ) -> Result<(), Error> {
        // If a prior unpresented frame needed a hi-res capture, flush it before overwriting 2D buffers.
        if self.pending_composite.is_some_and(|(_, p)| p.capture_dst_bank < 4) {
            self.flush_pending_composite()?;
        }
        self.wait_2d()?;

        self.buf_eng_a_no3d.write_bytes(0, slice_as_bytes(&frame_2d.engine_a_no3d[..]));
        self.buf_eng_a_info.write_bytes(0, slice_as_bytes(&frame_2d.engine_a_3d_info[..]));
        self.buf_eng_b.write_bytes(0, slice_as_bytes(&frame_2d.engine_b[..]));
        self.buf_scanlines.write_bytes(0, slice_as_bytes(&frame_2d.scanlines[..]));

        let push = CompositePush {
            scale: self.targets.scale,
            valid_capture_mask,
            capture_dst_bank,
            capture_flags,
        };
        self.pending_composite = Some((self.latest_post3d, push));
        Ok(())
    }

    /// Records `composite2d.comp`, transitions `top_screen`/`bot_screen` to `SHADER_READ_ONLY_OPTIMAL`,
    /// and copies `capture_out` into `capture_banks[dst_bank]` if requested.
    fn record_composite_2d(
        &mut self,
        cmd: vk::CommandBuffer,
        post_idx: usize,
        push: CompositePush,
    ) {
        transition_image(
            &self.dev.device,
            cmd,
            &mut self.targets.top_screen,
            vk::ImageLayout::GENERAL,
            vk::ImageAspectFlags::COLOR,
        );
        transition_image(
            &self.dev.device,
            cmd,
            &mut self.targets.bot_screen,
            vk::ImageLayout::GENERAL,
            vk::ImageAspectFlags::COLOR,
        );
        if push.capture_dst_bank < 4 {
            transition_image(
                &self.dev.device,
                cmd,
                &mut self.targets.capture_out,
                vk::ImageLayout::GENERAL,
                vk::ImageAspectFlags::COLOR,
            );
        }

        let gx = self.targets.width.div_ceil(16);
        let gy = self.targets.height.div_ceil(16);
        // SAFETY: Descriptors and storage image layouts match `composite2d.comp`.
        unsafe {
            let d = &self.dev.device;
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipelines.pipe_comp2d);
            d.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.pipelines.pl_comp2d,
                0,
                &[self.ds_comp2d[post_idx]],
                &[],
            );
            d.cmd_push_constants(
                cmd,
                self.pipelines.pl_comp2d,
                vk::ShaderStageFlags::COMPUTE,
                0,
                slice_as_bytes(std::slice::from_ref(&push)),
            );
            d.cmd_dispatch(cmd, gx, gy, 1);
        }

        transition_image(
            &self.dev.device,
            cmd,
            &mut self.targets.top_screen,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            vk::ImageAspectFlags::COLOR,
        );
        transition_image(
            &self.dev.device,
            cmd,
            &mut self.targets.bot_screen,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            vk::ImageAspectFlags::COLOR,
        );

        // Copy hi-res capture output into the target VRAM bank texture for future frames.
        if push.capture_dst_bank < 4 {
            let bank = push.capture_dst_bank as usize;
            transition_image(
                &self.dev.device,
                cmd,
                &mut self.targets.capture_out,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                vk::ImageAspectFlags::COLOR,
            );
            transition_image(
                &self.dev.device,
                cmd,
                &mut self.targets.capture_banks[bank],
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageAspectFlags::COLOR,
            );
            let copy = vk::ImageCopy {
                src_subresource: vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                },
                src_offset: vk::Offset3D::default(),
                dst_subresource: vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                },
                dst_offset: vk::Offset3D::default(),
                extent: vk::Extent3D {
                    width: self.targets.width,
                    height: self.targets.height,
                    depth: 1,
                },
            };
            // SAFETY: `capture_out` is TRANSFER_SRC and `capture_banks[bank]` is TRANSFER_DST.
            unsafe {
                self.dev.device.cmd_copy_image(
                    cmd,
                    self.targets.capture_out.image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    self.targets.capture_banks[bank].image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[copy],
                );
            }
            transition_image(
                &self.dev.device,
                cmd,
                &mut self.targets.capture_banks[bank],
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::ImageAspectFlags::COLOR,
            );
        }
    }

    /// Submits a standalone `composite2d.comp` pass when needed outside `present` (e.g. skipped frame with capture).
    fn flush_pending_composite(&mut self) -> Result<(), Error> {
        let Some((post_idx, push)) = self.pending_composite.take() else {
            return Ok(());
        };
        self.wait_2d()?;
        let cmd = self.cmd_2d;
        // SAFETY: `cmd_2d` is idle.
        unsafe {
            self.dev
                .device
                .reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .map_err(|e| vk_err("vkResetCommandBuffer(2d)", e))?;
            self.dev
                .device
                .begin_command_buffer(
                    cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(|e| vk_err("vkBeginCommandBuffer(2d)", e))?;
        }
        self.record_composite_2d(cmd, post_idx, push);
        // SAFETY: Submit asynchronously on `fence_2d`.
        unsafe {
            self.dev
                .device
                .end_command_buffer(cmd)
                .map_err(|e| vk_err("vkEndCommandBuffer(2d)", e))?;
            let cmds = [cmd];
            let submit = vk::SubmitInfo::default().command_buffers(&cmds);
            self.dev
                .device
                .queue_submit(self.dev.queue, &[submit], self.fence_2d)
                .map_err(|e| vk_err("vkQueueSubmit(2d)", e))?;
        }
        self.in_flight_2d = true;
        self.in_flight_post3d = Some(post_idx);
        Ok(())
    }

    fn build_present_uniforms(
        &self,
        params: PresentParams,
        stride_u32: Option<u32>,
    ) -> PresentUniforms {
        let scale = self.targets.scale;
        let (out_w, out_h) =
            params.layout.dimensions_scaled_rotated(params.gap, scale, params.rotation);
        let mult = params.layout.output_scale(scale) as i32;
        let mut rects = [[0i32; 4]; 3];
        let mut screens = [0u32; 4];
        let mut num_rects = 0usize;
        for placement in
            params.layout.placements_swapped(params.gap, params.swap_screens).into_iter().flatten()
        {
            rects[num_rects] = [
                placement.x as i32 * mult,
                placement.y as i32 * mult,
                placement.w as i32 * mult,
                placement.h as i32 * mult,
            ];
            screens[num_rects] = match placement.screen {
                DsScreen::Top => 0,
                DsScreen::Bottom => 1,
            };
            num_rects += 1;
        }
        PresentUniforms {
            out_w,
            out_h,
            stride_u32: stride_u32.unwrap_or(out_w),
            fxaa_enabled: u32::from(params.fxaa),
            num_rects: num_rects as u32,
            rotation: params.rotation.as_u32(),
            pad1: 0,
            pad2: 0,
            rects,
            screens,
        }
    }

    /// Runs `present.comp` into the host-visible staging buffer and copies packed RGBA8 pixels into `out`.
    pub(crate) fn present_to_pixels(
        &mut self,
        params: PresentParams,
        out: &mut [u8],
    ) -> Result<(u32, u32), Error> {
        self.wait_2d()?;
        let uniforms = self.build_present_uniforms(params, None);
        let byte_len = (uniforms.out_w as usize) * (uniforms.out_h as usize) * 4;
        assert_eq!(out.len(), byte_len, "present_to_pixels output buffer size mismatch");

        if (byte_len as u64) > self.buf_present_staging.size {
            self.buf_present_staging = self.dev.create_buffer(
                byte_len as u64,
                vk::BufferUsageFlags::STORAGE_BUFFER,
                true,
            )?;
            self.bound_present_buf = vk::Buffer::null();
        }
        self.bind_present_output_buffer(self.buf_present_staging.buffer);
        self.buf_present_uniforms.write_bytes(0, slice_as_bytes(std::slice::from_ref(&uniforms)));

        let cmd = self.cmd_2d;
        let pending = self.pending_composite.take();
        // SAFETY: `cmd_2d` is idle.
        unsafe {
            let d = &self.dev.device;
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .map_err(|e| vk_err("vkResetCommandBuffer(present)", e))?;
            d.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(|e| vk_err("vkBeginCommandBuffer(present)", e))?;
        }

        if let Some((post_idx, push)) = pending {
            self.record_composite_2d(cmd, post_idx, push);
        }

        // SAFETY: `top_screen` and `bot_screen` are in SHADER_READ_ONLY_OPTIMAL.
        unsafe {
            let d = &self.dev.device;
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipelines.pipe_present);
            d.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.pipelines.pl_present,
                0,
                &[self.ds_present],
                &[],
            );
            d.cmd_dispatch(cmd, uniforms.out_w.div_ceil(16), uniforms.out_h.div_ceil(16), 1);

            let mem_barrier = vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                .dst_access_mask(vk::AccessFlags::HOST_READ);
            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &[mem_barrier],
                &[],
                &[],
            );
            d.end_command_buffer(cmd).map_err(|e| vk_err("vkEndCommandBuffer(present)", e))?;
            let cmds = [cmd];
            let submit = vk::SubmitInfo::default().command_buffers(&cmds);
            d.queue_submit(self.dev.queue, &[submit], self.fence_2d)
                .map_err(|e| vk_err("vkQueueSubmit(present)", e))?;
        }
        self.in_flight_2d = true;
        self.in_flight_post3d = pending.map(|(p, _)| p);
        self.wait_2d()?;

        self.buf_present_staging.read_bytes(0, out);
        Ok((uniforms.out_w, uniforms.out_h))
    }

    /// Runs `composite2d.comp` (if pending) + `present.comp` in a single `vkQueueSubmit` directly
    /// into an externally exported `SharedBuffer` with semaphore synchronization (zero-copy).
    #[cfg(unix)]
    pub(crate) fn present_to_shared_buffer(
        &mut self,
        params: PresentParams,
        target_buffer: vk::Buffer,
        wait_released: Option<vk::Semaphore>,
        signal_ready: vk::Semaphore,
    ) -> Result<(u32, u32), Error> {
        self.wait_2d()?;
        let uniforms = self.build_present_uniforms(params, None);
        self.bind_present_output_buffer(target_buffer);
        self.buf_present_uniforms.write_bytes(0, slice_as_bytes(std::slice::from_ref(&uniforms)));

        let cmd = self.cmd_2d;
        let pending = self.pending_composite.take();
        // SAFETY: `cmd_2d` is idle; `target_buffer` is kept alive by `Sharing` until signaled released.
        unsafe {
            let d = &self.dev.device;
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .map_err(|e| vk_err("vkResetCommandBuffer(shared)", e))?;
            d.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(|e| vk_err("vkBeginCommandBuffer(shared)", e))?;
        }

        if let Some((post_idx, push)) = pending {
            self.record_composite_2d(cmd, post_idx, push);
        }

        // SAFETY: `top_screen` and `bot_screen` are in SHADER_READ_ONLY_OPTIMAL.
        unsafe {
            let d = &self.dev.device;
            if wait_released.is_some() {
                // Acquire buffer ownership back from VK_QUEUE_FAMILY_EXTERNAL.
                let acquire = vk::BufferMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::empty())
                    .dst_access_mask(vk::AccessFlags::SHADER_WRITE)
                    .src_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
                    .dst_queue_family_index(self.dev.queue_family)
                    .buffer(target_buffer)
                    .offset(0)
                    .size(vk::WHOLE_SIZE);
                d.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[acquire],
                    &[],
                );
            }

            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipelines.pipe_present);
            d.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.pipelines.pl_present,
                0,
                &[self.ds_present],
                &[],
            );
            d.cmd_dispatch(cmd, uniforms.out_w.div_ceil(16), uniforms.out_h.div_ceil(16), 1);

            // Release buffer ownership to VK_QUEUE_FAMILY_EXTERNAL for OpenGL import.
            let release = vk::BufferMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                .dst_access_mask(vk::AccessFlags::empty())
                .src_queue_family_index(self.dev.queue_family)
                .dst_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
                .buffer(target_buffer)
                .offset(0)
                .size(vk::WHOLE_SIZE);
            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[release],
                &[],
            );

            d.end_command_buffer(cmd).map_err(|e| vk_err("vkEndCommandBuffer(shared)", e))?;

            let cmds = [cmd];
            let wait_sems = wait_released.map(|s| [s]);
            let wait_stages = [vk::PipelineStageFlags::COMPUTE_SHADER];
            let signal_sems = [signal_ready];
            let mut submit =
                vk::SubmitInfo::default().command_buffers(&cmds).signal_semaphores(&signal_sems);
            if let Some(ref ws) = wait_sems {
                submit = submit.wait_semaphores(ws).wait_dst_stage_mask(&wait_stages);
            }
            d.queue_submit(self.dev.queue, &[submit], self.fence_2d)
                .map_err(|e| vk_err("vkQueueSubmit(shared)", e))?;
        }
        self.in_flight_2d = true;
        self.in_flight_post3d = pending.map(|(p, _)| p);
        Ok((uniforms.out_w, uniforms.out_h))
    }

    /// Runs `composite2d.comp` (if pending) + `present.comp` into `target_buffer`, and copies that
    /// into a picture that Android or macOS shows from where it is.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub(crate) fn present_to_picture(
        &mut self,
        params: PresentParams,
        target_buffer: vk::Buffer,
        ring: &forge_gpu_picture::Ring,
        target: &forge_gpu_picture::Target,
    ) -> Result<(u32, u32), Error> {
        self.wait_2d()?;
        let uniforms = self.build_present_uniforms(params, None);
        self.bind_present_output_buffer(target_buffer);
        self.buf_present_uniforms.write_bytes(0, slice_as_bytes(std::slice::from_ref(&uniforms)));

        let cmd = self.cmd_2d;
        let pending = self.pending_composite.take();
        // SAFETY: `cmd_2d` is idle, and the caller keeps `target_buffer` and `ring` until the device is.
        unsafe {
            let d = &self.dev.device;
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .map_err(|e| vk_err("vkResetCommandBuffer(picture)", e))?;
            d.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(|e| vk_err("vkBeginCommandBuffer(picture)", e))?;
        }

        if let Some((post_idx, push)) = pending {
            self.record_composite_2d(cmd, post_idx, push);
        }

        // SAFETY: `top_screen` and `bot_screen` are in SHADER_READ_ONLY_OPTIMAL.
        unsafe {
            let d = &self.dev.device;
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipelines.pipe_present);
            d.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.pipelines.pl_present,
                0,
                &[self.ds_present],
                &[],
            );
            d.cmd_dispatch(cmd, uniforms.out_w.div_ceil(16), uniforms.out_h.div_ceil(16), 1);

            let written = vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                .dst_access_mask(vk::AccessFlags::TRANSFER_READ);
            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[written],
                &[],
                &[],
            );
            ring.copy_buffer(cmd, target, target_buffer, 0, uniforms.out_w);

            d.end_command_buffer(cmd).map_err(|e| vk_err("vkEndCommandBuffer(picture)", e))?;

            let cmds = [cmd];
            let (waits, signals) = (target.wait.as_slice(), target.signal.as_slice());
            let stages = [vk::PipelineStageFlags::TRANSFER];
            let submit = vk::SubmitInfo::default()
                .command_buffers(&cmds)
                .wait_semaphores(waits)
                .wait_dst_stage_mask(&stages[..waits.len()])
                .signal_semaphores(signals);
            d.queue_submit(self.dev.queue, &[submit], self.fence_2d)
                .map_err(|e| vk_err("vkQueueSubmit(picture)", e))?;
        }
        self.in_flight_2d = true;
        self.in_flight_post3d = pending.map(|(p, _)| p);
        // An `IOSurface` has no fence that the window waits for.
        #[cfg(target_os = "macos")]
        self.wait_2d()?;
        Ok((uniforms.out_w, uniforms.out_h))
    }

    /// The buffer that [`Self::present_to_picture`] writes, for a picture of `size`.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub(crate) fn picture_buffer(
        &mut self,
        buffer: &mut Option<GpuBuffer>,
        size: (u32, u32),
    ) -> Result<vk::Buffer, Error> {
        let bytes = u64::from(size.0) * u64::from(size.1) * 4;
        if let Some(there) = buffer
            && there.size >= bytes
        {
            return Ok(there.buffer);
        }
        self.wait_2d()?;
        self.bound_present_buf = vk::Buffer::null();
        *buffer = None;
        let usage = vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC;
        Ok(buffer.insert(self.dev.create_buffer(bytes, usage, false)?).buffer)
    }

    /// Runs `composite2d.comp` (if pending) + `present.comp` directly into a linear `DMA_BUF_EXT`
    /// buffer with 256-byte row stride alignment and waits for GPU completion before returning.
    #[cfg(unix)]
    pub(crate) fn present_to_dmabuf(
        &mut self,
        params: PresentParams,
        target_buffer: vk::Buffer,
        stride_pixels: u32,
    ) -> Result<(u32, u32), Error> {
        self.wait_2d()?;
        let uniforms = self.build_present_uniforms(params, Some(stride_pixels));
        self.bind_present_output_buffer(target_buffer);
        self.buf_present_uniforms.write_bytes(0, slice_as_bytes(std::slice::from_ref(&uniforms)));

        let cmd = self.cmd_2d;
        let pending = self.pending_composite.take();
        // SAFETY: `cmd_2d` is idle and `target_buffer` stays alive until `self.wait_2d()` finishes.
        unsafe {
            let d = &self.dev.device;
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .map_err(|e| vk_err("vkResetCommandBuffer(dmabuf)", e))?;
            d.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(|e| vk_err("vkBeginCommandBuffer(dmabuf)", e))?;
        }

        if let Some((post_idx, push)) = pending {
            self.record_composite_2d(cmd, post_idx, push);
        }

        // SAFETY: `top_screen` and `bot_screen` are in SHADER_READ_ONLY_OPTIMAL.
        unsafe {
            let d = &self.dev.device;
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipelines.pipe_present);
            d.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.pipelines.pl_present,
                0,
                &[self.ds_present],
                &[],
            );
            d.cmd_dispatch(cmd, uniforms.out_w.div_ceil(16), uniforms.out_h.div_ceil(16), 1);

            let release = vk::BufferMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                .dst_access_mask(vk::AccessFlags::empty())
                .src_queue_family_index(self.dev.queue_family)
                .dst_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
                .buffer(target_buffer)
                .offset(0)
                .size(vk::WHOLE_SIZE);
            d.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[release],
                &[],
            );

            d.end_command_buffer(cmd).map_err(|e| vk_err("vkEndCommandBuffer(dmabuf)", e))?;

            let cmds = [cmd];
            let submit = vk::SubmitInfo::default().command_buffers(&cmds);
            d.queue_submit(self.dev.queue, &[submit], self.fence_2d)
                .map_err(|e| vk_err("vkQueueSubmit(dmabuf)", e))?;
        }
        self.in_flight_2d = true;
        self.in_flight_post3d = pending.map(|(p, _)| p);
        self.wait_2d()?;
        Ok((uniforms.out_w, uniforms.out_h))
    }
}

/// Uploads only dirty 512-byte VRAM blocks, coalescing consecutive runs into single `memcpy` calls.
fn upload_dirty_vram(buf: &mut GpuBuffer, data: &[u8], dirty: &[u64]) {
    const BLOCK: usize = 512;
    let mut run_start: Option<usize> = None;
    for (wi, &word) in dirty.iter().enumerate() {
        let base = wi * 64;
        if word == u64::MAX {
            run_start.get_or_insert(base);
            continue;
        }
        if word == 0 {
            if let Some(s) = run_start.take() {
                buf.write_bytes(s * BLOCK, &data[s * BLOCK..base * BLOCK]);
            }
            continue;
        }
        let mut bit = 0usize;
        while bit < 64 {
            let rem = word >> bit;
            if rem == 0 {
                if let Some(s) = run_start.take() {
                    buf.write_bytes(s * BLOCK, &data[s * BLOCK..(base + bit) * BLOCK]);
                }
                break;
            }
            let gap = rem.trailing_zeros() as usize;
            if gap > 0 {
                if let Some(s) = run_start.take() {
                    buf.write_bytes(s * BLOCK, &data[s * BLOCK..(base + bit) * BLOCK]);
                }
                bit += gap;
            }
            let ones = (!(word >> bit)).trailing_zeros() as usize;
            let run_len = ones.min(64 - bit);
            run_start.get_or_insert(base + bit);
            bit += run_len;
            if bit < 64 {
                let s = run_start.take().unwrap();
                buf.write_bytes(s * BLOCK, &data[s * BLOCK..(base + bit) * BLOCK]);
            }
        }
    }
    if let Some(s) = run_start {
        let end = dirty.len() * 64;
        buf.write_bytes(s * BLOCK, &data[s * BLOCK..end * BLOCK]);
    }
}

/// Records one Pass-2 draw batch (shadow mask, shadow polygon, or translucent with exact stencil rules).
unsafe fn record_pass2_batch(
    d: &ash::Device,
    cmd: vk::CommandBuffer,
    p: &Pipelines,
    batch: &DrawBatch,
    alpha_blend_on: bool,
    clear_has_zero_alpha: bool,
) {
    match batch.kind {
        BatchKind::ShadowMask => {
            if batch.clear_shadow_mask {
                // SAFETY: Valid pipeline and active render pass.
                unsafe {
                    d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, p.pipe_shadow_clear);
                    d.cmd_set_stencil_reference(cmd, vk::StencilFaceFlags::FRONT_AND_BACK, 0);
                    d.cmd_draw(cmd, 3, 1, 0, 0);
                }
            }
            let pipe = if batch.is_line { p.pipe_shadow_mask_line } else { p.pipe_shadow_mask_tri };
            let push = PolyPush { pass_mode: 1, alpha_blend: 0 };
            // SAFETY: Valid pipeline, push constants, and index buffer.
            unsafe {
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipe);
                d.cmd_push_constants(
                    cmd,
                    p.pl_3d,
                    vk::ShaderStageFlags::FRAGMENT,
                    0,
                    slice_as_bytes(std::slice::from_ref(&push)),
                );
                d.cmd_set_stencil_reference(cmd, vk::StencilFaceFlags::FRONT_AND_BACK, 0x40);
                d.cmd_draw_indexed(cmd, batch.index_count, 1, batch.first_index, 0, 0);
            }
        }
        BatchKind::ShadowPoly => {
            let pipe = if batch.is_line { p.pipe_shadow_poly_line } else { p.pipe_shadow_poly_tri };
            let push = PolyPush { pass_mode: 2, alpha_blend: u32::from(alpha_blend_on) };
            // SAFETY: Valid pipeline, push constants, and index buffer.
            unsafe {
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipe);
                d.cmd_push_constants(
                    cmd,
                    p.pl_3d,
                    vk::ShaderStageFlags::FRAGMENT,
                    0,
                    slice_as_bytes(std::slice::from_ref(&push)),
                );
                d.cmd_set_stencil_reference(cmd, vk::StencilFaceFlags::FRONT_AND_BACK, 0x40);
                d.cmd_draw_indexed(cmd, batch.index_count, 1, batch.first_index, 0, 0);
            }
        }
        BatchKind::Translucent => {
            let il = usize::from(batch.is_line);
            let de = usize::from(batch.depth_equal);
            let dw = usize::from(batch.depth_write);
            let push = PolyPush { pass_mode: 3, alpha_blend: u32::from(alpha_blend_on) };
            // SAFETY: Valid pipelines, push constants, and index buffer.
            unsafe {
                d.cmd_push_constants(
                    cmd,
                    p.pl_3d,
                    vk::ShaderStageFlags::FRAGMENT,
                    0,
                    slice_as_bytes(std::slice::from_ref(&push)),
                );
                if alpha_blend_on {
                    if clear_has_zero_alpha {
                        // Step 1: Draw unblended over empty (dstalpha==0) pixels and set bit 7 + poly_id.
                        d.cmd_bind_pipeline(
                            cmd,
                            vk::PipelineBindPoint::GRAPHICS,
                            p.pipe_trans[il][de][dw][0],
                        );
                        d.cmd_set_stencil_reference(
                            cmd,
                            vk::StencilFaceFlags::FRONT_AND_BACK,
                            0x80 | u32::from(batch.poly_id),
                        );
                        d.cmd_draw_indexed(cmd, batch.index_count, 1, batch.first_index, 0, 0);
                    }
                    // Step 2: Alpha-blend over non-empty pixels whose last translucent poly_id differs.
                    d.cmd_bind_pipeline(
                        cmd,
                        vk::PipelineBindPoint::GRAPHICS,
                        p.pipe_trans[il][de][dw][1],
                    );
                    d.cmd_set_stencil_reference(
                        cmd,
                        vk::StencilFaceFlags::FRONT_AND_BACK,
                        u32::from(batch.poly_id),
                    );
                    d.cmd_draw_indexed(cmd, batch.index_count, 1, batch.first_index, 0, 0);
                } else {
                    // Alpha blending disabled in DISP3DCNT: replace directly, still rejecting same poly_id.
                    d.cmd_bind_pipeline(
                        cmd,
                        vk::PipelineBindPoint::GRAPHICS,
                        p.pipe_trans[il][de][dw][2],
                    );
                    d.cmd_set_stencil_reference(
                        cmd,
                        vk::StencilFaceFlags::FRONT_AND_BACK,
                        0x80 | u32::from(batch.poly_id),
                    );
                    d.cmd_draw_indexed(cmd, batch.index_count, 1, batch.first_index, 0, 0);
                }
            }
        }
        BatchKind::Opaque => {}
    }
}

fn pick_depth_format(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
) -> Result<vk::Format, Error> {
    let needed =
        vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT | vk::FormatFeatureFlags::SAMPLED_IMAGE;
    for fmt in [vk::Format::D32_SFLOAT_S8_UINT, vk::Format::D24_UNORM_S8_UINT] {
        // SAFETY: Valid physical device.
        let props = unsafe { instance.get_physical_device_format_properties(physical, fmt) };
        if props.optimal_tiling_features.contains(needed) {
            return Ok(fmt);
        }
    }
    Err(msg_err(
        "no supported Vulkan depth-stencil format (D32_SFLOAT_S8_UINT / D24_UNORM_S8_UINT)",
    ))
}

fn create_sampler(device: &ash::Device, filter: vk::Filter) -> Result<vk::Sampler, Error> {
    let info = vk::SamplerCreateInfo::default()
        .mag_filter(filter)
        .min_filter(filter)
        .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE);
    // SAFETY: Valid device and sampler create info.
    unsafe { device.create_sampler(&info, None) }.map_err(|e| vk_err("vkCreateSampler", e))
}

fn transition_image(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    img: &mut GpuImage,
    new_layout: vk::ImageLayout,
    aspect: vk::ImageAspectFlags,
) {
    if img.layout == new_layout {
        return;
    }
    let (src_access, src_stage) = layout_sync(img.layout);
    let (dst_access, dst_stage) = layout_sync(new_layout);
    let barrier = vk::ImageMemoryBarrier::default()
        .src_access_mask(src_access)
        .dst_access_mask(dst_access)
        .old_layout(img.layout)
        .new_layout(new_layout)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(img.image)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: aspect,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        });
    // SAFETY: Valid command buffer and image barrier.
    unsafe {
        device.cmd_pipeline_barrier(
            cmd,
            src_stage,
            dst_stage,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[barrier],
        );
    }
    img.layout = new_layout;
}

fn layout_sync(layout: vk::ImageLayout) -> (vk::AccessFlags, vk::PipelineStageFlags) {
    match layout {
        vk::ImageLayout::UNDEFINED => {
            (vk::AccessFlags::empty(), vk::PipelineStageFlags::TOP_OF_PIPE)
        }
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL => (
            vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
        ),
        vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL => (
            vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
                | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
            vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
                | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS,
        ),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => (
            vk::AccessFlags::SHADER_READ,
            vk::PipelineStageFlags::FRAGMENT_SHADER | vk::PipelineStageFlags::COMPUTE_SHADER,
        ),
        vk::ImageLayout::GENERAL => (
            vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE,
            vk::PipelineStageFlags::COMPUTE_SHADER,
        ),
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL => {
            (vk::AccessFlags::TRANSFER_READ, vk::PipelineStageFlags::TRANSFER)
        }
        vk::ImageLayout::TRANSFER_DST_OPTIMAL => {
            (vk::AccessFlags::TRANSFER_WRITE, vk::PipelineStageFlags::TRANSFER)
        }
        _ => (
            vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
            vk::PipelineStageFlags::ALL_COMMANDS,
        ),
    }
}

fn create_scale_targets(
    dev: &Arc<VkDeviceInner>,
    pipelines: &Pipelines,
    scale: u32,
) -> Result<ScaleTargets, Error> {
    let width = SCREEN_WIDTH as u32 * scale;
    let height = SCREEN_HEIGHT as u32 * scale;

    let color3d = dev.create_image(
        width,
        height,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED,
        vk::ImageAspectFlags::COLOR,
        false,
    )?;
    let attr3d = dev.create_image(
        width,
        height,
        vk::Format::R32_UINT,
        vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED,
        vk::ImageAspectFlags::COLOR,
        false,
    )?;
    let depth3d = dev.create_image(
        width,
        height,
        dev.depth_format,
        vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT | vk::ImageUsageFlags::SAMPLED,
        vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        true,
    )?;
    let post3d_usage = vk::ImageUsageFlags::COLOR_ATTACHMENT
        | vk::ImageUsageFlags::SAMPLED
        | vk::ImageUsageFlags::TRANSFER_SRC
        | vk::ImageUsageFlags::TRANSFER_DST;
    let post3d = [
        dev.create_image(
            width,
            height,
            vk::Format::R8G8B8A8_UNORM,
            post3d_usage,
            vk::ImageAspectFlags::COLOR,
            false,
        )?,
        dev.create_image(
            width,
            height,
            vk::Format::R8G8B8A8_UNORM,
            post3d_usage,
            vk::ImageAspectFlags::COLOR,
            false,
        )?,
    ];
    let screen_usage = vk::ImageUsageFlags::STORAGE
        | vk::ImageUsageFlags::SAMPLED
        | vk::ImageUsageFlags::TRANSFER_DST;
    let top_screen = dev.create_image(
        width,
        height,
        vk::Format::R8G8B8A8_UNORM,
        screen_usage,
        vk::ImageAspectFlags::COLOR,
        false,
    )?;
    let bot_screen = dev.create_image(
        width,
        height,
        vk::Format::R8G8B8A8_UNORM,
        screen_usage,
        vk::ImageAspectFlags::COLOR,
        false,
    )?;
    let capture_out = dev.create_image(
        width,
        height,
        vk::Format::R8G8B8A8_UNORM,
        vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC,
        vk::ImageAspectFlags::COLOR,
        false,
    )?;
    let mut cap_vec = Vec::with_capacity(4);
    for _ in 0..4 {
        cap_vec.push(dev.create_image(
            width,
            height,
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
            vk::ImageAspectFlags::COLOR,
            false,
        )?);
    }
    let capture_banks: [GpuImage; 4] = cap_vec.try_into().ok().unwrap();

    let att1 = [color3d.view, attr3d.view, depth3d.view];
    let fb1_info = vk::FramebufferCreateInfo::default()
        .render_pass(pipelines.rp_pass1)
        .attachments(&att1)
        .width(width)
        .height(height)
        .layers(1);
    // SAFETY: Attachments match `rp_pass1`.
    let fb_pass1 = unsafe { dev.device.create_framebuffer(&fb1_info, None) }
        .map_err(|e| vk_err("vkCreateFramebuffer(pass1)", e))?;

    let att2 = [color3d.view, depth3d.view];
    let fb2_info = vk::FramebufferCreateInfo::default()
        .render_pass(pipelines.rp_pass2)
        .attachments(&att2)
        .width(width)
        .height(height)
        .layers(1);
    // SAFETY: Attachments match `rp_pass2`.
    let fb_pass2 = unsafe { dev.device.create_framebuffer(&fb2_info, None) }
        .map_err(|e| vk_err("vkCreateFramebuffer(pass2)", e))?;

    let att3_0 = [post3d[0].view];
    let fb3_0_info = vk::FramebufferCreateInfo::default()
        .render_pass(pipelines.rp_post3d)
        .attachments(&att3_0)
        .width(width)
        .height(height)
        .layers(1);
    // SAFETY: Attachments match `rp_post3d`.
    let fb_post3d_0 = unsafe { dev.device.create_framebuffer(&fb3_0_info, None) }
        .map_err(|e| vk_err("vkCreateFramebuffer(post3d[0])", e))?;

    let att3_1 = [post3d[1].view];
    let fb3_1_info = vk::FramebufferCreateInfo::default()
        .render_pass(pipelines.rp_post3d)
        .attachments(&att3_1)
        .width(width)
        .height(height)
        .layers(1);
    // SAFETY: Attachments match `rp_post3d`.
    let fb_post3d_1 = unsafe { dev.device.create_framebuffer(&fb3_1_info, None) }
        .map_err(|e| vk_err("vkCreateFramebuffer(post3d[1])", e))?;
    let fb_post3d = [fb_post3d_0, fb_post3d_1];

    Ok(ScaleTargets {
        scale,
        width,
        height,
        color3d,
        attr3d,
        depth3d,
        post3d,
        top_screen,
        bot_screen,
        capture_out,
        capture_banks,
        fb_pass1,
        fb_pass2,
        fb_post3d,
    })
}

fn create_shader_module(device: &ash::Device, bytes: &[u8]) -> Result<vk::ShaderModule, Error> {
    let words = spirv_words(bytes);
    let info = vk::ShaderModuleCreateInfo::default().code(&words);
    // SAFETY: `words` is valid SPIR-V compiled by `glslc`.
    unsafe { device.create_shader_module(&info, None) }
        .map_err(|e| vk_err("vkCreateShaderModule", e))
}

#[allow(clippy::too_many_lines)]
fn create_pipelines(device: &ash::Device, depth_format: vk::Format) -> Result<Pipelines, Error> {
    // ---- Descriptor Set Layouts ----
    let b_3d = [
        vk::DescriptorSetLayoutBinding {
            binding: 0,
            descriptor_type: vk::DescriptorType::UNIFORM_BUFFER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::FRAGMENT,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 1,
            descriptor_type: vk::DescriptorType::STORAGE_BUFFER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::FRAGMENT,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 2,
            descriptor_type: vk::DescriptorType::STORAGE_BUFFER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::FRAGMENT,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 3,
            descriptor_type: vk::DescriptorType::STORAGE_BUFFER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::FRAGMENT,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 4,
            descriptor_type: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::FRAGMENT,
            ..Default::default()
        },
    ];
    // SAFETY: Valid bindings.
    let dsl_3d = unsafe {
        device.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&b_3d),
            None,
        )
    }
    .map_err(|e| vk_err("dsl_3d", e))?;

    let b_post3d = [
        vk::DescriptorSetLayoutBinding {
            binding: 0,
            descriptor_type: vk::DescriptorType::UNIFORM_BUFFER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::FRAGMENT,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 1,
            descriptor_type: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::FRAGMENT,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 2,
            descriptor_type: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::FRAGMENT,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 3,
            descriptor_type: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::FRAGMENT,
            ..Default::default()
        },
    ];
    // SAFETY: Valid bindings.
    let dsl_post3d = unsafe {
        device.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&b_post3d),
            None,
        )
    }
    .map_err(|e| vk_err("dsl_post3d", e))?;

    let b_comp2d = [
        vk::DescriptorSetLayoutBinding {
            binding: 0,
            descriptor_type: vk::DescriptorType::STORAGE_BUFFER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::COMPUTE,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 1,
            descriptor_type: vk::DescriptorType::STORAGE_BUFFER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::COMPUTE,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 2,
            descriptor_type: vk::DescriptorType::STORAGE_BUFFER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::COMPUTE,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 3,
            descriptor_type: vk::DescriptorType::STORAGE_BUFFER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::COMPUTE,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 4,
            descriptor_type: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::COMPUTE,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 5,
            descriptor_type: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            descriptor_count: 4,
            stage_flags: vk::ShaderStageFlags::COMPUTE,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 6,
            descriptor_type: vk::DescriptorType::STORAGE_IMAGE,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::COMPUTE,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 7,
            descriptor_type: vk::DescriptorType::STORAGE_IMAGE,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::COMPUTE,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 8,
            descriptor_type: vk::DescriptorType::STORAGE_IMAGE,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::COMPUTE,
            ..Default::default()
        },
    ];
    // SAFETY: Valid bindings.
    let dsl_comp2d = unsafe {
        device.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&b_comp2d),
            None,
        )
    }
    .map_err(|e| vk_err("dsl_comp2d", e))?;

    let b_present = [
        vk::DescriptorSetLayoutBinding {
            binding: 0,
            descriptor_type: vk::DescriptorType::UNIFORM_BUFFER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::COMPUTE,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 1,
            descriptor_type: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::COMPUTE,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 2,
            descriptor_type: vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::COMPUTE,
            ..Default::default()
        },
        vk::DescriptorSetLayoutBinding {
            binding: 3,
            descriptor_type: vk::DescriptorType::STORAGE_BUFFER,
            descriptor_count: 1,
            stage_flags: vk::ShaderStageFlags::COMPUTE,
            ..Default::default()
        },
    ];
    // SAFETY: Valid bindings.
    let dsl_present = unsafe {
        device.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&b_present),
            None,
        )
    }
    .map_err(|e| vk_err("dsl_present", e))?;

    // ---- Pipeline Layouts ----
    let pc_3d = [vk::PushConstantRange {
        stage_flags: vk::ShaderStageFlags::FRAGMENT,
        offset: 0,
        size: std::mem::size_of::<PolyPush>() as u32,
    }];
    let set_3d = [dsl_3d];
    // SAFETY: Valid set layouts and push constants.
    let pl_3d = unsafe {
        device.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default()
                .set_layouts(&set_3d)
                .push_constant_ranges(&pc_3d),
            None,
        )
    }
    .map_err(|e| vk_err("pl_3d", e))?;

    let set_post3d = [dsl_post3d];
    // SAFETY: Valid set layout.
    let pl_post3d = unsafe {
        device.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default().set_layouts(&set_post3d),
            None,
        )
    }
    .map_err(|e| vk_err("pl_post3d", e))?;

    let pc_comp2d = [vk::PushConstantRange {
        stage_flags: vk::ShaderStageFlags::COMPUTE,
        offset: 0,
        size: std::mem::size_of::<CompositePush>() as u32,
    }];
    let set_comp2d = [dsl_comp2d];
    // SAFETY: Valid set layout and push constants.
    let pl_comp2d = unsafe {
        device.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default()
                .set_layouts(&set_comp2d)
                .push_constant_ranges(&pc_comp2d),
            None,
        )
    }
    .map_err(|e| vk_err("pl_comp2d", e))?;

    let set_present = [dsl_present];
    // SAFETY: Valid set layout.
    let pl_present = unsafe {
        device.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default().set_layouts(&set_present),
            None,
        )
    }
    .map_err(|e| vk_err("pl_present", e))?;

    // ---- Render Passes ----
    let rp_pass1 = create_rp_pass1(device, depth_format)?;
    let rp_pass2 = create_rp_pass2(device, depth_format)?;
    let rp_post3d = create_rp_post3d(device)?;

    // ---- Shader Modules (destroyed right after pipeline creation) ----
    let m_clear_v = create_shader_module(device, shaders::CLEAR3D_VERT)?;
    let m_clear_f = create_shader_module(device, shaders::CLEAR3D_FRAG)?;
    let m_poly_v = create_shader_module(device, shaders::POLY3D_VERT)?;
    let m_poly_f = create_shader_module(device, shaders::POLY3D_FRAG)?;
    let m_post_v = create_shader_module(device, shaders::POST3D_VERT)?;
    let m_post_f = create_shader_module(device, shaders::POST3D_FRAG)?;
    let m_comp2d = create_shader_module(device, shaders::COMPOSITE2D_COMP)?;
    let m_present = create_shader_module(device, shaders::PRESENT_COMP)?;

    let entry = c"main";

    // Vertex input matching `GpuVertex` (32 bytes).
    let vtx_binding = [vk::VertexInputBindingDescription {
        binding: 0,
        stride: std::mem::size_of::<GpuVertex>() as u32,
        input_rate: vk::VertexInputRate::VERTEX,
    }];
    let vtx_attrs = [
        vk::VertexInputAttributeDescription {
            location: 0,
            binding: 0,
            format: vk::Format::R32G32_SINT,
            offset: 0,
        },
        vk::VertexInputAttributeDescription {
            location: 1,
            binding: 0,
            format: vk::Format::R32_SINT,
            offset: 8,
        },
        vk::VertexInputAttributeDescription {
            location: 2,
            binding: 0,
            format: vk::Format::R32_SFLOAT,
            offset: 12,
        },
        vk::VertexInputAttributeDescription {
            location: 3,
            binding: 0,
            format: vk::Format::R16G16B16A16_UINT,
            offset: 16,
        },
        vk::VertexInputAttributeDescription {
            location: 4,
            binding: 0,
            format: vk::Format::R16G16_SINT,
            offset: 24,
        },
    ];

    let empty_vi = vk::PipelineVertexInputStateCreateInfo::default();
    let poly_vi = vk::PipelineVertexInputStateCreateInfo::default()
        .vertex_binding_descriptions(&vtx_binding)
        .vertex_attribute_descriptions(&vtx_attrs);

    let dyn_states_gfx = [
        vk::DynamicState::VIEWPORT,
        vk::DynamicState::SCISSOR,
        vk::DynamicState::STENCIL_REFERENCE,
    ];
    let dyn_gfx = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states_gfx);
    let dyn_states_post = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dyn_post = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states_post);

    let vp_state =
        vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
    let rast = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .front_face(vk::FrontFace::CLOCKWISE)
        .line_width(1.0);
    let msaa = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);

    let blend_off_rgba = vk::PipelineColorBlendAttachmentState {
        blend_enable: vk::FALSE,
        color_write_mask: vk::ColorComponentFlags::RGBA,
        ..Default::default()
    };
    let blend_off_attr = vk::PipelineColorBlendAttachmentState {
        blend_enable: vk::FALSE,
        color_write_mask: vk::ColorComponentFlags::R,
        ..Default::default()
    };
    let blend_none_mask = vk::PipelineColorBlendAttachmentState {
        blend_enable: vk::FALSE,
        color_write_mask: vk::ColorComponentFlags::empty(),
        ..Default::default()
    };
    let blend_ds_alpha = vk::PipelineColorBlendAttachmentState {
        blend_enable: vk::TRUE,
        src_color_blend_factor: vk::BlendFactor::SRC_ALPHA,
        dst_color_blend_factor: vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
        color_blend_op: vk::BlendOp::ADD,
        src_alpha_blend_factor: vk::BlendFactor::ONE,
        dst_alpha_blend_factor: vk::BlendFactor::ONE,
        alpha_blend_op: vk::BlendOp::MAX,
        color_write_mask: vk::ColorComponentFlags::RGBA,
    };

    let make_gfx = |vert: vk::ShaderModule,
                    frag: vk::ShaderModule,
                    vi: &vk::PipelineVertexInputStateCreateInfo<'_>,
                    topo: vk::PrimitiveTopology,
                    ds: &vk::PipelineDepthStencilStateCreateInfo<'_>,
                    blends: &[vk::PipelineColorBlendAttachmentState],
                    dyn_state: &vk::PipelineDynamicStateCreateInfo<'_>,
                    layout: vk::PipelineLayout,
                    rp: vk::RenderPass|
     -> Result<vk::Pipeline, Error> {
        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(vert)
                .name(entry),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(frag)
                .name(entry),
        ];
        let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(topo);
        let cb = vk::PipelineColorBlendStateCreateInfo::default().attachments(blends);
        let info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(vi)
            .input_assembly_state(&ia)
            .viewport_state(&vp_state)
            .rasterization_state(&rast)
            .multisample_state(&msaa)
            .depth_stencil_state(ds)
            .color_blend_state(&cb)
            .dynamic_state(dyn_state)
            .layout(layout)
            .render_pass(rp)
            .subpass(0);
        // SAFETY: All pipeline create info references remain valid during the call.
        let list =
            unsafe { device.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None) }
                .map_err(|(_, e)| vk_err("vkCreateGraphicsPipelines", e))?;
        Ok(list[0])
    };

    // 1. Clear pass pipeline (writes color, attr, depth, and full 8-bit stencil).
    let ds_clear = vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(true)
        .depth_write_enable(true)
        .depth_compare_op(vk::CompareOp::ALWAYS)
        .stencil_test_enable(true)
        .front(vk::StencilOpState {
            fail_op: vk::StencilOp::REPLACE,
            pass_op: vk::StencilOp::REPLACE,
            depth_fail_op: vk::StencilOp::REPLACE,
            compare_op: vk::CompareOp::ALWAYS,
            compare_mask: 0xFF,
            write_mask: 0xFF,
            reference: 0,
        })
        .back(vk::StencilOpState {
            fail_op: vk::StencilOp::REPLACE,
            pass_op: vk::StencilOp::REPLACE,
            depth_fail_op: vk::StencilOp::REPLACE,
            compare_op: vk::CompareOp::ALWAYS,
            compare_mask: 0xFF,
            write_mask: 0xFF,
            reference: 0,
        });
    let pipe_clear = make_gfx(
        m_clear_v,
        m_clear_f,
        &empty_vi,
        vk::PrimitiveTopology::TRIANGLE_LIST,
        &ds_clear,
        &[blend_off_rgba, blend_off_attr],
        &dyn_gfx,
        pl_3d,
        rp_pass1,
    )?;

    // 2. Opaque pipelines (set stencil bit 7 = 0x80 via write_mask = 0x80).
    let opaque_stencil = vk::StencilOpState {
        fail_op: vk::StencilOp::KEEP,
        pass_op: vk::StencilOp::REPLACE,
        depth_fail_op: vk::StencilOp::KEEP,
        compare_op: vk::CompareOp::ALWAYS,
        compare_mask: 0x00,
        write_mask: 0x80,
        reference: 0x80,
    };
    let ds_opaque_less = vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(true)
        .depth_write_enable(true)
        .depth_compare_op(vk::CompareOp::LESS)
        .stencil_test_enable(true)
        .front(opaque_stencil)
        .back(opaque_stencil);
    let ds_opaque_lequal = ds_opaque_less.depth_compare_op(vk::CompareOp::LESS_OR_EQUAL);

    let pipe_opaque_tri_less = make_gfx(
        m_poly_v,
        m_poly_f,
        &poly_vi,
        vk::PrimitiveTopology::TRIANGLE_LIST,
        &ds_opaque_less,
        &[blend_off_rgba, blend_off_attr],
        &dyn_gfx,
        pl_3d,
        rp_pass1,
    )?;
    let pipe_opaque_tri_lequal = make_gfx(
        m_poly_v,
        m_poly_f,
        &poly_vi,
        vk::PrimitiveTopology::TRIANGLE_LIST,
        &ds_opaque_lequal,
        &[blend_off_rgba, blend_off_attr],
        &dyn_gfx,
        pl_3d,
        rp_pass1,
    )?;
    let pipe_opaque_line_less = make_gfx(
        m_poly_v,
        m_poly_f,
        &poly_vi,
        vk::PrimitiveTopology::LINE_LIST,
        &ds_opaque_less,
        &[blend_off_rgba, blend_off_attr],
        &dyn_gfx,
        pl_3d,
        rp_pass1,
    )?;
    let pipe_opaque_line_lequal = make_gfx(
        m_poly_v,
        m_poly_f,
        &poly_vi,
        vk::PrimitiveTopology::LINE_LIST,
        &ds_opaque_lequal,
        &[blend_off_rgba, blend_off_attr],
        &dyn_gfx,
        pl_3d,
        rp_pass1,
    )?;

    // 3. Shadow clear (zeros stencil bit 6 = 0x40), shadow mask (sets bit 6 on depth fail),
    //    and shadow polygon (draws where bit 6 == 1 and clears bit 6).
    let st_sh_clear = vk::StencilOpState {
        fail_op: vk::StencilOp::ZERO,
        pass_op: vk::StencilOp::ZERO,
        depth_fail_op: vk::StencilOp::ZERO,
        compare_op: vk::CompareOp::ALWAYS,
        compare_mask: 0x00,
        write_mask: 0x40,
        reference: 0,
    };
    let ds_sh_clear = vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(false)
        .depth_write_enable(false)
        .stencil_test_enable(true)
        .front(st_sh_clear)
        .back(st_sh_clear);
    let pipe_shadow_clear = make_gfx(
        m_clear_v,
        m_clear_f,
        &empty_vi,
        vk::PrimitiveTopology::TRIANGLE_LIST,
        &ds_sh_clear,
        &[blend_none_mask],
        &dyn_gfx,
        pl_3d,
        rp_pass2,
    )?;

    let st_sh_mask = vk::StencilOpState {
        fail_op: vk::StencilOp::KEEP,
        pass_op: vk::StencilOp::KEEP,
        depth_fail_op: vk::StencilOp::REPLACE,
        compare_op: vk::CompareOp::ALWAYS,
        compare_mask: 0x00,
        write_mask: 0x40,
        reference: 0x40,
    };
    let ds_sh_mask = vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(true)
        .depth_write_enable(false)
        .depth_compare_op(vk::CompareOp::LESS)
        .stencil_test_enable(true)
        .front(st_sh_mask)
        .back(st_sh_mask);
    let pipe_shadow_mask_tri = make_gfx(
        m_poly_v,
        m_poly_f,
        &poly_vi,
        vk::PrimitiveTopology::TRIANGLE_LIST,
        &ds_sh_mask,
        &[blend_none_mask],
        &dyn_gfx,
        pl_3d,
        rp_pass2,
    )?;
    let pipe_shadow_mask_line = make_gfx(
        m_poly_v,
        m_poly_f,
        &poly_vi,
        vk::PrimitiveTopology::LINE_LIST,
        &ds_sh_mask,
        &[blend_none_mask],
        &dyn_gfx,
        pl_3d,
        rp_pass2,
    )?;

    let st_sh_poly = vk::StencilOpState {
        fail_op: vk::StencilOp::KEEP,
        pass_op: vk::StencilOp::ZERO,
        depth_fail_op: vk::StencilOp::KEEP,
        compare_op: vk::CompareOp::EQUAL,
        compare_mask: 0x40,
        write_mask: 0x40,
        reference: 0x40,
    };
    let ds_sh_poly = vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(true)
        .depth_write_enable(false)
        .depth_compare_op(vk::CompareOp::LESS_OR_EQUAL)
        .stencil_test_enable(true)
        .front(st_sh_poly)
        .back(st_sh_poly);
    let pipe_shadow_poly_tri = make_gfx(
        m_poly_v,
        m_poly_f,
        &poly_vi,
        vk::PrimitiveTopology::TRIANGLE_LIST,
        &ds_sh_poly,
        &[blend_ds_alpha],
        &dyn_gfx,
        pl_3d,
        rp_pass2,
    )?;
    let pipe_shadow_poly_line = make_gfx(
        m_poly_v,
        m_poly_f,
        &poly_vi,
        vk::PrimitiveTopology::LINE_LIST,
        &ds_sh_poly,
        &[blend_ds_alpha],
        &dyn_gfx,
        pl_3d,
        rp_pass2,
    )?;

    // 4. Translucent matrix: [is_line][depth_equal][depth_write][mode: 0=empty, 1=blend, 2=replace]
    let mut pipe_trans = [[[[vk::Pipeline::null(); 3]; 2]; 2]; 2];
    for (is_line, by_line) in pipe_trans.iter_mut().enumerate() {
        let topo = if is_line == 1 {
            vk::PrimitiveTopology::LINE_LIST
        } else {
            vk::PrimitiveTopology::TRIANGLE_LIST
        };
        for (depth_equal, by_eq) in by_line.iter_mut().enumerate() {
            let cmp =
                if depth_equal == 1 { vk::CompareOp::LESS_OR_EQUAL } else { vk::CompareOp::LESS };
            for (depth_write, slot) in by_eq.iter_mut().enumerate() {
                // mode 0: T-empty -> passes where (ref & 0x80) > (dst & 0x80),
                // i.e. dst bit 7 == 0, and writes `0x80 | poly_id` (write_mask = 0xBF).
                let st_empty = vk::StencilOpState {
                    fail_op: vk::StencilOp::KEEP,
                    pass_op: vk::StencilOp::REPLACE,
                    depth_fail_op: vk::StencilOp::KEEP,
                    compare_op: vk::CompareOp::GREATER,
                    compare_mask: 0x80,
                    write_mask: 0xBF,
                    reference: 0,
                };
                let ds_empty = vk::PipelineDepthStencilStateCreateInfo::default()
                    .depth_test_enable(true)
                    .depth_write_enable(depth_write == 1)
                    .depth_compare_op(cmp)
                    .stencil_test_enable(true)
                    .front(st_empty)
                    .back(st_empty);
                slot[0] = make_gfx(
                    m_poly_v,
                    m_poly_f,
                    &poly_vi,
                    topo,
                    &ds_empty,
                    &[blend_off_rgba],
                    &dyn_gfx,
                    pl_3d,
                    rp_pass2,
                )?;

                // mode 1: T-blend -> passes where (dst & 0x3F) != poly_id, writes poly_id to bits 0..5.
                let st_blend = vk::StencilOpState {
                    fail_op: vk::StencilOp::KEEP,
                    pass_op: vk::StencilOp::REPLACE,
                    depth_fail_op: vk::StencilOp::KEEP,
                    compare_op: vk::CompareOp::NOT_EQUAL,
                    compare_mask: 0x3F,
                    write_mask: 0x3F,
                    reference: 0,
                };
                let ds_blend = vk::PipelineDepthStencilStateCreateInfo::default()
                    .depth_test_enable(true)
                    .depth_write_enable(depth_write == 1)
                    .depth_compare_op(cmp)
                    .stencil_test_enable(true)
                    .front(st_blend)
                    .back(st_blend);
                slot[1] = make_gfx(
                    m_poly_v,
                    m_poly_f,
                    &poly_vi,
                    topo,
                    &ds_blend,
                    &[blend_ds_alpha],
                    &dyn_gfx,
                    pl_3d,
                    rp_pass2,
                )?;

                // mode 2: blend-off replace -> passes where (dst & 0x3F) != poly_id, writes 0x80 | poly_id.
                let st_replace = vk::StencilOpState {
                    fail_op: vk::StencilOp::KEEP,
                    pass_op: vk::StencilOp::REPLACE,
                    depth_fail_op: vk::StencilOp::KEEP,
                    compare_op: vk::CompareOp::NOT_EQUAL,
                    compare_mask: 0x3F,
                    write_mask: 0xBF,
                    reference: 0,
                };
                let ds_replace = vk::PipelineDepthStencilStateCreateInfo::default()
                    .depth_test_enable(true)
                    .depth_write_enable(depth_write == 1)
                    .depth_compare_op(cmp)
                    .stencil_test_enable(true)
                    .front(st_replace)
                    .back(st_replace);
                slot[2] = make_gfx(
                    m_poly_v,
                    m_poly_f,
                    &poly_vi,
                    topo,
                    &ds_replace,
                    &[blend_off_rgba],
                    &dyn_gfx,
                    pl_3d,
                    rp_pass2,
                )?;
            }
        }
    }

    // 5. Post-3D Edge Marking + Fog pipeline.
    let ds_none = vk::PipelineDepthStencilStateCreateInfo::default();
    let pipe_post3d = make_gfx(
        m_post_v,
        m_post_f,
        &empty_vi,
        vk::PrimitiveTopology::TRIANGLE_LIST,
        &ds_none,
        &[blend_off_rgba],
        &dyn_post,
        pl_post3d,
        rp_post3d,
    )?;

    // 6. Compute pipelines (`composite2d.comp` and `present.comp`).
    let make_comp = |module: vk::ShaderModule,
                     layout: vk::PipelineLayout|
     -> Result<vk::Pipeline, Error> {
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(module)
            .name(entry);
        let info = vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout);
        // SAFETY: Valid shader module and pipeline layout.
        let list =
            unsafe { device.create_compute_pipelines(vk::PipelineCache::null(), &[info], None) }
                .map_err(|(_, e)| vk_err("vkCreateComputePipelines", e))?;
        Ok(list[0])
    };
    let pipe_comp2d = make_comp(m_comp2d, pl_comp2d)?;
    let pipe_present = make_comp(m_present, pl_present)?;

    // Destroy temporary shader modules (pipelines keep compiled code internally).
    // SAFETY: All pipelines using these shader modules are already created.
    unsafe {
        for m in [m_clear_v, m_clear_f, m_poly_v, m_poly_f, m_post_v, m_post_f, m_comp2d, m_present]
        {
            device.destroy_shader_module(m, None);
        }
    }

    Ok(Pipelines {
        dsl_3d,
        dsl_post3d,
        dsl_comp2d,
        dsl_present,
        pl_3d,
        pl_post3d,
        pl_comp2d,
        pl_present,
        rp_pass1,
        rp_pass2,
        rp_post3d,
        pipe_clear,
        pipe_opaque_tri_less,
        pipe_opaque_tri_lequal,
        pipe_opaque_line_less,
        pipe_opaque_line_lequal,
        pipe_shadow_clear,
        pipe_shadow_mask_tri,
        pipe_shadow_mask_line,
        pipe_shadow_poly_tri,
        pipe_shadow_poly_line,
        pipe_trans,
        pipe_post3d,
        pipe_comp2d,
        pipe_present,
    })
}

fn create_rp_pass1(
    device: &ash::Device,
    depth_format: vk::Format,
) -> Result<vk::RenderPass, Error> {
    let attachments = [
        vk::AttachmentDescription {
            format: vk::Format::R8G8B8A8_UNORM,
            samples: vk::SampleCountFlags::TYPE_1,
            load_op: vk::AttachmentLoadOp::DONT_CARE,
            store_op: vk::AttachmentStoreOp::STORE,
            stencil_load_op: vk::AttachmentLoadOp::DONT_CARE,
            stencil_store_op: vk::AttachmentStoreOp::DONT_CARE,
            initial_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            final_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            ..Default::default()
        },
        vk::AttachmentDescription {
            format: vk::Format::R32_UINT,
            samples: vk::SampleCountFlags::TYPE_1,
            load_op: vk::AttachmentLoadOp::DONT_CARE,
            store_op: vk::AttachmentStoreOp::STORE,
            stencil_load_op: vk::AttachmentLoadOp::DONT_CARE,
            stencil_store_op: vk::AttachmentStoreOp::DONT_CARE,
            initial_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            final_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            ..Default::default()
        },
        vk::AttachmentDescription {
            format: depth_format,
            samples: vk::SampleCountFlags::TYPE_1,
            load_op: vk::AttachmentLoadOp::DONT_CARE,
            store_op: vk::AttachmentStoreOp::STORE,
            stencil_load_op: vk::AttachmentLoadOp::DONT_CARE,
            stencil_store_op: vk::AttachmentStoreOp::STORE,
            initial_layout: vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
            final_layout: vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
            ..Default::default()
        },
    ];
    let color_refs = [
        vk::AttachmentReference {
            attachment: 0,
            layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        },
        vk::AttachmentReference {
            attachment: 1,
            layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        },
    ];
    let ds_ref = vk::AttachmentReference {
        attachment: 2,
        layout: vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
    };
    let subpass = [vk::SubpassDescription::default()
        .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
        .color_attachments(&color_refs)
        .depth_stencil_attachment(&ds_ref)];
    // SAFETY: Valid render pass description.
    unsafe {
        device.create_render_pass(
            &vk::RenderPassCreateInfo::default().attachments(&attachments).subpasses(&subpass),
            None,
        )
    }
    .map_err(|e| vk_err("rp_pass1", e))
}

fn create_rp_pass2(
    device: &ash::Device,
    depth_format: vk::Format,
) -> Result<vk::RenderPass, Error> {
    let attachments = [
        vk::AttachmentDescription {
            format: vk::Format::R8G8B8A8_UNORM,
            samples: vk::SampleCountFlags::TYPE_1,
            load_op: vk::AttachmentLoadOp::LOAD,
            store_op: vk::AttachmentStoreOp::STORE,
            stencil_load_op: vk::AttachmentLoadOp::DONT_CARE,
            stencil_store_op: vk::AttachmentStoreOp::DONT_CARE,
            initial_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            final_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            ..Default::default()
        },
        vk::AttachmentDescription {
            format: depth_format,
            samples: vk::SampleCountFlags::TYPE_1,
            load_op: vk::AttachmentLoadOp::LOAD,
            store_op: vk::AttachmentStoreOp::STORE,
            stencil_load_op: vk::AttachmentLoadOp::LOAD,
            stencil_store_op: vk::AttachmentStoreOp::STORE,
            initial_layout: vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
            final_layout: vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
            ..Default::default()
        },
    ];
    let color_refs = [vk::AttachmentReference {
        attachment: 0,
        layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
    }];
    let ds_ref = vk::AttachmentReference {
        attachment: 1,
        layout: vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
    };
    let subpass = [vk::SubpassDescription::default()
        .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
        .color_attachments(&color_refs)
        .depth_stencil_attachment(&ds_ref)];
    // SAFETY: Valid render pass description.
    unsafe {
        device.create_render_pass(
            &vk::RenderPassCreateInfo::default().attachments(&attachments).subpasses(&subpass),
            None,
        )
    }
    .map_err(|e| vk_err("rp_pass2", e))
}

fn create_rp_post3d(device: &ash::Device) -> Result<vk::RenderPass, Error> {
    let attachments = [vk::AttachmentDescription {
        format: vk::Format::R8G8B8A8_UNORM,
        samples: vk::SampleCountFlags::TYPE_1,
        load_op: vk::AttachmentLoadOp::DONT_CARE,
        store_op: vk::AttachmentStoreOp::STORE,
        stencil_load_op: vk::AttachmentLoadOp::DONT_CARE,
        stencil_store_op: vk::AttachmentStoreOp::DONT_CARE,
        initial_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        final_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        ..Default::default()
    }];
    let color_refs = [vk::AttachmentReference {
        attachment: 0,
        layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
    }];
    let subpass = [vk::SubpassDescription::default()
        .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
        .color_attachments(&color_refs)];
    // SAFETY: Valid render pass description.
    unsafe {
        device.create_render_pass(
            &vk::RenderPassCreateInfo::default().attachments(&attachments).subpasses(&subpass),
            None,
        )
    }
    .map_err(|e| vk_err("rp_post3d", e))
}
