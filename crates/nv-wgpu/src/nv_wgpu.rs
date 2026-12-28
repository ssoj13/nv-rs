//! Zero-copy CUDA <-> `wgpu` 30 external memory and timeline semaphore interop.
//!
//! Why: Bridges `wgpu` rendering/compute pipelines (Vulkan on Windows & Linux,
//! DX12 on Windows) with CUDA (`cuda-core` + `nv-cuda-ext`) so GPU buffers and
//! textures can be produced and consumed in device-local VRAM with zero host
//! copies and strict GPU-side timeline synchronization.
//!
//! Architecture:
//! - [`device`] / [`InteropContext`]: Detects the `wgpu` backend (`Vulkan` or
//!   Windows `Dx12`), checks required external-memory / timeline-semaphore
//!   extensions without silent downgrades, opens interop-ready Vulkan devices via
//!   `wgpu_hal::vulkan::Adapter::open_with_callback`, matches physical GPUs by
//!   UUID/LUID against CUDA, and composes cleanly with `gpu_info::SharedGpu`.
//! - [`buffer`]: Zero-copy [`SharedBuffer`] (`wgpu::Buffer` <-> `cuda_core::RawDeviceBuffer`).
//! - [`texture`]: Zero-copy [`SharedTexture`] (`wgpu::Texture` <-> `nv_cuda_ext::MipmappedArray`),
//!   exposing [`nv_cuda_ext::SurfaceObject`] and [`nv_cuda_ext::TextureObject`] views.
//! - [`sync`]: GPU-side timeline [`InteropSemaphore`] (Vulkan timeline semaphore
//!   & DX12 shared `ID3D12Fence`).
//! - [`format`](mod@format): Explicit `wgpu::TextureFormat` <-> CUDA/Vulkan/DXGI mapping table
//!   and 256-byte (`COPY_BYTES_PER_ROW_ALIGNMENT`) staging layout helpers.
//!
//! Raw Vulkan work (ownership/layout barriers, [`InteropContext::submit_vulkan_commands`],
//! [`InteropContext::submit_vulkan_commands_async`]) is recorded into `wgpu` command encoders and
//! submitted with `wgpu::Queue::submit`, never with a raw `vkQueueSubmit`, so it is safe next to
//! other threads' `wgpu` submits and presents and is ordered after `wgpu`'s pending buffer/texture
//! writes.
//!
//! Uses `cuda-core`, `nv-cuda-ext`, `gpu-info-rs`, `wgpu`, `ash`, and OS handle APIs
//! (`Win32` NT handles on Windows, `OPAQUE_FD` on Unix).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ash::vk::Handle as _;
use cuda_core::Context;
use wgpu::hal::api::Vulkan;

pub mod buffer;
pub mod device;
pub mod error;
pub mod format;
pub mod frame_ring;
mod platform;
pub mod sync;
pub mod texture;

pub use buffer::{SharedBuffer, SharedBufferDescriptor, validate_buffer_descriptor};
#[cfg(windows)]
pub use device::wgpu_dx12_luid;
pub use device::{
    GpuIdentity, InteropBackend, create_vulkan_instance_with_extensions, detect_backend,
    find_matching_cuda_device, open_vulkan_device_with_interop,
    open_vulkan_device_with_interop_extensions, pair_shared_gpu, required_vulkan_extensions,
    verify_device_interop_support, verify_matching_cuda_device, wgpu_gpu_identity,
    wgpu_vulkan_uuid,
};
pub use error::{Error, Result};
pub use format::{
    COPY_BYTES_PER_ROW_ALIGNMENT, FormatMapping, SUPPORTED_FORMATS, align_up_u32, align_up_u64,
    aligned_row_pitch, aligned_staging_bytes, build_cuda_array_desc, format_mapping,
    validate_copy_layout,
};
pub use frame_ring::{
    CudaWriteSlot, FrameRingDescriptor, FrameRingLayout, FrameTicket, MAX_RING_DEPTH,
    MIN_RING_DEPTH, SharedFrameRing, validate_frame_ring_descriptor,
};
pub use sync::InteropSemaphore;
pub use texture::{
    SharedTexture, SharedTextureDescriptor, validate_texture_descriptor, vk_image_view_raw,
};

