//! Minimal `nv-ml` GPU telemetry example.
//!
//! Queries driver/CUDA versions, enumerates all NVIDIA GPUs, and prints identity,
//! memory usage, temperature, power draw, clocks, and utilization for each device.
//!
//! Run on a machine with an NVIDIA driver:
//! `cargo run -p nv-ml --example gpu_telemetry`.

use nv_ml::{ClockDomain, Nvml};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let nvml = Nvml::init()?;
    let driver = nvml.driver_version()?;
    let nvml_ver = nvml.nvml_version()?;
    let (cuda_major, cuda_minor) = nvml.cuda_driver_version()?;

    println!("NVIDIA Driver {driver} (NVML {nvml_ver}, CUDA driver {cuda_major}.{cuda_minor})");

    let devices = nvml.devices()?;
    println!("Detected {} NVIDIA GPU(s):", devices.len());

    for dev in &devices {
        let index = dev.index()?;
        let name = dev.name()?;
        let uuid = dev.uuid()?;
        let (cc_major, cc_minor) = dev.cuda_compute_capability()?;
        let mem = dev.memory_info()?;
        let temp_c = dev.temperature_gpu()?;
        let power_w = dev.power_usage_mw().map(|mw| mw as f64 / 1000.0).ok();
        let limit_w = dev.power_limit_mw().map(|mw| mw as f64 / 1000.0).ok();
        let gfx_mhz = dev.clock_mhz(ClockDomain::Graphics).ok();
        let mem_mhz = dev.clock_mhz(ClockDomain::Memory).ok();
        let util = dev.utilization_rates().ok();

        let used_mib = mem.used as f64 / (1024.0 * 1024.0);
        let total_mib = mem.total as f64 / (1024.0 * 1024.0);

        println!("  [{index}] {name} (sm_{cc_major}{cc_minor}, {uuid})");
        println!(
            "      VRAM: {used_mib:.0} / {total_mib:.0} MiB | Temp: {temp_c} C | Power: {} / {}",
            power_w
                .map(|w| format!("{w:.1} W"))
                .unwrap_or_else(|| "n/a".into()),
            limit_w
                .map(|w| format!("{w:.1} W"))
                .unwrap_or_else(|| "n/a".into()),
        );
        println!(
            "      Clocks: gfx={} MHz mem={} MHz | Util: {}",
            gfx_mhz
                .map(|m| m.to_string())
                .unwrap_or_else(|| "n/a".into()),
            mem_mhz
                .map(|m| m.to_string())
                .unwrap_or_else(|| "n/a".into()),
            util.map(|u| format!("gpu={}% mem={}%", u.gpu, u.memory))
                .unwrap_or_else(|| "n/a".into()),
        );
    }

    Ok(())
}
