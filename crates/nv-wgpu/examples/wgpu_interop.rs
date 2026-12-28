//! Minimal `nv-wgpu` zero-copy CUDA <-> `wgpu` shared buffer allocation example.
//!
//! Run on an NVIDIA GPU with Vulkan external memory support:
//! `cargo run -p nv-wgpu --example wgpu_interop`.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll, Wake, Waker};
use std::thread::Thread;

use nv_wgpu::{InteropContext, SharedBufferDescriptor};

struct ThreadWake(Thread);

impl Wake for ThreadWake {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on<F: Future>(fut: F) -> F::Output {
    let waker = Waker::from(Arc::new(ThreadWake(std::thread::current())));
    let mut cx = TaskContext::from_waker(&waker);
    let mut fut = pin!(fut);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(out) => return out,
            Poll::Pending => std::thread::park(),
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapters = block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
    let ctx = adapters
        .into_iter()
        .find_map(|adapter| {
            InteropContext::open_vulkan(
                &adapter,
                wgpu::Features::empty(),
                &wgpu::Limits::default(),
                Some("nv-wgpu-example"),
            )
            .ok()
        })
        .ok_or("no Vulkan adapter paired with an active NVIDIA CUDA device")?;

    let shared = ctx.create_buffer(&SharedBufferDescriptor {
        label: Some("example-shared-buf"),
        size: 4096,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
    })?;
    println!(
        "Allocated zero-copy shared buffer ({} bytes, CUDA devptr 0x{:x})",
        shared.size(),
        shared.cu_deviceptr()
    );
    Ok(())
}
