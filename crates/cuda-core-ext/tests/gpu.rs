//! GPU tests (T2) for cuda-core-ext: run with `cargo test -p cuda-core-ext -- --include-ignored` on a machine
//! with an NVIDIA GPU. External memory and semaphores are exercised end to end by `nv-wgpu`'s
//! tests (M6), which have an exporter (Vulkan through gpu-info-rs).

use cuda_core::Context;
use cuda_core_ext::{
    Array, ArrayDesc, ArrayFormat, HostRegistration, ManagedBuffer, MipmappedArray, SurfaceObject,
    TextureDesc, TextureObject,
};
use std::sync::Arc;

fn ctx() -> Arc<Context> {
    Context::new(0).expect("CUDA device 0")
}

#[test]
#[ignore = "GPU"]
fn device_uuid_and_luid_are_reported() {
    let ctx = ctx();
    assert_ne!(cuda_core_ext::device_uuid(&ctx).expect("uuid"), [0; 16]);
    if cfg!(windows) {
        let luid = cuda_core_ext::device_luid(&ctx).expect("luid");
        assert_ne!(luid.bytes, [0; 8]);
        assert_ne!(luid.node_mask, 0);
    }
}

#[test]
#[ignore = "GPU"]
fn device_identity_needs_no_context() {
    let ctx = ctx();
    let dev = cuda_core::Device::new(0).expect("device 0");
    assert_eq!(
        cuda_core_ext::device_uuid(&dev).expect("uuid from Device"),
        cuda_core_ext::device_uuid(&ctx).expect("uuid from Context"),
    );
}

#[test]
#[ignore = "GPU"]
fn cubemap_mip_levels_keep_six_faces() {
    let ctx = ctx();
    let stream = ctx.default_stream();
    let cube = ArrayDesc {
        depth: 6,
        cubemap: true,
        ..ArrayDesc::d2(8, 8, ArrayFormat::U8, 4)
    };
    let mips = MipmappedArray::new(&ctx, cube, 2).expect("cubemap mips");
    let l1 = mips.level(1).expect("level 1");
    assert_eq!(
        (l1.desc().width, l1.desc().height, l1.desc().depth),
        (4, 4, 6)
    );
    // Every face of level 1 round-trips: faces 3..5 were never copied before the fix.
    let data: Vec<u8> = (0..l1.desc().total_bytes())
        .map(|i| (i * 13 % 251) as u8)
        .collect();
    l1.upload(&stream, &data).expect("upload all faces");
    let mut back = vec![0u8; data.len()];
    l1.download(&stream, &mut back).expect("download all faces");
    assert_eq!(back, data);
    assert!(
        MipmappedArray::new(&ctx, ArrayDesc::d2(64, 16, ArrayFormat::F32, 1), 20).is_err(),
        "a chain longer than 1 + log2(64) is rejected, not clamped"
    );
}

#[test]
#[ignore = "GPU"]
fn foreign_context_streams_are_rejected() {
    let ctx = ctx();
    let parts = cuda_core_ext::split_sms(&ctx, 8).expect("split");
    let green = parts
        .first()
        .expect("one partition")
        .stream()
        .expect("green stream");
    let desc = ArrayDesc::d2(4, 4, ArrayFormat::U8, 4);
    let array = Array::new(&ctx, desc).expect("array");
    assert!(
        array
            .upload(&green, &vec![0u8; desc.total_bytes()])
            .is_err(),
        "a stream of a green context is not a stream of the array's context"
    );
}

#[test]
#[ignore = "GPU"]
fn array_round_trips_host_data() {
    let ctx = ctx();
    let stream = ctx.default_stream();
    let desc = ArrayDesc::d2(16, 8, ArrayFormat::F32, 4);
    let array = Array::new(&ctx, desc).expect("array");
    let data: Vec<u8> = (0..desc.total_bytes())
        .map(|i| (i * 7 % 251) as u8)
        .collect();
    array.upload(&stream, &data).expect("upload");
    let mut back = vec![0u8; desc.total_bytes()];
    array.download(&stream, &mut back).expect("download");
    assert_eq!(back, data);
    assert!(
        array.upload(&stream, &data[1..]).is_err(),
        "a short slice is rejected before the driver"
    );
}

