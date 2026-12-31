//! Zero-copy Vulkan-to-OpenGL shared buffer ring on Unix (`VK_KHR_external_memory_fd` and
//! `VK_KHR_external_semaphore_fd`), matching `forge-app`'s `Screen::share` protocol.
#![allow(unsafe_code)]

#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
#[cfg(unix)]
use std::sync::Arc;

#[cfg(unix)]
use ash::vk;

#[cfg(unix)]
use crate::Error;
#[cfg(unix)]
use crate::vulkan::VkDeviceInner;

/// One externally exported GPU buffer handed to a front end (e.g. `forge_app::screen::SharedBuffer`).
#[cfg(unix)]
#[derive(Debug)]
pub struct ExportedBuffer {
    /// Unique buffer ID referenced by [`SharedFrame::id`].
    pub id: u32,
    /// Exported `VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT` memory FD.
    pub memory: OwnedFd,
    /// Allocation size in bytes.
    pub allocation: u64,
    /// Usable buffer size in bytes.
    pub size: u64,
    /// Whether this memory is a dedicated allocation for this buffer.
    pub dedicated: bool,
    /// Exported binary semaphore FD signaled by Vulkan when the picture is ready.
    pub ready: OwnedFd,
    /// Exported binary semaphore FD signaled by the front end when it is done reading.
    pub released: OwnedFd,
}

/// Result of presenting a frame into a zero-copy shared buffer.
#[cfg(unix)]
#[derive(Debug)]
pub struct SharedFrame {
    /// Non-empty when a new set of shared buffers was allocated (e.g. on first use or resize).
    pub new_buffers: Vec<ExportedBuffer>,
    /// ID of the buffer holding the new picture.
    pub id: u32,
    /// Dimensions `(width, height)` in pixels.
    pub size: (u32, u32),
    /// Byte offset of row 0 in the buffer (always `0`).
    pub offset: u64,
    /// Row stride in bytes (`width * 4`).
    pub stride: u32,
}

/// A linear RGBA8 picture exported as a Linux DRM PRIME DMA-BUF (`DRM_FORMAT_ABGR8888`,
/// `DRM_FORMAT_MOD_LINEAR`) for zero-copy hardware encoding.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmabufFrame {
    /// Monotonic non-zero ring slot identifier used with `Screen::dmabuf_push` / `dmabuf_wait`.
    pub id: u64,
    /// Borrowed Linux DMA-BUF file descriptor owned by the renderer until resized or dropped.
    pub fd: RawFd,
    /// Dimensions `(width, height)` in pixels.
    pub size: (u32, u32),
    /// Byte offset of row 0 in the DMA-BUF (always `0`).
    pub offset: u64,
    /// Row stride in bytes (4 bytes per pixel, aligned to 256 bytes).
    pub stride: u32,
}

#[cfg(unix)]
const DMABUF_RING_SLOTS: usize = 3;

#[cfg(unix)]
struct DmabufSlot {
    id: u64,
    dev: Arc<VkDeviceInner>,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    fd: OwnedFd,
}

#[cfg(unix)]
impl Drop for DmabufSlot {
    fn drop(&mut self) {
        // SAFETY: Caller waits for GPU idle before dropping or replacing the DMA-BUF slot.
        unsafe {
            self.dev.device.destroy_buffer(self.buffer, None);
            self.dev.device.free_memory(self.memory, None);
        }
    }
}

/// Persistent 3-slot linear DMA-BUF ring for pipelined zero-copy headless streaming.
#[cfg(unix)]
pub(crate) struct DmabufTarget {
    dev: Arc<VkDeviceInner>,
    slots: Vec<DmabufSlot>,
    capacity: u64,
    next_id: u64,
    cursor: usize,
}

#[cfg(unix)]
impl DmabufTarget {
    pub(crate) fn new(dev: Arc<VkDeviceInner>) -> Self {
        Self { dev, slots: Vec::new(), capacity: 0, next_id: 1, cursor: 0 }
    }

