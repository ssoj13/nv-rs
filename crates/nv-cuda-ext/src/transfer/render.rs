//! Completion-bound transfers for renderers using persistent CUDA buffers.

use super::{Slot, download_bytes, upload_bytes};
use crate::invalid_value;
use cuda_core::{DeviceBuffer, DriverError, Event, PinnedHostBuffer, Stream};
use std::sync::Arc;

/// One reusable pinned snapshot, bound to a single CUDA stream.
///
/// After submission the slot holds the destination lease until the event completes.
/// If recording fails, discard the slot. Dropping it waits for completion and retains
/// both allocations indefinitely if CUDA cannot confirm that the transfer finished.
pub struct UploadSlot {
    stream: Arc<Stream>,
    staging: Option<Slot>,
    complete: Event,
    recorded: bool,
}

impl UploadSlot {
    /// Reserve a pinned snapshot of `bytes` and a reusable completion event.
    pub fn new(stream: &Arc<Stream>, bytes: usize) -> Result<Self, DriverError> {
        Ok(Self {
            stream: Arc::clone(stream),
            staging: Some(Slot {
                host: PinnedHostBuffer::zeroed(stream.context(), bytes)?,
                lease: None,
            }),
            complete: stream.context().new_event_with_flags(None)?,
            recorded: false,
        })
    }

    fn pending(&self) -> bool {
        self.staging
            .as_ref()
            .is_some_and(|slot| slot.lease.is_some())
    }

    /// A submission started without a confirmed event. A previous event cannot
    /// establish completion of this transfer.
    pub fn is_poisoned(&self) -> bool {
        self.pending() && !self.recorded
    }

    /// Release a completed lease without waiting. Returns false while DMA is in flight.
    pub fn try_reclaim(&mut self) -> Result<bool, DriverError> {
        if !self.pending() {
            return Ok(true);
        }
        if !self.recorded {
            return Err(invalid_value());
        }
        if !self.complete.query()? {
            return Ok(false);
        }
        self.staging.as_mut().ok_or_else(invalid_value)?.lease = None;
        Ok(true)
    }

    /// Snapshot a whole buffer and enqueue its upload. Grows the pinned storage
    /// only when necessary. A busy slot returns `CUDA_ERROR_NOT_READY`.
    ///
    /// Active stream capture is rejected because replay would outlive the snapshot.
    pub fn upload<T: bytemuck::Pod>(
        &mut self,
        destination: &DeviceBuffer<T>,
        source: &[T],
    ) -> Result<(), DriverError> {
        if source.len() != destination.len() {
            return Err(invalid_value());
        }
        if !self.try_reclaim()? {
            return Err(DriverError(
                cuda_core::sys::cudaError_enum_CUDA_ERROR_NOT_READY,
            ));
        }
        if core::mem::size_of_val(source) == 0 {
            return Ok(());
        }
        // Query binds the stream's context and rejects an active capture.
        self.stream.query()?;
        let bytes: &[u8] = bytemuck::cast_slice(source);
        let slot = self.staging.as_mut().ok_or_else(invalid_value)?;
        let host = &mut slot.host;
        if host.len() < bytes.len() {
            *host = PinnedHostBuffer::zeroed(self.stream.context(), bytes.len())?;
        }
        let snapshot = &mut host[..bytes.len()];
        snapshot.copy_from_slice(bytes);
        slot.lease = Some(destination.storage().acquire(&self.stream, true, false)?);
        // Arm before submission, including any failure or unwind during the call.
        self.recorded = false;
        upload_bytes(&self.stream, destination.cu_deviceptr(), snapshot)?;
        self.complete.record(&self.stream)?;
        self.recorded = true;
        Ok(())
    }
}

impl Drop for UploadSlot {
    fn drop(&mut self) {
        if !self.pending() {
            return;
        }
        let completion = if self.recorded {
            self.complete.synchronize()
        } else {
            self.stream.synchronize()
        };
        if let Err(err) = completion {
            self.stream.context().record_err::<()>(Err(err));
            std::mem::forget(self.staging.take());
        }
    }
}

/// A readback request failed validation or could not complete on the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadbackError {
    /// A plane's byte range overflows or exceeds the source allocation.
    OutOfBounds,
    /// A driver operation failed before or during the batch.
    Driver {
        /// Stage of the readback.
        operation: &'static str,
        /// Original CUDA error.
        error: DriverError,
    },
}

