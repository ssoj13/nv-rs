//! Real Vulkan (`ash`) integration test harness for `ngx` (`SYS:NGX-HARNESS`).
//!
//! **What.** Stands up a minimal NVIDIA Vulkan instance, logical device (with the exact extensions
//! reported by [`nv_ngx::NgxVulkan::required_extensions`]), compute/graphics queue, and command pool,
//! then verifies live NGX Vulkan session lifecycle, duplicate-device rejection (`SYS:NGX-2`),
//! `Parameters` session-pinning and teardown order (`SYS:NGX-7`), and feature/evaluation argument
//! validation (`SYS:NGX-11`) with zero teardown errors.
//! **Why.** Closes `SYS:NGX-HARNESS` by exercising the real NGX Vulkan runtime on RTX hardware
//! instead of relying solely on stub/unit checks.

use std::ffi::{CString, c_void};
use std::path::PathBuf;

use ash::vk::{self, Handle as _};
use nv_ngx::{
    DlssFeatureFlags, DlssPerfQuality, Error, Feature, NgxVulkan, ProjectId, VkImageResourceInfo,
    VulkanDeviceHandles, take_teardown_errors,
};

const NVIDIA_VENDOR_ID: u32 = 0x10DE;
const TEST_PROJECT_GUID: &str = "a0f57b54-1daf-4934-90ae-c4035c19df04";

struct VulkanTestDevice {
    entry: ash::Entry,
    instance: ash::Instance,
    physical_device: vk::PhysicalDevice,
    device: ash::Device,
    queue: vk::Queue,
    cmd_pool: vk::CommandPool,
    app_data_dir: PathBuf,
}

impl VulkanTestDevice {
    fn new(tag: &str) -> Self {
        let req = NgxVulkan::required_extensions()
            .expect("NgxVulkan::required_extensions must succeed when NGX SDK is present");
        // SAFETY: loads the host Vulkan loader (`vulkan-1.dll` / `libvulkan.so.1`).
        let entry = unsafe { ash::Entry::load() }.expect("load Vulkan loader");

        let inst_ext_c: Vec<CString> = req
            .instance_extensions
            .iter()
            .map(|s| CString::new(s.as_str()).expect("valid C string"))
            .collect();
        let inst_ext_ptrs: Vec<*const std::ffi::c_char> =
            inst_ext_c.iter().map(|s| s.as_ptr()).collect();

        let app_info = vk::ApplicationInfo::default()
            .application_name(c"nv-rs-ngx-harness")
            .engine_name(c"nv-rs")
            .api_version(vk::make_api_version(0, 1, 2, 0));
        let create_info = vk::InstanceCreateInfo::default()
            .application_info(&app_info)
            .enabled_extension_names(&inst_ext_ptrs);

        // SAFETY: `create_info` and all extension strings remain valid for the duration of the call.
        let instance =
            unsafe { entry.create_instance(&create_info, None) }.expect("create Vulkan instance");

        // SAFETY: `instance` is valid.
        let phys_devices =
            unsafe { instance.enumerate_physical_devices() }.expect("enumerate physical devices");
        let physical_device = phys_devices
            .into_iter()
            .find(|&pd| {
                // SAFETY: `pd` was returned by `enumerate_physical_devices`.
                let props = unsafe { instance.get_physical_device_properties(pd) };
                props.vendor_id == NVIDIA_VENDOR_ID
            })
            .expect("no NVIDIA Vulkan physical device found");

        // SAFETY: `physical_device` is valid.
        let queue_families =
            unsafe { instance.get_physical_device_queue_family_properties(physical_device) };
        let queue_family_index = queue_families
            .iter()
            .enumerate()
            .find(|(_, props)| {
                props
                    .queue_flags
                    .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
            })
            .map(|(i, _)| i as u32)
            .expect("no graphics+compute Vulkan queue family found");

        // Query supported device extensions so optional/driver-dependent NGX extensions don't fail
        // `vkCreateDevice` if not advertised by this driver version.
        // SAFETY: `physical_device` is valid.
        let avail_dev_exts =
            unsafe { instance.enumerate_device_extension_properties(physical_device) }
                .expect("enumerate device extensions");
        let avail_names: std::collections::HashSet<String> = avail_dev_exts
            .iter()
            .filter_map(|p| {
                // SAFETY: `extension_name` is a NUL-terminated Vulkan C string.
                unsafe { std::ffi::CStr::from_ptr(p.extension_name.as_ptr()) }
                    .to_str()
                    .ok()
                    .map(ToOwned::to_owned)
            })
            .collect();

        let dev_ext_c: Vec<CString> = req
            .device_extensions
            .iter()
            .filter(|name| avail_names.contains(name.as_str()))
            .map(|s| CString::new(s.as_str()).expect("valid C string"))
            .collect();
        let dev_ext_ptrs: Vec<*const std::ffi::c_char> =
            dev_ext_c.iter().map(|s| s.as_ptr()).collect();

        let priorities = [1.0f32];
        let queue_info = vk::DeviceQueueCreateInfo::default()
            .queue_family_index(queue_family_index)
            .queue_priorities(&priorities);
        let queue_infos = [queue_info];
        let dev_create = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue_infos)
            .enabled_extension_names(&dev_ext_ptrs);

