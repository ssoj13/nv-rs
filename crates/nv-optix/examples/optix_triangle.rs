//! Minimal `nv-optix` single-triangle Geometry Acceleration Structure (GAS) build example.
//!
//! Run on an NVIDIA RTX GPU: `cargo run -p nv-optix --example optix_triangle`.

use cuda_core::{Context, DeviceBuffer};
use nv_optix::{Accel, BuildOptions, DeviceContext, GeometryFlags, Scratch, TriangleMesh};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cuda = Context::new(0)?;
    let stream = cuda.default_stream();
    let ctx = DeviceContext::new(&cuda, None, 0, false)?;
    let mut scratch = Scratch::new(&stream);

    let verts = DeviceBuffer::from_host(
        &stream,
        &[[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
    )?;
    let mesh = TriangleMesh {
        flags: &[GeometryFlags::DISABLE_ANYHIT],
        ..TriangleMesh::new(&verts)
    };
    let gas = Accel::triangles(
        &ctx,
        &stream,
        &mut scratch,
        &[mesh],
        BuildOptions::default(),
    )?;
    stream.synchronize()?;

    println!(
        "Built OptiX single-triangle GAS (handle = 0x{:x})",
        gas.handle()
    );
    Ok(())
}