impl ReadbackError {
    fn driver(operation: &'static str) -> impl FnOnce(DriverError) -> Self {
        move |error| Self::Driver { operation, error }
    }
}

impl std::fmt::Display for ReadbackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OutOfBounds => f.write_str("readback plane exceeds the CUDA output allocation"),
            Self::Driver { operation, error } => write!(f, "{operation}: {error}"),
        }
    }
}

impl std::error::Error for ReadbackError {}

// Keep ownership of the original typed allocation. A borrowed slice alone would
// let its caller reuse or free memory after an inconclusive stream synchronization.
trait ReadbackTarget {
    fn bytes(&mut self) -> &mut [u8];
    fn quarantine(&mut self);
}

impl<T: bytemuck::Pod> ReadbackTarget for Vec<T> {
    fn bytes(&mut self) -> &mut [u8] {
        bytemuck::cast_slice_mut(self)
    }

    fn quarantine(&mut self) {
        if !self.is_empty() {
            core::mem::forget(core::mem::take(self));
        }
    }
}

/// An exclusively borrowed output vector and its byte offset in a device buffer.
pub struct ReadbackPlane<'a> {
    offset: usize,
    dst: &'a mut dyn ReadbackTarget,
}

impl<'a> ReadbackPlane<'a> {
    /// Select a plane when the layout supplies an offset. The vector length fixes its byte count.
    pub fn at<T: bytemuck::Pod>(offset: Option<usize>, dst: &'a mut Vec<T>) -> Option<Self> {
        Some(Self {
            offset: offset?,
            dst,
        })
    }
}