/// Longest [`InteropContext::submit_vulkan_commands`] waits for its submission. Windows resets a
/// GPU that does not respond for 2 s (TDR), so a submission still running after this is hung.
pub const VULKAN_SUBMIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Vulkan image layout transitions recorded via [`InteropContext::vk_image_barrier`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VkImageTransition {
    /// `TRANSFER_DST_OPTIMAL` -> `SHADER_READ_ONLY_OPTIMAL` (compute shader read).
    TransferDstToShaderRead,
    /// `SHADER_READ_ONLY_OPTIMAL` -> `TRANSFER_DST_OPTIMAL` (restore for `wgpu` copy).
    ShaderReadToTransferDst,
    /// `UNDEFINED` -> `GENERAL` (compute storage read/write).
    UndefinedToGeneral,
    /// `GENERAL` -> `SHADER_READ_ONLY_OPTIMAL` (fragment shader sample).
    GeneralToShaderRead,
}

/// Raw Vulkan handles extracted from an [`InteropContext`] for external native
/// SDKs (such as NVIDIA NGX).
#[derive(Debug, Clone, Copy)]
pub struct RawVulkanHandles {
    /// Raw `VkInstance` handle.
    pub instance: *mut c_void,
    /// Raw `VkPhysicalDevice` handle.
    pub physical_device: *mut c_void,
    /// Raw `VkDevice` handle.
    pub device: *mut c_void,
    /// Raw `PFN_vkGetInstanceProcAddr` function pointer.
    pub get_instance_proc_addr: *const c_void,
    /// Raw `PFN_vkGetDeviceProcAddr` function pointer.
    pub get_device_proc_addr: *const c_void,
    /// Raw `VkQueue` handle of `wgpu`'s queue (the only queue `wgpu-hal` creates). A raw
    /// `vkQueueSubmit` on it races `wgpu::Queue::submit` on other threads; submit through
    /// [`InteropContext::submit_vulkan_commands`] or
    /// [`InteropContext::submit_vulkan_commands_async`] instead.
    pub queue: *mut c_void,
    /// Vulkan queue family index of `queue`.
    pub queue_family_index: u32,
}

/// Paired `wgpu::Device` + `wgpu::Queue` + matching `cuda_core::Context` verified
/// for zero-copy external memory and timeline semaphore interop.
#[derive(Clone)]
pub struct InteropContext {
    backend: InteropBackend,
    device: wgpu::Device,
    queue: wgpu::Queue,
    cuda_ctx: Arc<Context>,
    /// `ash` function table of the Vulkan device, for recording raw commands (`None` on DX12).
    vk_device: Option<ash::Device>,
    /// Flipped to `true` by `wgpu::Device::set_device_lost_callback` or a caught `DeviceLost` poll.
    device_lost: Arc<AtomicBool>,
    /// Human-readable loss reason recorded by `set_device_lost_callback`.
    device_lost_msg: Arc<Mutex<Option<String>>>,
}

/// Registers a device-lost callback on `device` returning the shared atomic flag and message slot.
fn install_device_lost_tracker(
    device: &wgpu::Device,
) -> (Arc<AtomicBool>, Arc<Mutex<Option<String>>>) {
    let flag = Arc::new(AtomicBool::new(false));
    let msg_slot = Arc::new(Mutex::new(None));
    let flag_cb = Arc::clone(&flag);
    let msg_cb = Arc::clone(&msg_slot);
    device.set_device_lost_callback(move |reason, message| {
        flag_cb.store(true, Ordering::Release);
        let detail = if message.is_empty() {
            format!("{reason:?}")
        } else {
            format!("{reason:?}: {message}")
        };
        if let Ok(mut guard) = msg_cb.lock() {
            *guard = Some(detail.clone());
        }
        eprintln!("nv-wgpu: wgpu device lost ({detail})");
    });
    (flag, msg_slot)
}

impl std::fmt::Debug for InteropContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InteropContext")
            .field("backend", &self.backend)
            .field("cuda_ordinal", &self.cuda_ctx.ordinal())
            .finish_non_exhaustive()
    }
}

