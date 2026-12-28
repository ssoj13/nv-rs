//! Minimal `nv-cufft` 2D real-to-complex and inverse complex-to-real FFT roundtrip example.
//!
//! Run on an NVIDIA GPU: `cargo run -p nv-cufft --example fft2d`.

use cuda_core::{Context, DeviceBuffer};
use nv_cufft::{Complex32, FftType, Plan, Scratch};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cuda = Context::new(0)?;
    let stream = cuda.default_stream();
    let mut scratch = Scratch::new(&stream);
    let (nx, ny) = (8i32, 8i32);
    let budget = 16 * 1024 * 1024;

    let fwd = Plan::plan_2d(&cuda, nx, ny, FftType::R2C, budget, &mut scratch)?;
    let inv = Plan::plan_2d(&cuda, nx, ny, FftType::C2R, budget, &mut scratch)?;

    let mut input_host = vec![0.0f32; (nx * ny) as usize];
    input_host[0] = 64.0;
    let input = DeviceBuffer::from_host(&stream, &input_host)?;
    let freq_len = (nx * (ny / 2 + 1)) as usize;
    let mut freq = DeviceBuffer::<Complex32>::zeroed(&stream, freq_len)?;
    let mut out = DeviceBuffer::<f32>::zeroed(&stream, (nx * ny) as usize)?;

    fwd.exec_r2c(&stream, &input, &mut freq)?;
    inv.exec_c2r(&stream, &mut freq, &mut out)?;

    let recovered = out.to_host_vec(&stream)?;
    let scale = (nx * ny) as f32;
    println!("impulse recovered[0] = {:.3}", recovered[0] / scale);
    Ok(())
}
