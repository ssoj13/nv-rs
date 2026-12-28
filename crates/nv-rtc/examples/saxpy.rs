//! Minimal `nv-rtc` runtime CUDA C++ compilation example using strict IEEE-754 F32 flags.
//!
//! Run on a machine with the CUDA Toolkit NVRTC library: `cargo run -p nv-rtc --example saxpy`.

use nv_rtc::{CompileOptions, MathMode, Program};

const SAXPY_CU: &str = r#"
extern "C" __global__ void saxpy(float a, const float* x, const float* y, float* out, int n) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i < n) {
        out[i] = a * x[i] + y[i];
    }
}
"#;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (major, minor) = nv_rtc::version()?;
    println!("Loaded NVRTC {major}.{minor}");

    let mut prog = Program::new(SAXPY_CU, Some("saxpy.cu"), &[])?;
    let opts = CompileOptions::new()
        .arch("compute_75")
        .std("c++17")
        .math_mode(MathMode::StrictF32);
    let log = prog.compile(&opts)?;
    if !log.is_empty() {
        println!("Build log:\n{log}");
    }

    let ptx = prog.ptx_string()?;
    println!(
        "Compiled saxpy.cu -> {} bytes PTX (has entry: {})",
        ptx.len(),
        ptx.contains(".visible .entry saxpy")
    );
    Ok(())
}