    pub(crate) fn needs_realloc(&self, needed_bytes: u64) -> bool {
        self.slots.len() < DMABUF_RING_SLOTS || self.capacity < needed_bytes
    }

    pub(crate) fn ensure_ring(&mut self, needed_bytes: u64) -> Result<(), Error> {
        if !self.needs_realloc(needed_bytes) {
            return Ok(());
        }
        self.slots.clear();
        let alloc_cap = needed_bytes.max(1024 * 576 * 4);
        for _ in 0..DMABUF_RING_SLOTS {
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1).max(1);
            let slot = create_dmabuf_slot(&self.dev, id, alloc_cap)?;
            self.slots.push(slot);
        }
        self.capacity = alloc_cap;
        self.cursor = 0;
        Ok(())
    }

    pub(crate) fn next_slot_id(&self) -> u64 {
        self.slots[self.cursor].id
    }

    pub(crate) fn acquire_slot(&mut self) -> (u64, vk::Buffer, RawFd) {
        let idx = self.cursor;
        self.cursor = (self.cursor + 1) % self.slots.len();
        let slot = &self.slots[idx];
        (slot.id, slot.buffer, slot.fd.as_raw_fd())
    }

    pub(crate) fn clear(&mut self) {
        self.slots.clear();
        self.capacity = 0;
        self.cursor = 0;
    }
}