/// The `ash` function table of `device` on Vulkan, `None` on other backends.
fn vulkan_device_fns(
    backend: InteropBackend,
    device: &wgpu::Device,
) -> Result<Option<ash::Device>> {
    if backend != InteropBackend::Vulkan {
        return Ok(None);
    }
    // SAFETY: Read-only inspection of the Vulkan HAL device; the cloned `ash::Device` is a
    // function table used only while `device` (held by the same `InteropContext`) is alive.
    let hal_dev = unsafe { device.as_hal::<Vulkan>() }.ok_or_else(|| Error::BackendMismatch {
        expected: "Vulkan",
        found: device.adapter_info().backend,
    })?;
    Ok(Some(hal_dev.raw_device().clone()))
}

impl InteropContext {
    /// Wraps an existing `wgpu` adapter/device/queue after verifying external
    /// memory/semaphore support and matching it to a CUDA context by UUID/LUID.
    pub fn from_wgpu(
        adapter: &wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
    ) -> Result<Self> {
        let backend = verify_device_interop_support(&device)?;
        let cuda_ctx = find_matching_cuda_device(adapter, &device)?;
        let vk_device = vulkan_device_fns(backend, &device)?;
        let (device_lost, device_lost_msg) = install_device_lost_tracker(&device);
        Ok(Self {
            backend,
            device,
            queue,
            cuda_ctx,
            vk_device,
            device_lost,
            device_lost_msg,
        })
    }

    /// Wraps an existing `wgpu` adapter/device/queue with a caller-supplied
    /// CUDA [`Context`], verifying both interop support and physical GPU match.
    pub fn from_wgpu_with_cuda(
        adapter: &wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
        cuda_ctx: Arc<Context>,
    ) -> Result<Self> {
        let backend = verify_device_interop_support(&device)?;
        verify_matching_cuda_device(adapter, &device, &cuda_ctx)?;
        let vk_device = vulkan_device_fns(backend, &device)?;
        let (device_lost, device_lost_msg) = install_device_lost_tracker(&device);
        Ok(Self {
            backend,
            device,
            queue,
            cuda_ctx,
            vk_device,
            device_lost,
            device_lost_msg,
        })
    }

    /// Opens a Vulkan `wgpu::Device` from `adapter` with all required external
    /// interop extensions enabled, then pairs it with the matching CUDA device.
    pub fn open_vulkan(
        adapter: &wgpu::Adapter,
        features: wgpu::Features,
        limits: &wgpu::Limits,
        label: Option<&str>,
    ) -> Result<Self> {
        Self::open_vulkan_with_extensions(adapter, features, limits, label, &[])
    }

    /// Opens a Vulkan `wgpu::Device` from `adapter` with all required external
    /// interop extensions plus `extra_device_exts` enabled, then pairs it with
    /// the matching CUDA device.
    pub fn open_vulkan_with_extensions(
        adapter: &wgpu::Adapter,
        features: wgpu::Features,
        limits: &wgpu::Limits,
        label: Option<&str>,
        extra_device_exts: &[&str],
    ) -> Result<Self> {
        let (device, queue) = open_vulkan_device_with_interop_extensions(
            adapter,
            features,
            limits,
            label,
            extra_device_exts,
        )?;
        Self::from_wgpu(adapter, device, queue)
    }

    /// Wraps `gpu_info::SharedGpu` after verifying interop support and pairing
    /// its physical GPU with the matching CUDA [`Context`].
    ///
    /// Returns [`Error::Unsupported`] without downgrading if `shared.device` was
    /// opened without external-interop extensions (e.g. Vulkan without video
    /// decode on an adapter lacking external semaphore win32/fd); callers can
    /// open an interop-ready device from `&shared.adapter` via [`Self::open_vulkan`].
    pub fn from_shared_gpu(shared: &gpu_info::SharedGpu) -> Result<Self> {
        let (backend, cuda_ctx) = pair_shared_gpu(shared)?;
        let vk_device = vulkan_device_fns(backend, &shared.device)?;
        let (device_lost, device_lost_msg) = install_device_lost_tracker(&shared.device);
        Ok(Self {
            backend,
            device: shared.device.clone(),
            queue: shared.queue.clone(),
            cuda_ctx,
            vk_device,
            device_lost,
            device_lost_msg,
        })
    }

