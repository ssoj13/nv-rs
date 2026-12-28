//! Minimal `nv-jpeg` GPU JPEG encode/decode round-trip example.
//!
//! Generates a synthetic 128x128 RGB gradient on the host, encodes it to JPEG on the GPU
//! at quality 95 (`YUV444`), decodes it back into device memory with `JpegDecoder`, and
//! reports the compressed byte size and round-trip PSNR.
//!
//! Run on an NVIDIA GPU:
//! `cargo run -p nv-jpeg --example roundtrip_jpeg`.

use cuda_core::{Context, DeviceBuffer};
use nv_cuda_ext::media::psnr_u8;
use nv_jpeg::{
    Backend, ChromaSubsampling, DecodeParams, EncoderParams, EncoderState, Handle, ImagePlanes,
    ImagePlanesMut, InputFormat, JpegDecoder, JpegEncoding, JpegState, JpegStream,
    NvjpegDeviceBuffer, OutputFormat, PinnedBuffer,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cuda = Context::new(0)?;
    let stream = cuda.default_stream();
    let handle = Handle::new(&cuda)?;

    let (w, h) = (128u32, 128u32);
    let mut rgb_host = vec![0u8; (w * h * 3) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 3) as usize;
            rgb_host[idx] = (x * 2) as u8;
            rgb_host[idx + 1] = (y * 2) as u8;
            rgb_host[idx + 2] = ((x + y) & 0xff) as u8;
        }
    }

    let src_dev = DeviceBuffer::from_host(&stream, &rgb_host)?;
    let src_planes = ImagePlanes::interleaved(&src_dev, w, h, 3, (w * 3) as usize)?;

    let mut enc_params = EncoderParams::new(&handle, &stream)?;
    enc_params.set_quality(95, &stream)?;
    enc_params.set_sampling_factors(ChromaSubsampling::Yuv444, &stream)?;
    enc_params.set_encoding(JpegEncoding::BaselineDct, &stream)?;

    let mut encoder = EncoderState::new(&handle, &stream)?;
    encoder.encode_image(&enc_params, &src_planes, InputFormat::Rgbi, w, h, &stream)?;
    let jpeg = encoder.retrieve_bitstream(&stream)?;

    let mut jstream = JpegStream::new(&handle)?;
    jstream.parse(&jpeg, true, true)?;
    let (dec_w, dec_h) = jstream.dimensions()?;

    let pinned = PinnedBuffer::new(&handle)?;
    let dev_scratch = NvjpegDeviceBuffer::new(&handle)?;
    let decoder = JpegDecoder::new(&handle, Backend::Default)?;
    let mut dec_state = JpegState::with_decoder(&decoder)?;
    dec_state.attach_pinned(&pinned)?;
    dec_state.attach_device(&dev_scratch)?;
    let mut dec_params = DecodeParams::new(&handle)?;
    dec_params.set_output_format(OutputFormat::Rgbi)?;

    let mut dst_dev = DeviceBuffer::<u8>::zeroed(&stream, rgb_host.len())?;
    let mut dst_planes = ImagePlanesMut::interleaved(&mut dst_dev, w, h, 3, (w * 3) as usize)?;
    dec_state.decode_jpeg(&jstream, &dec_params, &mut dst_planes, &stream)?;
    stream.synchronize()?;

    let decoded = dst_dev.to_host_vec(&stream)?;
    let psnr = psnr_u8(&rgb_host, &decoded).ok_or("PSNR computation failed")?;

    println!(
        "nvJPEG round-trip {dec_w}x{dec_h}: raw={} B -> JPEG={} B ({:.1}x), PSNR={psnr:.2} dB",
        rgb_host.len(),
        jpeg.len(),
        rgb_host.len() as f64 / jpeg.len().max(1) as f64,
    );
    Ok(())
}