#[cfg(unix)]
fn create_dmabuf_slot(dev: &Arc<VkDeviceInner>, id: u64, size: u64) -> Result<DmabufSlot, Error> {
    if !dev.can_export_dmabuf() {
        return Err(Error {
            device_lost: false,
            message: "VK_EXT_external_memory_dma_buf not supported on this device".into(),
        });
    }
    let ext_mem = dev.external_memory_fd.as_ref().ok_or_else(|| Error {
        device_lost: false,
        message: "VK_KHR_external_memory_fd not supported on this device".into(),
    })?;
    let handle_type = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
    let mut ext_buf_info = vk::ExternalMemoryBufferCreateInfo::default().handle_types(handle_type);
    let buf_info = vk::BufferCreateInfo::default()
        .push_next(&mut ext_buf_info)
        .size(size)
        .usage(vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    // SAFETY: Valid device and create info.
    let buffer = unsafe { dev.device.create_buffer(&buf_info, None) }.map_err(|e| Error {
        device_lost: e == vk::Result::ERROR_DEVICE_LOST,
        message: format!("vkCreateBuffer(dmabuf): {e:?}"),
    })?;

    // SAFETY: Valid buffer.
    let reqs = unsafe { dev.device.get_buffer_memory_requirements(buffer) };
    let mem_type = dev
        .find_memory_type(reqs.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        .or_else(|_| {
            dev.find_memory_type(reqs.memory_type_bits, vk::MemoryPropertyFlags::empty())
        })?;

    let mut export_alloc = vk::ExportMemoryAllocateInfo::default().handle_types(handle_type);
    let mut dedicated_info = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
    let alloc_info = vk::MemoryAllocateInfo::default()
        .push_next(&mut export_alloc)
        .push_next(&mut dedicated_info)
        .allocation_size(reqs.size)
        .memory_type_index(mem_type);

    // SAFETY: Valid allocation info; dedicated allocation matches `buffer`.
    let memory = unsafe { dev.device.allocate_memory(&alloc_info, None) }.map_err(|e| {
        // SAFETY: `buffer` was just created and has not been bound or used.
        unsafe { dev.device.destroy_buffer(buffer, None) };
        Error {
            device_lost: e == vk::Result::ERROR_DEVICE_LOST,
            message: format!("vkAllocateMemory(dmabuf): {e:?}"),
        }
    })?;
    // SAFETY: Offset 0 matches `reqs`.
    unsafe { dev.device.bind_buffer_memory(buffer, memory, 0) }.map_err(|e| {
        // SAFETY: Clean up newly created unused buffer and memory on bind error.
        unsafe {
            dev.device.destroy_buffer(buffer, None);
            dev.device.free_memory(memory, None);
        }
        Error {
            device_lost: e == vk::Result::ERROR_DEVICE_LOST,
            message: format!("vkBindBufferMemory(dmabuf): {e:?}"),
        }
    })?;

    let get_fd = vk::MemoryGetFdInfoKHR::default().memory(memory).handle_type(handle_type);
    // SAFETY: `memory` was allocated with `DMA_BUF_EXT` export enabled.
    let raw_fd = unsafe { ext_mem.get_memory_fd(&get_fd) }.map_err(|e| {
        // SAFETY: Clean up newly created unused buffer and memory on export error.
        unsafe {
            dev.device.destroy_buffer(buffer, None);
            dev.device.free_memory(memory, None);
        }
        Error {
            device_lost: e == vk::Result::ERROR_DEVICE_LOST,
            message: format!("vkGetMemoryFdKHR(dmabuf): {e:?}"),
        }
    })?;
    // SAFETY: Vulkan returns a fresh owned file descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    Ok(DmabufSlot { id, dev: Arc::clone(dev), buffer, memory, fd })
}

#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotState {
    /// Never handed out yet: needs no `released` semaphore wait.
    Fresh,
    /// Handed out on the most recent call: front end is about to display it.
    Shown,
    /// Handed out one call earlier: front end will signal `released` as it switches to `Shown`.
    PendingRelease,
    /// Front end has already signaled `released`: safe to wait on `released` and reuse.
    Released,
}

#[cfg(unix)]
struct SharedSlot {
    dev: Arc<VkDeviceInner>,
    id: u32,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    ready: vk::Semaphore,
    released: vk::Semaphore,
    state: SlotState,
}

#[cfg(unix)]
impl Drop for SharedSlot {
    fn drop(&mut self) {
        // SAFETY: Retired slots are held until the front end has finished with them or device is idle.
        unsafe {
            self.dev.device.destroy_semaphore(self.ready, None);
            self.dev.device.destroy_semaphore(self.released, None);
            self.dev.device.destroy_buffer(self.buffer, None);
            self.dev.device.free_memory(self.memory, None);
        }
    }
}

/// Triple-buffered zero-copy shared output ring.
#[cfg(unix)]
pub(crate) struct SharingRing {
    dev: Arc<VkDeviceInner>,
    slots: Vec<SharedSlot>,
    capacity: u64,
    next_id: u32,
    retired: Vec<(Vec<SharedSlot>, u32)>,
}

/// Result of [`SharingRing::acquire_slot`].
#[cfg(unix)]
pub(crate) struct AcquiredSlot {
    pub new_buffers: Vec<ExportedBuffer>,
    pub slot_idx: usize,
    pub id: u32,
    pub buffer: vk::Buffer,
    pub wait_sem: Option<vk::Semaphore>,
    pub signal_sem: vk::Semaphore,
}

#[cfg(unix)]
impl SharingRing {
    pub(crate) fn new(dev: Arc<VkDeviceInner>) -> Self {
        Self { dev, slots: Vec::new(), capacity: 0, next_id: 1, retired: Vec::new() }
    }

    /// Ensures a 3-slot set of exported buffers of at least `needed_bytes` exists, returning
    /// any newly exported buffers and selecting the next writable slot.
    pub(crate) fn acquire_slot(&mut self, needed_bytes: u64) -> Result<AcquiredSlot, Error> {
        // Age retired sets and drop any that are safely past front-end use.
        for (_, ttl) in &mut self.retired {
            *ttl = ttl.saturating_sub(1);
        }
        self.retired.retain(|(_, ttl)| *ttl > 0);

        let mut new_buffers = Vec::new();
        if self.slots.is_empty() || needed_bytes > self.capacity {
            if !self.slots.is_empty() {
                let old = std::mem::take(&mut self.slots);
                self.retired.push((old, 2));
            }
            // Round up slightly to avoid reallocating on small gap adjustments.
            let alloc_cap = needed_bytes.max(1024 * 576 * 4);
            for _ in 0..3 {
                let id = self.next_id;
                self.next_id = self.next_id.wrapping_add(1).max(1);
                let (slot, exported) = create_exported_slot(&self.dev, id, alloc_cap)?;
                self.slots.push(slot);
                new_buffers.push(exported);
            }
            self.capacity = alloc_cap;
        }

        // Advance previous call's states: PendingRelease -> Released, Shown -> PendingRelease.
        for slot in &mut self.slots {
            match slot.state {
                SlotState::PendingRelease => slot.state = SlotState::Released,
                SlotState::Shown => slot.state = SlotState::PendingRelease,
                SlotState::Fresh | SlotState::Released => {}
            }
        }

        let idx = self
            .slots
            .iter()
            .position(|s| matches!(s.state, SlotState::Fresh | SlotState::Released))
            .ok_or_else(|| Error {
                device_lost: false,
                message: "no free shared buffer slot available".into(),
            })?;

        let slot = &self.slots[idx];
        let wait_sem = if slot.state == SlotState::Released { Some(slot.released) } else { None };
        Ok(AcquiredSlot {
            new_buffers,
            slot_idx: idx,
            id: slot.id,
            buffer: slot.buffer,
            wait_sem,
            signal_sem: slot.ready,
        })
    }

    pub(crate) fn mark_shown(&mut self, idx: usize) {
        if let Some(slot) = self.slots.get_mut(idx) {
            slot.state = SlotState::Shown;
        }
    }

    /// Drops all active shared slots (caller must wait for device idle first).
    pub(crate) fn clear(&mut self) {
        self.slots.clear();
        self.retired.clear();
        self.capacity = 0;
    }
}

#[cfg(unix)]
fn create_exported_slot(
    dev: &Arc<VkDeviceInner>,
    id: u32,
    size: u64,
) -> Result<(SharedSlot, ExportedBuffer), Error> {
    let ext_mem = dev.external_memory_fd.as_ref().ok_or_else(|| Error {
        device_lost: false,
        message: "VK_KHR_external_memory_fd not supported on this device".into(),
    })?;
    let ext_sem = dev.external_semaphore_fd.as_ref().ok_or_else(|| Error {
        device_lost: false,
        message: "VK_KHR_external_semaphore_fd not supported on this device".into(),
    })?;

    let mut ext_buf_info = vk::ExternalMemoryBufferCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
    let buf_info = vk::BufferCreateInfo::default()
        .push_next(&mut ext_buf_info)
        .size(size)
        .usage(vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    // SAFETY: Valid device and create info.
    let buffer = unsafe { dev.device.create_buffer(&buf_info, None) }.map_err(|e| Error {
        device_lost: e == vk::Result::ERROR_DEVICE_LOST,
        message: format!("vkCreateBuffer(shared): {e:?}"),
    })?;

    // SAFETY: Valid buffer.
    let reqs = unsafe { dev.device.get_buffer_memory_requirements(buffer) };
    let mem_type = dev
        .find_memory_type(reqs.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        .or_else(|_| {
            dev.find_memory_type(reqs.memory_type_bits, vk::MemoryPropertyFlags::empty())
        })?;

    let mut export_alloc = vk::ExportMemoryAllocateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
    let mut dedicated_info = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
    let alloc_info = vk::MemoryAllocateInfo::default()
        .push_next(&mut export_alloc)
        .push_next(&mut dedicated_info)
        .allocation_size(reqs.size)
        .memory_type_index(mem_type);

    // SAFETY: Valid allocation info; dedicated allocation matches `buffer`.
    let memory = unsafe { dev.device.allocate_memory(&alloc_info, None) }.map_err(|e| {
        // SAFETY: `buffer` was just created and has not been bound or used.
        unsafe { dev.device.destroy_buffer(buffer, None) };
        Error {
            device_lost: e == vk::Result::ERROR_DEVICE_LOST,
            message: format!("vkAllocateMemory(shared): {e:?}"),
        }
    })?;
    // SAFETY: Offset 0 matches `reqs`.
    unsafe { dev.device.bind_buffer_memory(buffer, memory, 0) }.map_err(|e| {
        // SAFETY: Clean up newly created unused buffer and memory on bind error.
        unsafe {
            dev.device.destroy_buffer(buffer, None);
            dev.device.free_memory(memory, None);
        }
        Error {
            device_lost: e == vk::Result::ERROR_DEVICE_LOST,
            message: format!("vkBindBufferMemory(shared): {e:?}"),
        }
    })?;

    let get_fd = vk::MemoryGetFdInfoKHR::default()
        .memory(memory)
        .handle_type(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
    // SAFETY: `memory` was allocated with `OPAQUE_FD` export enabled.
    let raw_mem_fd = unsafe { ext_mem.get_memory_fd(&get_fd) }.map_err(|e| {
        // SAFETY: Clean up newly created unused buffer and memory on export error.
        unsafe {
            dev.device.destroy_buffer(buffer, None);
            dev.device.free_memory(memory, None);
        }
        Error {
            device_lost: e == vk::Result::ERROR_DEVICE_LOST,
            message: format!("vkGetMemoryFdKHR: {e:?}"),
        }
    })?;
    // SAFETY: Vulkan returns a fresh owned file descriptor.
    let memory_fd = unsafe { OwnedFd::from_raw_fd(raw_mem_fd) };

    let create_export_sem = || -> Result<(vk::Semaphore, OwnedFd), Error> {
        let mut export_sem = vk::ExportSemaphoreCreateInfo::default()
            .handle_types(vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD);
        let sem_info = vk::SemaphoreCreateInfo::default().push_next(&mut export_sem);
        // SAFETY: Valid device and semaphore info.
        let sem = unsafe { dev.device.create_semaphore(&sem_info, None) }.map_err(|e| Error {
            device_lost: e == vk::Result::ERROR_DEVICE_LOST,
            message: format!("vkCreateSemaphore(shared): {e:?}"),
        })?;
        let fd_info = vk::SemaphoreGetFdInfoKHR::default()
            .semaphore(sem)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::OPAQUE_FD);
        // SAFETY: Semaphore was created with `OPAQUE_FD` export enabled.
        let raw_fd = unsafe { ext_sem.get_semaphore_fd(&fd_info) }.map_err(|e| {
            // SAFETY: Clean up newly created unused semaphore on export error.
            unsafe { dev.device.destroy_semaphore(sem, None) };
            Error {
                device_lost: e == vk::Result::ERROR_DEVICE_LOST,
                message: format!("vkGetSemaphoreFdKHR: {e:?}"),
            }
        })?;
        // SAFETY: Vulkan returns a fresh owned file descriptor.
        Ok((sem, unsafe { OwnedFd::from_raw_fd(raw_fd) }))
    };

    let (ready, ready_fd) = match create_export_sem() {
        Ok(v) => v,
        Err(e) => {
            // SAFETY: Clean up partially created buffer/memory on error.
            unsafe {
                dev.device.destroy_buffer(buffer, None);
                dev.device.free_memory(memory, None);
            }
            return Err(e);
        }
    };
    let (released, released_fd) = match create_export_sem() {
        Ok(v) => v,
        Err(e) => {
            // SAFETY: Clean up partially created resources on error.
            unsafe {
                dev.device.destroy_semaphore(ready, None);
                dev.device.destroy_buffer(buffer, None);
                dev.device.free_memory(memory, None);
            }
            return Err(e);
        }
    };

    let slot = SharedSlot {
        dev: Arc::clone(dev),
        id,
        buffer,
        memory,
        ready,
        released,
        state: SlotState::Fresh,
    };
    let exported = ExportedBuffer {
        id,
        memory: memory_fd,
        allocation: reqs.size,
        size,
        dedicated: true,
        ready: ready_fd,
        released: released_fd,
    };
    Ok((slot, exported))
}