    /// Returns `true` once the paired `wgpu::Device` has been reported lost (e.g. Windows TDR /
    /// `VK_ERROR_DEVICE_LOST`). Callers should stop issuing new `device.poll` or GPU work.
    pub fn is_device_lost(&self) -> bool {
        self.device_lost.load(Ordering::Acquire)
    }

    /// Returns the human-readable reason recorded when the `wgpu::Device` was lost, if any.
    pub fn device_lost_message(&self) -> Option<String> {
        self.device_lost_msg.lock().ok().and_then(|g| g.clone())
    }

    /// Bounded, panic-free wait for a `wgpu` queue submission (`None` waits for the latest one).
    ///
    /// Unlike raw `wgpu::Device::poll`, this checks [`Self::is_device_lost`] first and converts
    /// `wgpu`'s `DeviceLost` fatal poll panic into `Err(Error::Vulkan { code: ERROR_DEVICE_LOST })`
    /// while latching [`Self::is_device_lost`] to `true`.
    pub fn wait_submission(
        &self,
        index: Option<wgpu::SubmissionIndex>,
        timeout: Duration,
        what: &'static str,
    ) -> Result<()> {
        if self.is_device_lost() {
            return Err(Error::Vulkan {
                call: what,
                code: ash::vk::Result::ERROR_DEVICE_LOST,
            });
        }
        let res = platform::wait_submission_with_timeout(&self.device, index, timeout, what);
        if matches!(
            res,
            Err(Error::Vulkan {
                code: ash::vk::Result::ERROR_DEVICE_LOST,
                ..
            })
        ) {
            self.device_lost.store(true, Ordering::Release);
        }
        res
    }

    /// Returns the verified graphics interop backend (`Vulkan` or Windows `Dx12`).
    pub fn backend(&self) -> InteropBackend {
        self.backend
    }

    /// Returns the paired `wgpu::Device`.
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// Returns the paired `wgpu::Queue`.
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// Returns the matched `cuda_core::Context`.
    pub fn cuda_context(&self) -> &Arc<Context> {
        &self.cuda_ctx
    }

    /// Re-verifies that the wrapped `wgpu::Device` still exposes interop support.
    pub fn verify(&self) -> Result<InteropBackend> {
        verify_device_interop_support(&self.device)
    }

    /// Creates a shared timeline [`InteropSemaphore`] initialized to `initial_value`.
    pub fn create_semaphore(&self, initial_value: u64) -> Result<InteropSemaphore> {
        InteropSemaphore::new(&self.device, &self.cuda_ctx, initial_value)
    }

    /// Creates a zero-copy [`SharedBuffer`] shared between `wgpu` and CUDA.
    pub fn create_buffer(&self, desc: &SharedBufferDescriptor<'_>) -> Result<SharedBuffer> {
        SharedBuffer::create(&self.device, &self.cuda_ctx, desc)
    }

    /// Creates a zero-copy [`SharedTexture`] shared between `wgpu` and CUDA.
    pub fn create_texture(&self, desc: &SharedTextureDescriptor<'_>) -> Result<SharedTexture> {
        SharedTexture::create(&self.device, &self.queue, &self.cuda_ctx, desc)
    }

    /// Flushes optional staged wait/signal semaphore operations on `wgpu`'s queue
    /// via `wgpu::Queue::submit(empty)` (thread-safe with other `wgpu::Queue::submit` callers).
    pub fn flush_wgpu_wait_signal(
        &self,
        wait: Option<(&InteropSemaphore, u64)>,
        signal: Option<(&InteropSemaphore, u64)>,
    ) -> Result<()> {
        platform::flush_wgpu_wait_signal(&self.queue, wait, signal)
    }

