//! Pictures that Android and macOS show from where they are ([`forge_gpu_picture`]).

use std::sync::Arc;

use forge_gpu_picture::{Frame, Ring};

use crate::Error;
use crate::vulkan::{GpuBuffer, PresentParams, VkContext, VkDeviceInner};

/// The ring, and where a picture is made before it is copied there.
pub(crate) struct Pictures {
    ring: Ring,
    buffer: Option<GpuBuffer>,
    _device: Arc<VkDeviceInner>,
}

impl Pictures {
    pub(crate) fn new(device: &Arc<VkDeviceInner>) -> Option<Self> {
        Some(Self { ring: device.picture_ring()?, buffer: None, _device: Arc::clone(device) })
    }

    /// The picture, or `None` while all are shown or wait to be.
    pub(crate) fn present(
        &mut self,
        ctx: &mut VkContext,
        params: PresentParams,
        size: (u32, u32),
    ) -> Result<Option<Frame>, Error> {
        let error = |message| Error { device_lost: false, message };
        let Some(target) = self.ring.begin(size).map_err(error)? else { return Ok(None) };
        let buffer = ctx.picture_buffer(&mut self.buffer, size)?;
        ctx.present_to_picture(params, buffer, &self.ring, &target)?;
        self.ring.finish(target).map(Some).map_err(error)
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        self.ring.destroy();
    }
}
