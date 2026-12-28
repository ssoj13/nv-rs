//! Minimal `nv-cublas` single-precision matrix multiplication (`SGEMM`) example.
//!
//! Run on an NVIDIA GPU: `cargo run -p nv-cublas --example sgemm`.

use cuda_core::{Context, DeviceBuffer};
use nv_cublas::{Handle, Operation};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cuda = Context::new(0)?;
    let stream = cuda.default_stream();
    let handle = Handle::new(&cuda)?;

    // Column-major 2x2 matrices: A = [[1, 3], [2, 4]], B = [[5, 7], [6, 8]].
    let a = DeviceBuffer::from_host(&stream, &[1.0f32, 2.0, 3.0, 4.0])?;
    let b = DeviceBuffer::from_host(&stream, &[5.0f32, 6.0, 7.0, 8.0])?;
    let mut c = DeviceBuffer::<f32>::zeroed(&stream, 4)?;

    handle.sgemm(
        &stream,
        Operation::N,
        Operation::N,
        2,
        2,
        2,
        1.0,
        &a,
        2,
        &b,
        2,
        0.0,
        &mut c,
        2,
    )?;

    let out = c.to_host_vec(&stream)?;
    println!("A * B (column-major 2x2) = {out:?}");
    Ok(())
}
