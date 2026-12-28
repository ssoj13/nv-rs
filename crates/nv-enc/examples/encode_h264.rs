//! Minimal `nv-enc` hardware H.264 NVENC example.
//!
//! Opens an NVENC session bound to CUDA device 0, encodes 6 synthetic 256x256 NV12 frames
//! at 30 fps (`Preset::P4`, `Tuning::HighQuality`), flushes EOS, and prints packet sizes.
//!
//! Run on an NVIDIA GPU with NVENC:
//! `cargo run -p nv-enc --example encode_h264`.

use cuda_core::Context;
use nv_enc::{
    BufferFormat, Codec, EncodeFlags, EncodeInput, EncodeOutcome, EncodeSession, InputBuffer,
    OutputBitstream, Preset, SessionConfig, Tuning,
};

fn fill_nv12(
    input: &mut InputBuffer,
    width: u32,
    height: u32,
    frame_idx: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut lock = input.lock()?;
    let pitch = lock.pitch() as usize;
    let rows = height + height / 2;
    let slice = lock.as_mut_slice(rows)?;

    for y in 0..height as usize {
        let row = &mut slice[y * pitch..y * pitch + width as usize];
        for (x, px) in row.iter_mut().enumerate() {
            *px = ((x + y + frame_idx as usize * 12) & 0xff) as u8;
        }
    }
    let uv_offset = (height as usize) * pitch;
    for y in 0..(height as usize / 2) {
        let row = &mut slice[uv_offset + y * pitch..uv_offset + y * pitch + width as usize];
        row.fill(128);
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cuda = Context::new(0)?;
    let (width, height) = (256u32, 256u32);
    let frame_count = 6u32;

    let mut session = EncodeSession::open(&cuda)?;
    let mut preset = session.preset_config(Codec::H264, Preset::P4, Tuning::HighQuality)?;
    preset.set_gop_length(30);
    preset.set_frame_interval_p(1);

    let mut cfg = SessionConfig::new(Codec::H264, width, height, 30, 1);
    cfg.encode_config = Some(preset);
    session.initialize(&cfg)?;

    let mut input = InputBuffer::new(&session, width, height, BufferFormat::Nv12)?;
    let mut output = OutputBitstream::new(&session)?;
    let mut total_bytes = 0usize;

    for frame_idx in 0..frame_count {
        fill_nv12(&mut input, width, height, frame_idx)?;
        let flags = EncodeFlags {
            force_idr: frame_idx == 0,
            output_sps_pps: frame_idx == 0,
            ..Default::default()
        };
        let outcome = session.encode_picture(
            EncodeInput::Buffer(&input),
            &mut output,
            frame_idx,
            u64::from(frame_idx),
            flags,
        )?;
        if outcome == EncodeOutcome::Ready {
            let pkt = output.lock()?;
            let len = pkt.data().len();
            total_bytes += len;
            println!("  frame {frame_idx}: encoded {len} B H.264 Annex-B");
        }
    }

    session.flush_eos()?;
    println!(
        "NVENC H.264 complete: {frame_count} frames ({width}x{height}), total {total_bytes} B"
    );
    Ok(())
}