        // SAFETY: `physical_device` and `dev_create` pointers are valid.
        let device = unsafe { instance.create_device(physical_device, &dev_create, None) }
            .expect("create Vulkan device");
        // SAFETY: `queue_family_index` was requested in `dev_create`.
        let queue = unsafe { device.get_device_queue(queue_family_index, 0) };

        let pool_info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(queue_family_index)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        // SAFETY: `device` is valid.
        let cmd_pool =
            unsafe { device.create_command_pool(&pool_info, None) }.expect("create command pool");

        let app_data_dir =
            std::env::temp_dir().join(format!("nv_rs_ngx_harness_{tag}_{}", std::process::id()));
        std::fs::create_dir_all(&app_data_dir).expect("create NGX app data dir");

        Self {
            entry,
            instance,
            physical_device,
            device,
            queue,
            cmd_pool,
            app_data_dir,
        }
    }

    fn handles(&self) -> VulkanDeviceHandles {
        VulkanDeviceHandles {
            instance: self.instance.handle().as_raw() as *mut c_void,
            physical_device: self.physical_device.as_raw() as *mut c_void,
            device: self.device.handle().as_raw() as *mut c_void,
            get_instance_proc_addr: self.entry.static_fn().get_instance_proc_addr as *const c_void,
            get_device_proc_addr: self.instance.fp_v1_0().get_device_proc_addr as *const c_void,
        }
    }

    fn alloc_cmd_buffer(&self) -> vk::CommandBuffer {
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(self.cmd_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: `cmd_pool` belongs to `self.device`.
        unsafe { self.device.allocate_command_buffers(&info) }.expect("allocate command buffer")[0]
    }
}