/// Read selected ranges into their vectors, then wait once for the stream.
///
/// A submission failure still drains previously queued copies. If completion is unknown,
/// including on unwind, the source lease and the original allocations of all attempted
/// destinations are retained indefinitely. Their owners see empty vectors. Unsubmitted
/// vectors are unchanged. Active capture is rejected before the first submission.
pub fn readback(
    stream: &Stream,
    source: &DeviceBuffer<u8>,
    planes: &mut [Option<ReadbackPlane<'_>>],
) -> Result<(), ReadbackError> {
    stream
        .query()
        .map_err(ReadbackError::driver("query CUDA readback stream"))?;
    let lease = source
        .storage()
        .acquire(stream, false, false)
        .map_err(ReadbackError::driver("acquire CUDA readback source"))?;
    readback_batch(
        planes,
        source.len(),
        lease,
        |offset, dst| {
            let address = source
                .cu_deviceptr()
                .checked_add(offset as u64)
                .ok_or_else(invalid_value)?;
            download_bytes(stream, address, dst)
        },
        || stream.synchronize(),
    )
}

fn readback_batch<L>(
    planes: &mut [Option<ReadbackPlane<'_>>],
    capacity: usize,
    lease: L,
    mut submit: impl FnMut(usize, &mut [u8]) -> Result<(), DriverError>,
    synchronize: impl FnOnce() -> Result<(), DriverError>,
) -> Result<(), ReadbackError> {
    struct Pending<'p, 'd, L> {
        planes: &'p mut [Option<ReadbackPlane<'d>>],
        submitted: usize,
        lease: Option<L>,
    }

    impl<L> Drop for Pending<'_, '_, L> {
        fn drop(&mut self) {
            if self.submitted != 0
                && let Some(lease) = self.lease.take()
            {
                // Same policy as DeviceBuffer::to_host_vec on unknown completion.
                // This also covers a panic between submission and synchronization.
                core::mem::forget(lease);
                for plane in self.planes[..self.submitted].iter_mut().flatten() {
                    plane.dst.quarantine();
                }
            }
        }
    }

    for plane in planes.iter_mut().flatten() {
        if plane
            .offset
            .checked_add(plane.dst.bytes().len())
            .is_none_or(|end| end > capacity)
        {
            return Err(ReadbackError::OutOfBounds);
        }
    }
    let mut batch = Pending {
        planes,
        submitted: 0,
        lease: Some(lease),
    };
    let mut submission = Ok(());
    for (i, plane) in batch.planes.iter_mut().enumerate() {
        let Some(plane) = plane else { continue };
        let dst = plane.dst.bytes();
        if dst.is_empty() {
            continue;
        }
        batch.submitted = i + 1;
        submission = submit(plane.offset, dst);
        if submission.is_err() {
            break;
        }
    }
    synchronize().map_err(ReadbackError::driver("synchronize CUDA stream"))?;
    batch.submitted = 0;
    submission.map_err(ReadbackError::driver("read back CUDA device output (D2H)"))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires CUDA device"]
    fn upload_slot_refuses_busy_reuse_and_keeps_the_pinned_snapshot() -> Result<(), DriverError> {
        let ctx = cuda_core::Context::new(0)?;
        let stream = ctx.new_stream()?;
        let mut source = [11_u64, 22];
        let destination = DeviceBuffer::zeroed(&stream, source.len())?;
        let mut slot = UploadSlot::new(&stream, destination.num_bytes())?;
        let initial = slot.staging.as_ref().unwrap().host.as_ptr();
        let (release, wait) = std::sync::mpsc::channel();
        stream.launch_host_function(move || {
            let _ = wait.recv_timeout(std::time::Duration::from_secs(10));
        })?;
        slot.upload(&destination, &source)?;
        source.fill(33);
        assert!(!slot.try_reclaim()?);
        assert_eq!(
            slot.upload(&destination, &source),
            Err(DriverError(
                cuda_core::sys::cudaError_enum_CUDA_ERROR_NOT_READY
            ))
        );
        release.send(()).unwrap();
        assert_eq!(destination.to_host_vec(&stream)?, [11, 22]);
        assert!(slot.try_reclaim()?);
        slot.upload(&destination, &source)?;
        assert_eq!(slot.staging.as_ref().unwrap().host.as_ptr(), initial);
        drop(slot);
        assert_eq!(destination.to_host_vec(&stream)?, source);
        Ok(())
    }

    #[test]
    fn readback_checks_the_entire_batch_before_the_first_copy() {
        let mut depth = vec![0.0_f32];
        let mut ids = vec![0_u32];
        for offset in [5, usize::MAX] {
            let result = readback_batch(
                &mut [
                    ReadbackPlane::at(Some(0), &mut depth),
                    ReadbackPlane::at(Some(offset), &mut ids),
                ],
                8,
                (),
                |_, _| panic!("submitted before checking the last span"),
                || panic!("unexpected stream wait"),
            );
            assert!(matches!(result, Err(ReadbackError::OutOfBounds)));
        }
    }

    #[test]
    fn readback_waits_once_even_after_a_late_enqueue_failure() {
        let mut depth = vec![0.0_f32];
        let mut ids = vec![0_u32];
        let mut copies = 0;
        let mut waits = 0;
        let result = readback_batch(
            &mut [
                ReadbackPlane::at(Some(0), &mut depth),
                None,
                ReadbackPlane::at(Some(4), &mut ids),
            ],
            8,
            (),
            |offset, bytes| {
                copies += 1;
                assert_eq!(bytes.len(), 4);
                if offset == 0 {
                    Ok(())
                } else {
                    Err(invalid_value())
                }
            },
            || {
                waits += 1;
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!((copies, waits, depth.len(), ids.len()), (2, 1, 1, 1));
    }

    #[test]
    fn uncertain_completion_keeps_source_and_quarantines_only_submitted_planes() {
        struct Target([u8; 1], bool);
        impl ReadbackTarget for Target {
            fn bytes(&mut self) -> &mut [u8] {
                &mut self.0
            }
            fn quarantine(&mut self) {
                self.1 = true;
            }
        }
        struct Lease<'a>(&'a core::cell::Cell<bool>);
        impl Drop for Lease<'_> {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }

        for unwind in [false, true] {
            let mut first = Target([0], false);
            let mut second = Target([0], false);
            let released = core::cell::Cell::new(false);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                readback_batch(
                    &mut [
                        Some(ReadbackPlane {
                            offset: 0,
                            dst: &mut first,
                        }),
                        Some(ReadbackPlane {
                            offset: 1,
                            dst: &mut second,
                        }),
                    ],
                    2,
                    Lease(&released),
                    |_, _| {
                        if unwind {
                            // Exercise Drop without invoking the process-wide crash reporter.
                            std::panic::resume_unwind(Box::new("injected panic during submission"));
                        }
                        Err(invalid_value())
                    },
                    || Err(invalid_value()),
                )
            }));
            if unwind {
                assert!(result.is_err());
            } else {
                assert!(matches!(
                    result,
                    Ok(Err(ReadbackError::Driver {
                        operation: "synchronize CUDA stream",
                        ..
                    }))
                ));
            }
            assert!(!released.get());
            assert!(first.1);
            assert!(!second.1);
        }
    }
}