    /// Extracts raw Vulkan handles (`VkInstance`, `VkPhysicalDevice`, `VkDevice`,
    /// `VkQueue`, queue family index, and `vkGet*ProcAddr`) when backed by Vulkan,
    /// or returns `None` on DX12.
    pub fn raw_vulkan_handles(&self) -> Option<RawVulkanHandles> {
        if self.backend != InteropBackend::Vulkan {
            return None;
        }
        // SAFETY: Read-only HAL inspection of Vulkan device and queue handles.
        let hal_dev = unsafe { self.device.as_hal::<Vulkan>() }?;
        let shared_inst = hal_dev.shared_instance();
        let raw_inst = shared_inst.raw_instance();
        // SAFETY: Read-only HAL inspection of `wgpu`'s Vulkan queue handle.
        let raw_queue = unsafe { self.queue.as_hal::<Vulkan>() }?.as_raw();
        Some(RawVulkanHandles {
            instance: raw_inst.handle().as_raw() as usize as *mut c_void,
            physical_device: hal_dev.raw_physical_device().as_raw() as usize as *mut c_void,
            device: hal_dev.raw_device().handle().as_raw() as usize as *mut c_void,
            get_instance_proc_addr: shared_inst.entry().static_fn().get_instance_proc_addr
                as *const c_void,
            get_device_proc_addr: raw_inst.fp_v1_0().get_device_proc_addr as *const c_void,
            queue: raw_queue.as_raw() as usize as *mut c_void,
            queue_family_index: hal_dev.queue_family_index(),
        })
    }

    /// Lets `f` record commands into the primary `VkCommandBuffer` of a fresh `wgpu` command
    /// encoder (`*mut c_void` = `VkCommandBuffer`; `f` must not end or free it), submits it with
    /// `wgpu::Queue::submit`, and returns `(value, submission_index)` without blocking on host
    /// completion.
    ///
    /// Unlike [`Self::submit_vulkan_commands`], the submitted commands remain in flight when this
    /// returns `Ok`: any raw Vulkan or external native resource referenced by commands recorded
    /// inside `f` (that is not lifetime-tracked by `wgpu`'s encoder) must stay alive and valid
    /// until `submission_index` completes (e.g. via [`Self::wait_submission`] or
    /// `wgpu::Device::poll`), or until the device is idle.
    ///
    /// The submission is ordered after `wgpu`'s pending `write_buffer` / `write_texture` uploads
    /// and is safe next to other threads' `wgpu` submits and presents. `f` runs without any
    /// `nv-wgpu` lock held, so it may call other `nv-wgpu` functions (they submit separately,
    /// before this one). Nothing is submitted when `f` fails.
    pub fn submit_vulkan_commands_async<F, R>(&self, f: F) -> Result<(R, wgpu::SubmissionIndex)>
    where
        F: FnOnce(*mut c_void) -> Result<R>,
    {
        if self.backend != InteropBackend::Vulkan {
            return Err(Error::BackendMismatch {
                expected: "Vulkan",
                found: self.device.adapter_info().backend,
            });
        }
        if self.is_device_lost() {
            return Err(Error::Vulkan {
                call: "submit_vulkan_commands_async",
                code: ash::vk::Result::ERROR_DEVICE_LOST,
            });
        }
        platform::submit_vulkan_raw(&self.device, &self.queue, None, None, |cmd| {
            f(cmd.as_raw() as usize as *mut c_void)
        })
    }

    /// Lets `f` record commands into the primary `VkCommandBuffer` of a fresh `wgpu` command
    /// encoder (`*mut c_void` = `VkCommandBuffer`; `f` must not end or free it), submits it with
    /// `wgpu::Queue::submit`, and blocks until that submission completes, so every resource the
    /// commands reference may be dropped once this returns `Ok`.
    ///
    /// The wait is bounded by [`VULKAN_SUBMIT_TIMEOUT`]: a submission still running then (a hung
    /// GPU or a TDR) returns [`Error::Timeout`] instead of blocking the caller forever. After a
    /// timeout the submission may still execute, so the GPU must be treated as lost: raw Vulkan
    /// objects the commands reference must not be destroyed or reused until the device is idle.
    ///
    /// The submission is ordered after `wgpu`'s pending `write_buffer` / `write_texture` uploads
    /// and is safe next to other threads' `wgpu` submits and presents. `f` runs without any
    /// `nv-wgpu` lock held, so it may call other `nv-wgpu` functions (they submit separately,
    /// before this one). Nothing is submitted when `f` fails.
    pub fn submit_vulkan_commands<F, R>(&self, f: F) -> Result<R>
    where
        F: FnOnce(*mut c_void) -> Result<R>,
    {
        let (value, index) = self.submit_vulkan_commands_async(f)?;
        self.wait_submission(
            Some(index),
            VULKAN_SUBMIT_TIMEOUT,
            "submit_vulkan_commands (VULKAN_SUBMIT_TIMEOUT)",
        )?;
        Ok(value)
    }