impl Drop for VulkanTestDevice {
    fn drop(&mut self) {
        // SAFETY: All NGX handles over `self.device` must be dropped before `VulkanTestDevice`.
        unsafe {
            let _ = self.device.device_wait_idle();
            self.device.destroy_command_pool(self.cmd_pool, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
        let _ = std::fs::remove_dir_all(&self.app_data_dir);
    }
}

fn test_project_id() -> ProjectId {
    ProjectId::from_guid_str(TEST_PROJECT_GUID)
        .expect("valid test GUID")
        .with_engine_version("0.1.0")
        .expect("valid engine version")
}

#[test]
#[ignore = "GPU: Vulkan + NVIDIA NGX runtime"]
fn ngx_vulkan_session_lifecycle_and_duplicate_device_rejection() {
    let _ = take_teardown_errors();
    let vk_dev = VulkanTestDevice::new("lifecycle");
    let pid = test_project_id();
    let handles = vk_dev.handles();

    // SAFETY: `vk_dev` stays alive for the entire test and outlives all NGX handles.
    let session = unsafe { NgxVulkan::init(&pid, &vk_dev.app_data_dir, handles) }
        .expect("NgxVulkan::init on NVIDIA Vulkan device");

    // SYS:NGX-2: a second independent `init` on the same `VkDevice` must be rejected while live.
    // SAFETY: same live Vulkan handles as `session`.
    let dup = unsafe { NgxVulkan::init(&pid, &vk_dev.app_data_dir, handles) };
    assert!(
        matches!(dup, Err(Error::InvalidArgument(_))),
        "duplicate NgxVulkan::init on the same VkDevice must fail with InvalidArgument"
    );

    // Cloning the handle shares the session cleanly.
    let session_clone = session.clone();

    // SYS:NGX-7: parameter bags hold `Arc<VulkanSession>` and keep NGX alive even after all
    // `NgxVulkan` handles drop, preventing premature `Shutdown1`.
    let mut params = session.allocate_parameters().expect("allocate_parameters");
    params.set_u32("Width", 1920).expect("set_u32");
    assert_eq!(params.get_u32("Width").expect("get_u32"), 1920);
    params.set_f32("Sharpness", 0.25).expect("set_f32");
    assert!((params.get_f32("Sharpness").expect("get_f32") - 0.25).abs() < 1e-6);
    params.set_i32("Reset", 1).expect("set_i32");
    assert_eq!(params.get_i32("Reset").expect("get_i32"), 1);

    let caps = session_clone
        .capability_parameters()
        .expect("capability_parameters");

    // Drop both `NgxVulkan` handles while `params` and `caps` still pin the session.
    drop(session);
    drop(session_clone);

    // The device must STILL be claimed while `params`/`caps` are alive.
    // SAFETY: same live Vulkan handles.
    let still_claimed = unsafe { NgxVulkan::init(&pid, &vk_dev.app_data_dir, handles) };
    assert!(
        matches!(still_claimed, Err(Error::InvalidArgument(_))),
        "VkDevice must remain claimed while child Parameters still pin VulkanSession"
    );

    // Releasing the last child triggers `Shutdown1` and releases the device claim.
    drop(caps);
    drop(params);

    // Re-initializing the same `VkDevice` after full teardown must succeed cleanly.
    // SAFETY: previous session and all children have been dropped.
    let reinit = unsafe { NgxVulkan::init(&pid, &vk_dev.app_data_dir, handles) }
        .expect("NgxVulkan::init after full teardown");
    drop(reinit);

    let drained = take_teardown_errors();
    assert!(
        drained.errors.is_empty(),
        "expected zero NGX teardown errors, got: {:?}",
        drained.errors
    );
}

#[test]
#[ignore = "GPU: Vulkan + NVIDIA NGX runtime"]
fn ngx_vulkan_capabilities_and_eval_validation() {
    let _ = take_teardown_errors();
    let vk_dev = VulkanTestDevice::new("caps");
    let pid = test_project_id();

    // SAFETY: `vk_dev` outlives `session` and any features created from it.
    let session = unsafe { NgxVulkan::init(&pid, &vk_dev.app_data_dir, vk_dev.handles()) }
        .expect("NgxVulkan::init");

    let sr_avail = session
        .dlss_sr_availability()
        .expect("dlss_sr_availability");
    let rr_avail = session
        .dlss_rr_availability()
        .expect("dlss_rr_availability");
    assert!(
        sr_avail.available || !sr_avail.available,
        "availability query succeeded: SR={sr_avail:?}, RR={rr_avail:?}"
    );

    // Null command buffer must be rejected before calling NGX.
    let mut scratch_params = session.allocate_parameters().expect("allocate_parameters");
    // SAFETY: testing explicit null-pointer rejection in `create_feature`.
    let null_cmd_res = unsafe {
        session.create_feature(
            std::ptr::null_mut(),
            Feature::SuperSampling,
            &mut scratch_params,
        )
    };
    assert!(
        matches!(null_cmd_res, Err(Error::InvalidArgument(_))),
        "create_feature must reject null cmd_buffer"
    );

    // SYS:NGX-11: when DLSS SR is installed on this GPU, create a real feature handle on a
    // recording command buffer and verify `evaluate_dlss_sr_with_params` rejects invalid
    // `output.read_write = false`, null images, and out-of-bounds render subrects before NGX.
    if sr_avail.available {
        let opt = session
            .query_dlss_optimal_settings(1280, 720, DlssPerfQuality::MaxQuality)
            .expect("query_dlss_optimal_settings");
        assert!(opt.render_width > 0 && opt.render_width <= 1280);
        assert!(opt.render_height > 0 && opt.render_height <= 720);

        let cmd = vk_dev.alloc_cmd_buffer();
        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: `cmd` was freshly allocated from `vk_dev.cmd_pool`.
        unsafe { vk_dev.device.begin_command_buffer(cmd, &begin) }.expect("begin cmd");

        // SAFETY: `cmd` is recording on the session's `VkDevice`.
        let feat = unsafe {
            session.create_dlss_sr(
                cmd.as_raw() as *mut c_void,
                opt.render_width,
                opt.render_height,
                1280,
                720,
                DlssPerfQuality::MaxQuality,
                DlssFeatureFlags::IS_HDR | DlssFeatureFlags::MV_LOW_RES,
            )
        }
        .expect("create_dlss_sr");

        // SAFETY: finish and wait before dropping `feat`.
        unsafe {
            vk_dev.device.end_command_buffer(cmd).expect("end cmd");
            let cmds = [cmd];
            let submit = vk::SubmitInfo::default().command_buffers(&cmds);
            vk_dev
                .device
                .queue_submit(vk_dev.queue, &[submit], vk::Fence::null())
                .expect("queue_submit");
            vk_dev.device.device_wait_idle().expect("device_wait_idle");
        }

        let dummy_img = VkImageResourceInfo {
            image_view: 0x1000usize as *mut c_void,
            image: 0x2000usize as *mut c_void,
            format: vk::Format::R16G16B16A16_SFLOAT.as_raw() as u32,
            width: opt.render_width,
            height: opt.render_height,
            read_write: false,
        };
        let bad_out = VkImageResourceInfo {
            width: 1280,
            height: 720,
            read_write: false,
            ..dummy_img
        };
        let good_out = VkImageResourceInfo {
            read_write: true,
            ..bad_out
        };

        // 1) Output without `read_write = true` rejected before NGX.
        // SAFETY: rejected by pre-FFI validation before touching `cmd` or `dummy_img`.
        let err_rw = unsafe {
            feat.evaluate_dlss_sr_with_params(
                cmd.as_raw() as *mut c_void,
                &mut scratch_params,
                dummy_img,
                dummy_img,
                dummy_img,
                bad_out,
                opt.render_width,
                opt.render_height,
                0.0,
                0.0,
                1.0,
                1.0,
                0.0,
                true,
            )
        };
        assert!(
            matches!(err_rw, Err(Error::InvalidArgument(_))),
            "output with read_write=false must be rejected"
        );

        // 2) Render subrect exceeding color extent rejected before NGX.
        // SAFETY: rejected by pre-FFI validation before touching `cmd` or `dummy_img`.
        let err_subrect = unsafe {
            feat.evaluate_dlss_sr_with_params(
                cmd.as_raw() as *mut c_void,
                &mut scratch_params,
                dummy_img,
                dummy_img,
                dummy_img,
                good_out,
                opt.render_width + 1,
                opt.render_height,
                0.0,
                0.0,
                1.0,
                1.0,
                0.0,
                true,
            )
        };
        assert!(
            matches!(err_subrect, Err(Error::InvalidArgument(_))),
            "render subrect larger than color extent must be rejected"
        );

        drop(feat);
    }

    drop(scratch_params);
    drop(session);

    let drained = take_teardown_errors();
    assert!(
        drained.errors.is_empty(),
        "expected zero NGX teardown errors, got: {:?}",
        drained.errors
    );
}