#[test]
#[ignore = "GPU"]
fn textures_and_surfaces_are_created_over_their_storage() {
    let ctx = ctx();
    let plain =
        Arc::new(Array::new(&ctx, ArrayDesc::d2(32, 32, ArrayFormat::U8, 4)).expect("array"));
    let tex = TextureObject::from_array(
        &plain,
        TextureDesc {
            srgb: true,
            ..TextureDesc::default()
        },
    )
    .expect("texture");
    assert_ne!(tex.handle(), 0);
    assert!(
        SurfaceObject::new(&plain).is_err(),
        "surfaces need ArrayDesc::surface"
    );

    let writable = Arc::new(
        Array::new(
            &ctx,
            ArrayDesc {
                surface: true,
                ..ArrayDesc::d2(32, 32, ArrayFormat::F16, 4)
            },
        )
        .expect("array"),
    );
    assert_ne!(SurfaceObject::new(&writable).expect("surface").handle(), 0);

    let mips = Arc::new(
        MipmappedArray::new(&ctx, ArrayDesc::d2(64, 16, ArrayFormat::F32, 1), 4).expect("mips"),
    );
    let l3 = mips.level(3).expect("level 3");
    assert_eq!(
        (l3.desc().width, l3.desc().height),
        (8, 2),
        "each level halves, floored at 1"
    );
    assert!(mips.level(4).is_err());
    assert_ne!(
        TextureObject::from_mipmapped(&mips, TextureDesc::default())
            .expect("mip texture")
            .handle(),
        0
    );
}

#[test]
#[ignore = "GPU"]
fn host_registration_maps_borrowed_memory() {
    let ctx = ctx();
    let mut data = vec![1.0f32; 4096];
    let mut reg = HostRegistration::new(&ctx, &mut data, true).expect("register");
    assert!(reg.device_ptr().is_some_and(|p| p != 0));
    reg.as_mut_slice()[0] = 2.0;
    reg.unregister().expect("explicit unregister");
    assert_eq!(
        data[0], 2.0,
        "the registration wrote through the original borrow"
    );
    // Re-registering and dropping exercises the `Drop` teardown path as well.
    let reg2 = HostRegistration::new(&ctx, &mut data, false).expect("re-register");
    assert_eq!(reg2.as_slice()[0], 2.0);
    drop(reg2);
}

#[test]
#[ignore = "GPU"]
fn managed_memory_is_host_visible() {
    let ctx = ctx();
    let mut buf = ManagedBuffer::<u32>::zeroed(&ctx, 1024).expect("managed");
    ctx.synchronize().expect("sync before host access");
    // SAFETY: context was synchronized above and no device work is in flight.
    assert!(unsafe { buf.as_slice() }.iter().all(|v| *v == 0));
    // SAFETY: context is idle and `&mut buf` is exclusive.
    unsafe { buf.as_mut_slice() }
        .iter_mut()
        .enumerate()
        .for_each(|(i, v)| *v = i as u32);
    // SAFETY: context is idle.
    assert_eq!(unsafe { buf.as_slice() }[1023], 1023);
    assert_ne!(buf.cu_deviceptr(), 0);
}

#[test]
#[ignore = "GPU"]
fn green_contexts_split_the_sms() {
    let ctx = ctx();
    let parts = cuda_core_ext::split_sms(&ctx, 8).expect("split");
    assert!(!parts.is_empty());
    for p in &parts {
        assert!(p.sm_count() >= 8, "{}", p.sm_count());
        let s = p.stream().expect("stream");
        s.synchronize().expect("sync");
    }
}