    /// Records a `vkCmdPipelineBarrier` image layout transition into `cmd_buffer`
    /// (`*mut c_void` = `VkCommandBuffer`) for every mip level and array layer of `image`
    /// (`*mut c_void` = `VkImage`).
    ///
    /// `wgpu`'s resource tracker is not told about the new layout: when `image` is a
    /// [`SharedTexture`] that `wgpu` also uses, pair transitions so the image is back in the
    /// layout `wgpu` tracks before `wgpu` uses it again.
    ///
    /// # Safety
    ///
    /// `cmd_buffer` must be a valid recording `VkCommandBuffer` from
    /// [`Self::submit_vulkan_commands`] or [`Self::submit_vulkan_commands_async`], and `image`
    /// must be a live `VkImage` on `self.device` that outlives execution of `cmd_buffer`.
    pub unsafe fn vk_image_barrier(
        &self,
        cmd_buffer: *mut c_void,
        image: *mut c_void,
        transition: VkImageTransition,
    ) -> Result<()> {
        let vk_device = self
            .vk_device
            .as_ref()
            .ok_or_else(|| Error::BackendMismatch {
                expected: "Vulkan",
                found: self.device.adapter_info().backend,
            })?;
        let cmd = ash::vk::CommandBuffer::from_raw(cmd_buffer as usize as u64);
        let img = ash::vk::Image::from_raw(image as usize as u64);
        let (src_stage, dst_stage, src_access, dst_access, old_layout, new_layout) =
            match transition {
                VkImageTransition::TransferDstToShaderRead => (
                    ash::vk::PipelineStageFlags::TRANSFER,
                    ash::vk::PipelineStageFlags::COMPUTE_SHADER,
                    ash::vk::AccessFlags::TRANSFER_WRITE,
                    ash::vk::AccessFlags::SHADER_READ,
                    ash::vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    ash::vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                ),
                VkImageTransition::ShaderReadToTransferDst => (
                    ash::vk::PipelineStageFlags::COMPUTE_SHADER,
                    ash::vk::PipelineStageFlags::TRANSFER,
                    ash::vk::AccessFlags::SHADER_READ,
                    ash::vk::AccessFlags::TRANSFER_WRITE,
                    ash::vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    ash::vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                ),
                VkImageTransition::UndefinedToGeneral => (
                    ash::vk::PipelineStageFlags::TOP_OF_PIPE,
                    ash::vk::PipelineStageFlags::COMPUTE_SHADER,
                    ash::vk::AccessFlags::empty(),
                    ash::vk::AccessFlags::SHADER_WRITE | ash::vk::AccessFlags::SHADER_READ,
                    ash::vk::ImageLayout::UNDEFINED,
                    ash::vk::ImageLayout::GENERAL,
                ),
                VkImageTransition::GeneralToShaderRead => (
                    ash::vk::PipelineStageFlags::COMPUTE_SHADER,
                    ash::vk::PipelineStageFlags::FRAGMENT_SHADER,
                    ash::vk::AccessFlags::SHADER_WRITE,
                    ash::vk::AccessFlags::SHADER_READ,
                    ash::vk::ImageLayout::GENERAL,
                    ash::vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                ),
            };
        let barrier = ash::vk::ImageMemoryBarrier::default()
            .src_access_mask(src_access)
            .dst_access_mask(dst_access)
            .old_layout(old_layout)
            .new_layout(new_layout)
            .src_queue_family_index(ash::vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(ash::vk::QUEUE_FAMILY_IGNORED)
            .image(img)
            .subresource_range(platform::full_color_subresource_range());
        // SAFETY: Caller guarantees `cmd` is a valid recording `VkCommandBuffer` and `img` is live.
        unsafe {
            vk_device.cmd_pipeline_barrier(
                cmd,
                src_stage,
                dst_stage,
                ash::vk::DependencyFlags::empty(),
                &[],
                &[],
                core::slice::from_ref(&barrier),
            );
        }
        Ok(())
    }
}
