//! Explicit CUDA Graphs, CUDA 12.4/12.8 Conditional Nodes (`IF`/`IF-ELSE`/`WHILE`/`SWITCH`),
//! stream capture into graph bodies, and executable graph updates (`cuGraphExecUpdate_v2`).
//!
//! **What.**
//! - [`Graph`] — owns a root `CUgraph` (or borrows a CUDA-owned conditional body graph while
//!   keeping its parent root alive via `Arc<GraphOwner>`).
//! - [`ConditionalHandle`], [`ConditionalType`], [`ConditionalNode`] — CUDA 12.4+ (`IF`/`WHILE`)
//!   and CUDA 12.8+ (`IF-ELSE`/`SWITCH`) device-evaluated control flow with zero CPU round-trips.
//! - [`CaptureGuard`] — RAII `cuStreamBeginCaptureToGraph` / `cuStreamEndCapture` helper for
//!   populating root or conditional body graphs from existing stream-based kernels.
//! - [`GraphExec`] — instantiated executable graph with `upload`, `launch`, and `update`.
//! - [`SlotPredicateKernels`], [`PredicateMode`] — safe, bounds- and lease-checked device kernels
//!   that feed `cudaGraphSetConditional` from device `u32` slots and execute host-free countdown +
//!   accumulator loop steps inside conditional graph bodies.
//!
//! **Why.** Stream-capture-only wrappers cannot construct conditional nodes (`WHILE` substep loops,
//! `IF` masked resets, `SWITCH` multi-rate dispatch) or perform in-place parameter updates.
//! **Used by** `tars-gpu-graph`, `tars-cuda`, `tars-render-cuda`, and `gracefold-rs`.

use crate::{invalid_value, same_context, teardown};
use cuda_core::sys;
use cuda_core::{
    AllocationLease, Context, DeviceBuffer, DriverError, Event, Function, IntoResult, Module,
    RawDeviceBuffer, Stream, completion::retain_until_complete,
};
use std::ffi::c_void;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const GRAPH_COND_PTX: &str = include_str!("device/graph_cond.ptx");

/// Minimum CUDA driver version supporting conditional graph nodes (`12.4` = `12040`).
const MIN_CONDITIONAL_DRIVER_VERSION: i32 = 12040;

/// Owns a root `CUgraph` and synchronizes all driver calls touching the root graph or any of its
/// CUDA-owned conditional body graphs (CUDA `CUgraph` objects are not thread-safe).
struct GraphOwner {
    raw: sys::CUgraph,
    ctx: Arc<Context>,
    /// Serializes all `CUgraph` API calls across the root graph and sibling conditional bodies.
    lock: Mutex<()>,
    /// Retains `Event` handles referenced by event-record / event-wait nodes so they outlive
    /// `CUgraph` and any instantiated `GraphExec`.
    retained_events: Mutex<Vec<Arc<Event>>>,
    /// Conditional handles created on this root graph (`cuGraphConditionalHandleCreate`).
    owned_handles: Mutex<Vec<sys::CUgraphConditionalHandle>>,
    /// Device allocations (`(buffer, write)`) referenced by safe kernel nodes in this graph tree,
    /// deduplicated by `allocation_id()` so `GraphExec::launch` acquires one completion lease per
    /// allocation.
    retained_buffers: Mutex<Vec<(RawDeviceBuffer, bool)>>,
    /// CUDA modules backing `CUfunction`s added by safe kernel nodes in this graph tree.
    retained_modules: Mutex<Vec<Arc<Module>>>,
    /// True once any conditional node has been added to this graph tree (CUDA forbids using a
    /// graph containing conditional nodes as a child graph in `cuGraphAddChildGraphNode`).
    has_conditionals: AtomicBool,
    /// True while `CaptureGuard` has an active `cuStreamBeginCaptureToGraph` session on this
    /// graph tree, rejecting concurrent edits or instantiation from sibling handles.
    capturing: AtomicBool,
}

// SAFETY: `CUgraph` is a driver handle destroyed exclusively by this owner and serialized by `lock`.
unsafe impl Send for GraphOwner {}
// SAFETY: every `CUgraph` operation acquires `lock`, and `retained_events` is mutex-protected.
unsafe impl Sync for GraphOwner {}

impl GraphOwner {
    fn lock_graph(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_graph_idle(&self) -> Result<std::sync::MutexGuard<'_, ()>, DriverError> {
        let guard = self.lock_graph();
        if self.capturing.load(Ordering::Acquire) {
            return Err(invalid_value());
        }
        Ok(guard)
    }

    fn retain_event(&self, event: &Arc<Event>) {
        let mut guard = self
            .retained_events
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.push(event.clone());
    }

    fn snapshot_events(&self) -> Vec<Arc<Event>> {
        self.retained_events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn record_handle(&self, handle: sys::CUgraphConditionalHandle) {
        let mut guard = self.owned_handles.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(handle);
    }

    fn owns_handle(&self, handle: sys::CUgraphConditionalHandle) -> bool {
        self.owned_handles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&handle)
    }

    fn retain_buffer(&self, buf: &RawDeviceBuffer, write: bool) {
        let mut guard = self
            .retained_buffers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let id = buf.allocation_id();
        if let Some((_, existing_write)) = guard.iter_mut().find(|(b, _)| b.allocation_id() == id) {
            *existing_write |= write;
        } else {
            guard.push((buf.clone(), write));
        }
    }

    fn snapshot_buffers(&self) -> Vec<(RawDeviceBuffer, bool)> {
        self.retained_buffers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn retain_module(&self, module: &Arc<Module>) {
        let mut guard = self
            .retained_modules
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !guard.iter().any(|m| Arc::ptr_eq(m, module)) {
            guard.push(module.clone());
        }
    }

    fn snapshot_modules(&self) -> Arc<[Arc<Module>]> {
        self.retained_modules
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .into()
    }
}

impl Drop for GraphOwner {
    fn drop(&mut self) {
        let raw = self.raw;
        // SAFETY: `raw` is a live root `CUgraph` owned by this `GraphOwner`; all derived body
        // handles have dropped before `Arc<GraphOwner>` reaches zero.
        teardown(&self.ctx, || unsafe { sys::cuGraphDestroy(raw) });
    }
}

/// Opaque handle to a node inside a [`Graph`].
///
/// Layout-identical to `sys::CUgraphNode` (`#[repr(transparent)]`) so slices pass directly to CUDA
/// graph APIs with zero heap allocations.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GraphNode {
    raw: sys::CUgraphNode,
}

const _: () = assert!(size_of::<GraphNode>() == size_of::<sys::CUgraphNode>());
const _: () = assert!(align_of::<GraphNode>() == align_of::<sys::CUgraphNode>());

// SAFETY: `CUgraphNode` is an opaque driver handle valid for the lifetime of its owning `Graph`.
unsafe impl Send for GraphNode {}
// SAFETY: `CUgraphNode` is an immutable handle value.
unsafe impl Sync for GraphNode {}

impl GraphNode {
    /// Raw `CUgraphNode` handle.
    #[inline]
    pub fn raw(self) -> sys::CUgraphNode {
        self.raw
    }
}

#[inline]
fn deps_ptr(deps: &[GraphNode]) -> *const sys::CUgraphNode {
    if deps.is_empty() {
        std::ptr::null()
    } else {
        deps.as_ptr().cast::<sys::CUgraphNode>()
    }
}

/// Device-settable conditional handle (`CUgraphConditionalHandle`) bound to a [`Graph`].
///
/// Pass [`Self::raw`] as a kernel argument to a device kernel invoking `cudaGraphSetConditional`
/// to control `IF`, `IF-ELSE`, `WHILE`, or `SWITCH` execution entirely on the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ConditionalHandle {
    raw: sys::CUgraphConditionalHandle,
}

impl ConditionalHandle {
    /// Raw `CUgraphConditionalHandle` (`u64`) for passing into CUDA kernel parameter lists.
    #[inline]
    pub const fn raw(self) -> sys::CUgraphConditionalHandle {
        self.raw
    }
}

/// Control-flow kind for a CUDA Graph conditional node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConditionalType {
    /// Executes `bodies[0]` once if the condition is non-zero (CUDA 12.4+).
    If,
    /// Executes `bodies[0]` if non-zero, otherwise `bodies[1]` (CUDA 12.8+).
    IfElse,
    /// Executes `bodies[0]` repeatedly while the condition is non-zero (CUDA 12.4+).
    While,
    /// Executes `bodies[cond]` once if `cond < count`, else skips (CUDA 12.8+; `count >= 1`).
    Switch(u32),
}

impl ConditionalType {
    fn raw_and_size(self) -> Result<(sys::CUgraphConditionalNodeType, u32), DriverError> {
        match self {
            Self::If => Ok((
                sys::CUgraphConditionalNodeType_enum_CU_GRAPH_COND_TYPE_IF,
                1,
            )),
            Self::IfElse => Ok((
                sys::CUgraphConditionalNodeType_enum_CU_GRAPH_COND_TYPE_IF,
                2,
            )),
            Self::While => Ok((
                sys::CUgraphConditionalNodeType_enum_CU_GRAPH_COND_TYPE_WHILE,
                1,
            )),
            Self::Switch(count) => {
                if count == 0 {
                    return Err(invalid_value());
                }
                Ok((
                    sys::CUgraphConditionalNodeType_enum_CU_GRAPH_COND_TYPE_SWITCH,
                    count,
                ))
            }
        }
    }
}

/// Stream capture mode for [`Graph::begin_capture_to_graph`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CaptureMode {
    /// `CU_STREAM_CAPTURE_MODE_GLOBAL`.
    Global,
    /// `CU_STREAM_CAPTURE_MODE_THREAD_LOCAL`.
    ThreadLocal,
    /// `CU_STREAM_CAPTURE_MODE_RELAXED`.
    Relaxed,
}

impl CaptureMode {
    const fn raw(self) -> sys::CUstreamCaptureMode {
        match self {
            Self::Global => sys::CUstreamCaptureMode_enum_CU_STREAM_CAPTURE_MODE_GLOBAL,
            Self::ThreadLocal => sys::CUstreamCaptureMode_enum_CU_STREAM_CAPTURE_MODE_THREAD_LOCAL,
            Self::Relaxed => sys::CUstreamCaptureMode_enum_CU_STREAM_CAPTURE_MODE_RELAXED,
        }
    }
}

/// Result of [`GraphExec::update`] (`CUgraphExecUpdateResult`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GraphUpdateStatus {
    /// Update succeeded in place without re-instantiation.
    Success,
    /// Generic update error (`CU_GRAPH_EXEC_UPDATE_ERROR`).
    Error,
    /// Graph topology changed (`CU_GRAPH_EXEC_UPDATE_ERROR_TOPOLOGY_CHANGED`).
    TopologyChanged,
    /// A node changed type (`CU_GRAPH_EXEC_UPDATE_ERROR_NODE_TYPE_CHANGED`).
    NodeTypeChanged,
    /// A kernel node changed function (`CU_GRAPH_EXEC_UPDATE_ERROR_FUNCTION_CHANGED`).
    FunctionChanged,
    /// Node parameters changed in an unsupported way (`CU_GRAPH_EXEC_UPDATE_ERROR_PARAMETERS_CHANGED`).
    ParametersChanged,
    /// Update not supported for this node kind (`CU_GRAPH_EXEC_UPDATE_ERROR_NOT_SUPPORTED`).
    NotSupported,
    /// Unsupported function change (`CU_GRAPH_EXEC_UPDATE_ERROR_UNSUPPORTED_FUNCTION_CHANGE`).
    UnsupportedFunctionChange,
    /// Node attributes changed (`CU_GRAPH_EXEC_UPDATE_ERROR_ATTRIBUTES_CHANGED`).
    AttributesChanged,
    /// Unrecognized driver update status code.
    Other(sys::CUgraphExecUpdateResult),
}

impl GraphUpdateStatus {
    fn from_raw(raw: sys::CUgraphExecUpdateResult) -> Self {
        match raw {
            sys::CUgraphExecUpdateResult_enum_CU_GRAPH_EXEC_UPDATE_SUCCESS => Self::Success,
            sys::CUgraphExecUpdateResult_enum_CU_GRAPH_EXEC_UPDATE_ERROR => Self::Error,
            sys::CUgraphExecUpdateResult_enum_CU_GRAPH_EXEC_UPDATE_ERROR_TOPOLOGY_CHANGED => {
                Self::TopologyChanged
            }
            sys::CUgraphExecUpdateResult_enum_CU_GRAPH_EXEC_UPDATE_ERROR_NODE_TYPE_CHANGED => {
                Self::NodeTypeChanged
            }
            sys::CUgraphExecUpdateResult_enum_CU_GRAPH_EXEC_UPDATE_ERROR_FUNCTION_CHANGED => {
                Self::FunctionChanged
            }
            sys::CUgraphExecUpdateResult_enum_CU_GRAPH_EXEC_UPDATE_ERROR_PARAMETERS_CHANGED => {
                Self::ParametersChanged
            }
            sys::CUgraphExecUpdateResult_enum_CU_GRAPH_EXEC_UPDATE_ERROR_NOT_SUPPORTED => {
                Self::NotSupported
            }
            sys::CUgraphExecUpdateResult_enum_CU_GRAPH_EXEC_UPDATE_ERROR_UNSUPPORTED_FUNCTION_CHANGE => {
                Self::UnsupportedFunctionChange
            }
            sys::CUgraphExecUpdateResult_enum_CU_GRAPH_EXEC_UPDATE_ERROR_ATTRIBUTES_CHANGED => {
                Self::AttributesChanged
            }
            other => Self::Other(other),
        }
    }
}

/// Result of [`Graph::add_conditional_node`]: the created node and its CUDA-owned body graphs.
pub struct ConditionalNode {
    /// The conditional node handle inside the parent graph.
    pub node: GraphNode,
    /// Child body graphs owned by CUDA for the lifetime of the parent graph:
    /// - `If` / `While`: `[body]`
    /// - `IfElse`: `[then_body, else_body]`
    /// - `Switch(n)`: `[case_0, ..., case_{n-1}]`
    pub bodies: Vec<Graph>,
}

/// A CUDA graph template (`CUgraph`) that can be populated with nodes or stream capture and
/// instantiated into a [`GraphExec`].
///
/// `Graph` is `Send` and deliberately `!Sync` (`CUgraph` is not thread-safe; concurrent access
/// across sibling conditional body graphs is additionally serialized by `GraphOwner::lock`).
pub struct Graph {
    raw: sys::CUgraph,
    owner: Arc<GraphOwner>,
    is_conditional_body: bool,
    _not_sync: PhantomData<std::cell::Cell<()>>,
}

// SAFETY: `Graph` owns/borrows a `CUgraph` whose access is serialized by `GraphOwner::lock`.
unsafe impl Send for Graph {}

impl Graph {
    /// Creates an empty root CUDA graph (`cuGraphCreate`) associated with `ctx`.
    pub fn new(ctx: &Arc<Context>) -> Result<Self, DriverError> {
        ctx.bind_to_thread()?;
        let mut raw: sys::CUgraph = std::ptr::null_mut();
        // SAFETY: valid out-pointer and flags = 0.
        unsafe { sys::cuGraphCreate(&mut raw, 0) }.result()?;
        let owner = Arc::new(GraphOwner {
            raw,
            ctx: ctx.clone(),
            lock: Mutex::new(()),
            retained_events: Mutex::new(Vec::new()),
            owned_handles: Mutex::new(Vec::new()),
            retained_buffers: Mutex::new(Vec::new()),
            retained_modules: Mutex::new(Vec::new()),
            has_conditionals: AtomicBool::new(false),
            capturing: AtomicBool::new(false),
        });
        Ok(Self {
            raw,
            owner,
            is_conditional_body: false,
            _not_sync: PhantomData,
        })
    }

    /// Raw `CUgraph` handle.
    #[inline]
    pub fn raw(&self) -> sys::CUgraph {
        self.raw
    }

    /// Owning CUDA context.
    #[inline]
    pub fn context(&self) -> &Arc<Context> {
        &self.owner.ctx
    }

    /// Whether this handle represents a CUDA-owned conditional body graph (cannot be instantiated
    /// directly or contain event nodes).
    #[inline]
    pub fn is_conditional_body(&self) -> bool {
        self.is_conditional_body
    }

    /// Queries the current raw `CUcontext` after binding `self.owner.ctx`.
    fn current_cu_ctx(&self) -> Result<sys::CUcontext, DriverError> {
        self.owner.ctx.bind_to_thread()?;
        let mut cu_ctx: sys::CUcontext = std::ptr::null_mut();
        // SAFETY: valid out-pointer on the bound context.
        unsafe { sys::cuCtxGetCurrent(&mut cu_ctx) }.result()?;
        if cu_ctx.is_null() {
            return Err(invalid_value());
        }
        Ok(cu_ctx)
    }

    /// Adds an empty synchronization node (`cuGraphAddEmptyNode`).
    pub fn add_empty_node(&self, deps: &[GraphNode]) -> Result<GraphNode, DriverError> {
        let _guard = self.owner.lock_graph_idle()?;
        self.owner.ctx.bind_to_thread()?;
        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: `self.raw` is a live graph; `deps_ptr` is valid for `deps.len()` entries.
        unsafe { sys::cuGraphAddEmptyNode(&mut node, self.raw, deps_ptr(deps), deps.len()) }
            .result()?;
        Ok(GraphNode { raw: node })
    }

    /// Adds a child graph node (`cuGraphAddChildGraphNode`), cloning `child`'s current topology.
    ///
    /// Rejects cross-context graphs, self-nesting (same root `GraphOwner`), conditional body
    /// graphs, and graphs containing conditional nodes (per CUDA's child-graph constraints).
    pub fn add_child_graph_node(
        &self,
        deps: &[GraphNode],
        child: &Graph,
    ) -> Result<GraphNode, DriverError> {
        if !same_context(&self.owner.ctx, &child.owner.ctx)
            || Arc::ptr_eq(&self.owner, &child.owner)
            || child.is_conditional_body
            || child.owner.has_conditionals.load(Ordering::Acquire)
        {
            return Err(invalid_value());
        }
        // Acquire both graph locks in canonical pointer-address order to avoid deadlock.
        let self_addr = Arc::as_ptr(&self.owner) as usize;
        let child_addr = Arc::as_ptr(&child.owner) as usize;
        let (_g1, _g2) = if self_addr < child_addr {
            (self.owner.lock_graph(), child.owner.lock_graph())
        } else {
            (child.owner.lock_graph(), self.owner.lock_graph())
        };
        if self.owner.capturing.load(Ordering::Acquire)
            || child.owner.capturing.load(Ordering::Acquire)
        {
            return Err(invalid_value());
        }
        if child.owner.has_conditionals.load(Ordering::Acquire) {
            return Err(invalid_value());
        }
        self.owner.ctx.bind_to_thread()?;
        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: both `self.raw` and `child.raw` are live graphs on the same context and locked.
        unsafe {
            sys::cuGraphAddChildGraphNode(
                &mut node,
                self.raw,
                deps_ptr(deps),
                deps.len(),
                child.raw,
            )
        }
        .result()?;
        for ev in child.owner.snapshot_events() {
            self.owner.retain_event(&ev);
        }
        for (buf, write) in child.owner.snapshot_buffers() {
            self.owner.retain_buffer(&buf, write);
        }
        for module in child.owner.snapshot_modules().iter() {
            self.owner.retain_module(module);
        }
        Ok(GraphNode { raw: node })
    }

    /// Adds an event-record node (`cuGraphAddEventRecordNode`), retaining `event` for the
    /// lifetime of this graph and any [`GraphExec`] instantiated from it.
    ///
    /// Rejects conditional body graphs (disallowed by CUDA) and events from a different context.
    pub fn add_event_record_node(
        &self,
        deps: &[GraphNode],
        event: &Arc<Event>,
    ) -> Result<GraphNode, DriverError> {
        if self.is_conditional_body || !same_context(&self.owner.ctx, event.context()) {
            return Err(invalid_value());
        }
        let _guard = self.owner.lock_graph_idle()?;
        self.owner.ctx.bind_to_thread()?;
        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: `self.raw` is live and `event` is retained on `self.owner` before returning.
        unsafe {
            sys::cuGraphAddEventRecordNode(
                &mut node,
                self.raw,
                deps_ptr(deps),
                deps.len(),
                event.cu_event(),
            )
        }
        .result()?;
        self.owner.retain_event(event);
        Ok(GraphNode { raw: node })
    }

    /// Adds an event-wait node (`cuGraphAddEventWaitNode`), retaining `event` for the lifetime of
    /// this graph and any [`GraphExec`] instantiated from it.
    ///
    /// Rejects conditional body graphs (disallowed by CUDA).
    pub fn add_event_wait_node(
        &self,
        deps: &[GraphNode],
        event: &Arc<Event>,
    ) -> Result<GraphNode, DriverError> {
        if self.is_conditional_body {
            return Err(invalid_value());
        }
        let _guard = self.owner.lock_graph_idle()?;
        self.owner.ctx.bind_to_thread()?;
        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: `self.raw` is live and `event` is retained on `self.owner` before returning.
        unsafe {
            sys::cuGraphAddEventWaitNode(
                &mut node,
                self.raw,
                deps_ptr(deps),
                deps.len(),
                event.cu_event(),
            )
        }
        .result()?;
        self.owner.retain_event(event);
        Ok(GraphNode { raw: node })
    }

    /// Adds directed dependency edges `from[i] -> to[i]` (`cuGraphAddDependencies_v2`).
    pub fn add_dependencies(
        &self,
        from: &[GraphNode],
        to: &[GraphNode],
    ) -> Result<(), DriverError> {
        if from.len() != to.len() {
            return Err(invalid_value());
        }
        if from.is_empty() {
            return Ok(());
        }
        let _guard = self.owner.lock_graph_idle()?;
        self.owner.ctx.bind_to_thread()?;
        // SAFETY: `from` and `to` have equal non-zero length and `GraphNode` is repr(transparent).
        unsafe {
            sys::cuGraphAddDependencies_v2(
                self.raw,
                deps_ptr(from),
                deps_ptr(to),
                std::ptr::null(),
                from.len(),
            )
        }
        .result()
    }

    /// Creates a CUDA 12.4+ conditional handle (`cuGraphConditionalHandleCreate`) bound to this
    /// graph and context.
    ///
    /// Pass `Some(default_value)` to set `CU_GRAPH_COND_ASSIGN_DEFAULT` so the condition resets to
    /// `default_value` at the start of every graph execution; pass `None` if a predecessor kernel
    /// always initializes it before the conditional node executes.
    pub fn create_conditional_handle(
        &self,
        default_value: Option<u32>,
    ) -> Result<ConditionalHandle, DriverError> {
        let _guard = self.owner.lock_graph_idle()?;
        let cu_ctx = self.current_cu_ctx()?;
        let (val, flags) = match default_value {
            Some(v) => (v, sys::CU_GRAPH_COND_ASSIGN_DEFAULT),
            None => (0, 0),
        };
        let mut handle: sys::CUgraphConditionalHandle = 0;
        // SAFETY: `self.raw` and `cu_ctx` are live; `handle` is a valid out-pointer.
        unsafe { sys::cuGraphConditionalHandleCreate(&mut handle, self.raw, cu_ctx, val, flags) }
            .result()?;
        self.owner.record_handle(handle);
        Ok(ConditionalHandle { raw: handle })
    }

    /// Returns `true` if `handle` was created on this graph's root [`Graph`].
    #[inline]
    pub fn owns_conditional_handle(&self, handle: ConditionalHandle) -> bool {
        self.owner.owns_handle(handle.raw)
    }

    /// Adds a CUDA 12.4/12.8 conditional node (`CU_GRAPH_NODE_TYPE_CONDITIONAL`) via
    /// `cuGraphAddNode_v2`, returning the node handle and its CUDA-owned body [`Graph`]s.
    pub fn add_conditional_node(
        &self,
        deps: &[GraphNode],
        handle: ConditionalHandle,
        kind: ConditionalType,
    ) -> Result<ConditionalNode, DriverError> {
        if !self.owner.owns_handle(handle.raw) {
            return Err(invalid_value());
        }
        let _guard = self.owner.lock_graph_idle()?;
        let cu_ctx = self.current_cu_ctx()?;
        let (cond_type, size) = kind.raw_and_size()?;

        // SAFETY: zero-initialized `CUgraphNodeParams` satisfies all `reserved0/1/2 == 0` rules.
        let mut params: sys::CUgraphNodeParams = unsafe { std::mem::zeroed() };
        params.type_ = sys::CUgraphNodeType_enum_CU_GRAPH_NODE_TYPE_CONDITIONAL;
        params.__bindgen_anon_1.conditional = sys::CUDA_CONDITIONAL_NODE_PARAMS {
            handle: handle.raw,
            type_: cond_type,
            size,
            phGraph_out: std::ptr::null_mut(),
            ctx: cu_ctx,
        };

        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: `params` is properly initialized with `CU_GRAPH_NODE_TYPE_CONDITIONAL` and live
        // `self.raw` / `cu_ctx`. On success, CUDA populates `conditional.phGraph_out` with `size`
        // CUDA-owned body `CUgraph` handles valid for the lifetime of `self.owner`.
        unsafe {
            sys::cuGraphAddNode_v2(
                &mut node,
                self.raw,
                deps_ptr(deps),
                std::ptr::null(),
                deps.len(),
                &mut params,
            )
        }
        .result()?;

        self.owner.has_conditionals.store(true, Ordering::Release);

        // SAFETY: `conditional` is the active union member and `phGraph_out` points to `size`
        // valid `CUgraph` handles owned by CUDA for the lifetime of the root `GraphOwner`.
        let out_ptr = unsafe { params.__bindgen_anon_1.conditional.phGraph_out };
        if out_ptr.is_null() {
            return Err(invalid_value());
        }
        // SAFETY: `out_ptr` was validated non-null and holds `size` CUDA-owned body handles.
        let body_raws = unsafe { std::slice::from_raw_parts(out_ptr, size as usize) };
        let bodies = body_raws
            .iter()
            .map(|&raw| Graph {
                raw,
                owner: self.owner.clone(),
                is_conditional_body: true,
                _not_sync: PhantomData,
            })
            .collect();

        Ok(ConditionalNode {
            node: GraphNode { raw: node },
            bodies,
        })
    }

    /// Internal unlocked implementation of [`Self::add_kernel_node`]; caller must hold
    /// `self.owner.lock_graph_idle()`.
    unsafe fn add_kernel_node_locked(
        &self,
        deps: &[GraphNode],
        params: &sys::CUDA_KERNEL_NODE_PARAMS,
    ) -> Result<GraphNode, DriverError> {
        self.owner.ctx.bind_to_thread()?;
        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: upheld by caller contract.
        unsafe {
            sys::cuGraphAddKernelNode_v2(&mut node, self.raw, deps_ptr(deps), deps.len(), params)
        }
        .result()?;
        Ok(GraphNode { raw: node })
    }

    /// Adds a kernel node (`cuGraphAddKernelNode_v2`).
    ///
    /// # Safety
    ///
    /// `params` must name a valid `CUfunction` loaded in `self.context()`, and all kernel
    /// parameter pointers referenced by `params.kernelParams` / `params.extra` must match the
    /// kernel signature and refer to live allocations when the instantiated graph launches.
    pub unsafe fn add_kernel_node(
        &self,
        deps: &[GraphNode],
        params: &sys::CUDA_KERNEL_NODE_PARAMS,
    ) -> Result<GraphNode, DriverError> {
        let _guard = self.owner.lock_graph_idle()?;
        // SAFETY: `_guard` holds `self.owner.lock_graph_idle()`; caller upholds `params` contract.
        unsafe { self.add_kernel_node_locked(deps, params) }
    }

    /// Adds a 3D memcpy node (`cuGraphAddMemcpyNode`).
    ///
    /// # Safety
    ///
    /// Source and destination pointers and extents in `params` must be valid for the context
    /// whenever the instantiated graph executes.
    pub unsafe fn add_memcpy_node(
        &self,
        deps: &[GraphNode],
        params: &sys::CUDA_MEMCPY3D,
    ) -> Result<GraphNode, DriverError> {
        let _guard = self.owner.lock_graph_idle()?;
        let cu_ctx = self.current_cu_ctx()?;
        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: upheld by caller contract.
        unsafe {
            sys::cuGraphAddMemcpyNode(
                &mut node,
                self.raw,
                deps_ptr(deps),
                deps.len(),
                params,
                cu_ctx,
            )
        }
        .result()?;
        Ok(GraphNode { raw: node })
    }

    /// Adds a memset node (`cuGraphAddMemsetNode`).
    ///
    /// # Safety
    ///
    /// Destination pointer and extents in `params` must refer to valid writable device memory
    /// whenever the instantiated graph executes.
    pub unsafe fn add_memset_node(
        &self,
        deps: &[GraphNode],
        params: &sys::CUDA_MEMSET_NODE_PARAMS,
    ) -> Result<GraphNode, DriverError> {
        let _guard = self.owner.lock_graph_idle()?;
        let cu_ctx = self.current_cu_ctx()?;
        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: upheld by caller contract.
        unsafe {
            sys::cuGraphAddMemsetNode(
                &mut node,
                self.raw,
                deps_ptr(deps),
                deps.len(),
                params,
                cu_ctx,
            )
        }
        .result()?;
        Ok(GraphNode { raw: node })
    }

    /// Begins capturing stream operations directly into this graph (or conditional body graph) via
    /// `cuStreamBeginCaptureToGraph`.
    ///
    /// Borrows `&mut self` for the lifetime of [`CaptureGuard`] so this graph cannot be dropped,
    /// mutated, or instantiated while capture is active. `CaptureGuard` is `!Send` / `!Sync` so
    /// `cuStreamEndCapture` always executes on the capturing thread. Rejects the legacy default
    /// stream (`CU_STREAM_LEGACY`).
    pub fn begin_capture_to_graph<'s, 'g>(
        &'g mut self,
        stream: &'s Stream,
        deps: &[GraphNode],
        mode: CaptureMode,
    ) -> Result<CaptureGuard<'s, 'g>, DriverError> {
        if !same_context(&self.owner.ctx, stream.context()) || stream.cu_stream().is_null() {
            return Err(invalid_value());
        }
        let guard = self.owner.lock_graph_idle()?;
        self.owner.ctx.bind_to_thread()?;
        // SAFETY: `stream` is non-legacy and belongs to the same bound context as `self.raw`.
        unsafe {
            sys::cuStreamBeginCaptureToGraph(
                stream.cu_stream(),
                self.raw,
                deps_ptr(deps),
                std::ptr::null(),
                deps.len(),
                mode.raw(),
            )
        }
        .result()?;
        self.owner.capturing.store(true, Ordering::Release);
        drop(guard);
        Ok(CaptureGuard {
            stream,
            graph: self,
            active: true,
            _not_send_sync: PhantomData,
        })
    }

    /// Instantiates this root graph into an executable [`GraphExec`]
    /// (`cuGraphInstantiateWithFlags`).
    ///
    /// Rejects CUDA-owned conditional body graphs (`is_conditional_body() == true`).
    pub fn instantiate(&self) -> Result<GraphExec, DriverError> {
        if self.is_conditional_body {
            return Err(invalid_value());
        }
        let _guard = self.owner.lock_graph_idle()?;
        self.owner.ctx.bind_to_thread()?;
        let mut exec: sys::CUgraphExec = std::ptr::null_mut();
        // SAFETY: `self.raw` is a live root graph on the bound context.
        unsafe { sys::cuGraphInstantiateWithFlags(&mut exec, self.raw, 0) }.result()?;
        Ok(GraphExec {
            raw: exec,
            ctx: self.owner.ctx.clone(),
            _retained_events: self.owner.snapshot_events(),
            retained_buffers: self.owner.snapshot_buffers(),
            retained_modules: self.owner.snapshot_modules(),
            _not_sync: PhantomData,
        })
    }
}

/// RAII guard for an active `cuStreamBeginCaptureToGraph` session (`!Send` and `!Sync`).
pub struct CaptureGuard<'s, 'g> {
    stream: &'s Stream,
    graph: &'g mut Graph,
    active: bool,
    _not_send_sync: PhantomData<*const ()>,
}

impl CaptureGuard<'_, '_> {
    /// Ends stream capture even if the context has a pending driver error.
    /// Returns the first error, consuming it just like a regular context operation.
    pub fn end(mut self) -> Result<(), DriverError> {
        self.finish()
    }

    fn finish(&mut self) -> Result<(), DriverError> {
        let _guard = self.graph.owner.lock_graph();
        // Once attempted, end must not be repeated even if binding or ending fails.
        self.active = false;
        // bind_to_thread checks the sticky error before binding. Preserve it
        // separately so it cannot prevent the matching cuStreamEndCapture.
        let pending = self.graph.owner.ctx.check_err();
        if let Err(error) = self.graph.owner.ctx.bind_to_thread() {
            // Keep `capturing` set: `cuStreamEndCapture` never ran, so sibling `Graph` handles
            // must remain blocked from mutating or instantiating an actively capturing graph.
            return pending.and(Err(error));
        }
        let mut out_graph: sys::CUgraph = std::ptr::null_mut();
        // SAFETY: `self.stream` is actively capturing into `self.graph` on this thread.
        let ended = unsafe { sys::cuStreamEndCapture(self.stream.cu_stream(), &mut out_graph) };
        self.graph.owner.capturing.store(false, Ordering::Release);
        pending.and(ended.result())
    }
}

impl Drop for CaptureGuard<'_, '_> {
    fn drop(&mut self) {
        if self.active {
            let result = self.finish();
            self.graph.owner.ctx.record_err(result);
        }
    }
}

/// An instantiated, launchable CUDA graph (`CUgraphExec`).
///
/// `GraphExec` is `Send` and deliberately `!Sync` (`CUgraphExec` is not thread-safe in CUDA).
pub struct GraphExec {
    raw: sys::CUgraphExec,
    ctx: Arc<Context>,
    _retained_events: Vec<Arc<Event>>,
    retained_buffers: Vec<(RawDeviceBuffer, bool)>,
    retained_modules: Arc<[Arc<Module>]>,
    _not_sync: PhantomData<std::cell::Cell<()>>,
}

// SAFETY: `CUgraphExec` is an owned driver handle; `!Sync` prevents concurrent cross-thread use.
unsafe impl Send for GraphExec {}

impl GraphExec {
    /// Raw `CUgraphExec` handle.
    #[inline]
    pub fn raw(&self) -> sys::CUgraphExec {
        self.raw
    }

    /// Owning CUDA context.
    #[inline]
    pub fn context(&self) -> &Arc<Context> {
        &self.ctx
    }

    /// Pre-uploads the executable graph onto `stream` (`cuGraphUpload`) to avoid first-launch
    /// upload latency on latency-critical streams.
    pub fn upload(&self, stream: &Stream) -> Result<(), DriverError> {
        if !same_context(&self.ctx, stream.context()) {
            return Err(invalid_value());
        }
        self.ctx.bind_to_thread()?;
        // SAFETY: `self.raw` and `stream` belong to the same bound context; `!Sync` ensures
        // single-thread access.
        unsafe { sys::cuGraphUpload(self.raw, stream.cu_stream()) }.result()
    }

    /// Launches the executable graph on `stream` (`cuGraphLaunch`).
    ///
    /// When the graph contains safe kernel nodes added through [`SlotPredicateKernels`], acquires
    /// completion-bound `AllocationLease`s on `stream` for every referenced device buffer and
    /// retains the backing PTX module(s) until `stream` completes.
    pub fn launch(&self, stream: &Stream) -> Result<(), DriverError> {
        if !same_context(&self.ctx, stream.context()) {
            return Err(invalid_value());
        }
        if self.retained_buffers.is_empty() && self.retained_modules.is_empty() {
            self.ctx.bind_to_thread()?;
            // SAFETY: `self.raw` and `stream` belong to the same bound context; `!Sync` ensures
            // single-thread access.
            return unsafe { sys::cuGraphLaunch(self.raw, stream.cu_stream()) }.result();
        }

        let mut leases = smallvec::SmallVec::<[AllocationLease; 8]>::new();
        for (buf, write) in &self.retained_buffers {
            leases.push(buf.acquire(stream, *write, false)?);
        }
        self.ctx.bind_to_thread()?;
        // SAFETY: `self.raw` and `stream` belong to the same bound context; `!Sync` ensures
        // single-thread access, and all retained device buffers hold active leases on `stream`.
        let submitted = unsafe { sys::cuGraphLaunch(self.raw, stream.cu_stream()) }.result();
        let mut retained = Ok(());
        for lease in leases {
            if let Err(err) = lease.retain_until_complete(stream) {
                retained = retained.and(Err(err));
            }
        }
        if !self.retained_modules.is_empty()
            && let Err(err) = retain_until_complete(self.retained_modules.clone(), stream)
        {
            retained = retained.and(Err(err));
        }
        submitted.and(retained)
    }

    /// Attempts an in-place update from root `graph` (`cuGraphExecUpdate_v2`) without
    /// re-instantiating.
    ///
    /// Returns `Ok(GraphUpdateStatus::Success)` if updated in place, `Ok(status)` when CUDA
    /// reports `CUDA_ERROR_GRAPH_EXEC_UPDATE_FAILURE` with a specific constraint reason, or
    /// `Err(DriverError)` for any other driver error.
    pub fn update(&mut self, graph: &Graph) -> Result<GraphUpdateStatus, DriverError> {
        if graph.is_conditional_body || !same_context(&self.ctx, &graph.owner.ctx) {
            return Err(invalid_value());
        }
        let _guard = graph.owner.lock_graph_idle()?;
        self.ctx.bind_to_thread()?;
        // SAFETY: zeroed output struct filled by `cuGraphExecUpdate_v2`.
        let mut info: sys::CUgraphExecUpdateResultInfo = unsafe { std::mem::zeroed() };
        // SAFETY: `self.raw` and `graph.raw` belong to the same bound context.
        let res = unsafe { sys::cuGraphExecUpdate_v2(self.raw, graph.raw, &mut info) }.result();
        match res {
            Ok(()) => {
                self._retained_events = graph.owner.snapshot_events();
                self.retained_buffers = graph.owner.snapshot_buffers();
                self.retained_modules = graph.owner.snapshot_modules();
                Ok(GraphUpdateStatus::from_raw(info.result))
            }
            Err(DriverError(sys::cudaError_enum_CUDA_ERROR_GRAPH_EXEC_UPDATE_FAILURE))
                if info.result
                    != sys::CUgraphExecUpdateResult_enum_CU_GRAPH_EXEC_UPDATE_SUCCESS =>
            {
                Ok(GraphUpdateStatus::from_raw(info.result))
            }
            Err(e) => Err(e),
        }
    }
}

impl Drop for GraphExec {
    fn drop(&mut self) {
        let raw = self.raw;
        // SAFETY: owned `CUgraphExec` destroyed on drop before `_retained_events`,
        // `retained_buffers`, and `retained_modules` drop.
        teardown(&self.ctx, || unsafe { sys::cuGraphExecDestroy(raw) });
    }
}

/// How [`SlotPredicateKernels`] maps a device `u32` word into `cudaGraphSetConditional`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PredicateMode {
    /// Forwards the exact `u32` slot value (`0` = false / case 0; non-zero = true for `IF`,
    /// `IF-ELSE`, and `WHILE`, or 0-based case selector for `SWITCH`).
    #[default]
    RawU32,
    /// Normalizes the `u32` slot value to `1` when non-zero and `0` when zero.
    NonZeroBool,
}

/// Preloaded CUDA 12.4+ device kernels for setting conditional graph handles from device `u32`
/// slots and executing host-free countdown + accumulator loop steps inside conditional bodies.
///
/// Every node added through [`SlotPredicateKernels`] validates context identity, root-graph
/// [`ConditionalHandle`] ownership, 4-byte alignment, byte bounds, and operand non-overlap before
/// calling `cuGraphAddKernelNode_v2`, and registers completion-bound buffer and module leases on
/// the owning [`Graph`] / [`GraphExec`].
#[derive(Clone)]
pub struct SlotPredicateKernels {
    ctx: Arc<Context>,
    module: Arc<Module>,
    set_raw_u32: Function,
    set_nonzero_u32: Function,
    countdown_acc_u32: Function,
    countdown_acc_f32: Function,
    add_u32: Function,
}

impl SlotPredicateKernels {
    /// Loads the embedded conditional-graph helper PTX module on `ctx`.
    ///
    /// Requires an installed CUDA driver supporting CUDA 12.4 or newer (`version >= 12040`),
    /// returning `CUDA_ERROR_NOT_SUPPORTED` on older drivers.
    pub fn new(ctx: &Arc<Context>) -> Result<Self, DriverError> {
        if crate::driver::version()? < MIN_CONDITIONAL_DRIVER_VERSION {
            return Err(DriverError(sys::cudaError_enum_CUDA_ERROR_NOT_SUPPORTED));
        }
        let module = ctx.load_module_from_ptx_src(GRAPH_COND_PTX)?;
        let set_raw_u32 = module.load_function("nv_graph_set_conditional_u32")?;
        let set_nonzero_u32 = module.load_function("nv_graph_set_conditional_nonzero_u32")?;
        let countdown_acc_u32 = module.load_function("nv_graph_countdown_acc_u32")?;
        let countdown_acc_f32 = module.load_function("nv_graph_countdown_acc_f32")?;
        let add_u32 = module.load_function("nv_graph_add_u32")?;
        Ok(Self {
            ctx: ctx.clone(),
            module,
            set_raw_u32,
            set_nonzero_u32,
            countdown_acc_u32,
            countdown_acc_f32,
            add_u32,
        })
    }

    /// Owning CUDA context.
    #[inline]
    pub fn context(&self) -> &Arc<Context> {
        &self.ctx
    }

    /// Embedded PTX source for the conditional-graph helper kernels (`.version 8.4`, `sm_86`).
    #[inline]
    pub const fn ptx_source() -> &'static str {
        GRAPH_COND_PTX
    }

    fn resolve_word_addr<T>(
        &self,
        graph: &Graph,
        buf: &DeviceBuffer<T>,
        byte_offset: usize,
    ) -> Result<u64, DriverError> {
        if !same_context(&self.ctx, graph.context()) || !same_context(&self.ctx, buf.context()) {
            return Err(DriverError(sys::cudaError_enum_CUDA_ERROR_INVALID_CONTEXT));
        }
        let end = byte_offset
            .checked_add(size_of::<u32>())
            .ok_or_else(invalid_value)?;
        if end > buf.num_bytes() {
            return Err(invalid_value());
        }
        let addr = buf
            .cu_deviceptr()
            .checked_add(byte_offset as u64)
            .ok_or_else(invalid_value)?;
        if addr == 0 || !addr.is_multiple_of(align_of::<u32>() as u64) {
            return Err(invalid_value());
        }
        Ok(addr)
    }

    fn check_disjoint_words(addr_a: u64, addr_b: u64) -> Result<(), DriverError> {
        let end_a = addr_a
            .checked_add(size_of::<u32>() as u64)
            .ok_or_else(invalid_value)?;
        let end_b = addr_b
            .checked_add(size_of::<u32>() as u64)
            .ok_or_else(invalid_value)?;
        if end_a <= addr_b || end_b <= addr_a {
            Ok(())
        } else {
            Err(invalid_value())
        }
    }

    fn word_to_bytes(word_index: usize) -> Result<usize, DriverError> {
        word_index
            .checked_mul(size_of::<u32>())
            .ok_or_else(invalid_value)
    }

    fn add_1thread_node(
        &self,
        graph: &Graph,
        deps: &[GraphNode],
        func: &Function,
        kernel_params: &mut [*mut c_void],
        buffers: &[(&RawDeviceBuffer, bool)],
    ) -> Result<GraphNode, DriverError> {
        // SAFETY: `self.module` owns `func` and is retained on `graph.owner` immediately below so
        // `func` outlives both `graph` and any `GraphExec` instantiated from it.
        let raw_func = unsafe { func.cu_function() };
        let params = sys::CUDA_KERNEL_NODE_PARAMS {
            func: raw_func,
            gridDimX: 1,
            gridDimY: 1,
            gridDimZ: 1,
            blockDimX: 1,
            blockDimY: 1,
            blockDimZ: 1,
            sharedMemBytes: 0,
            kernelParams: kernel_params.as_mut_ptr(),
            extra: std::ptr::null_mut(),
            kern: std::ptr::null_mut(),
            ctx: std::ptr::null_mut(),
        };
        // Hold `lock_graph_idle` across both node insertion and module/buffer retention so a
        // concurrent `Graph::instantiate()` or `GraphExec::update()` cannot observe the new
        // kernel node before its backing `Module` and `RawDeviceBuffer`s are recorded in
        // `graph.owner` (lock order: `owner.lock` -> `owner.retained_*`).
        let _guard = graph.owner.lock_graph_idle()?;
        // SAFETY: `_guard` holds `graph.owner.lock_graph_idle()`, `raw_func` belongs to
        // `self.ctx == graph.context()`, `kernel_params` matches the exact PTX entry signature
        // and is copied by `cuGraphAddKernelNode_v2` before return, and every referenced
        // allocation is retained on `graph.owner` before releasing `_guard`.
        let node = unsafe { graph.add_kernel_node_locked(deps, &params) }?;
        graph.owner.retain_module(&self.module);
        for &(buf, write) in buffers {
            graph.owner.retain_buffer(buf, write);
        }
        Ok(node)
    }

    /// Adds a 1-thread kernel node to `graph` (root or conditional body) that reads the 4-byte
    /// aligned `u32` word at `byte_offset` inside `slot_buf` and invokes
    /// `cudaGraphSetConditional(handle, value)` according to `mode`.
    pub fn add_set_conditional_bytes_node<T>(
        &self,
        graph: &Graph,
        deps: &[GraphNode],
        handle: ConditionalHandle,
        slot_buf: &DeviceBuffer<T>,
        byte_offset: usize,
        mode: PredicateMode,
    ) -> Result<GraphNode, DriverError> {
        if !graph.owns_conditional_handle(handle) {
            return Err(invalid_value());
        }
        let mut raw_handle = handle.raw();
        let mut slot_ptr = self.resolve_word_addr(graph, slot_buf, byte_offset)?;
        let func = match mode {
            PredicateMode::RawU32 => &self.set_raw_u32,
            PredicateMode::NonZeroBool => &self.set_nonzero_u32,
        };
        let mut args: [*mut c_void; 2] = [
            (&raw mut raw_handle).cast::<c_void>(),
            (&raw mut slot_ptr).cast::<c_void>(),
        ];
        self.add_1thread_node(graph, deps, func, &mut args, &[(slot_buf.storage(), false)])
    }

    /// Convenience wrapper around [`Self::add_set_conditional_bytes_node`] indexing `words` by
    /// `u32` element index (`word_index`).
    pub fn add_set_conditional_u32_node(
        &self,
        graph: &Graph,
        deps: &[GraphNode],
        handle: ConditionalHandle,
        words: &DeviceBuffer<u32>,
        word_index: usize,
        mode: PredicateMode,
    ) -> Result<GraphNode, DriverError> {
        let byte_offset = Self::word_to_bytes(word_index)?;
        self.add_set_conditional_bytes_node(graph, deps, handle, words, byte_offset, mode)
    }

    /// Adds a 1-thread kernel node that decrements the `u32` loop counter at `counter_byte_offset`
    /// when `> 0` and adds `step` to the `u32` accumulator at `acc_byte_offset` (`*acc += step`).
    ///
    /// Rejects overlapping 4-byte `counter` and `acc` ranges (even within the same arena buffer).
    #[expect(
        clippy::too_many_arguments,
        reason = "two byte-addressed device buffers (counter + accumulator), dependencies, and step"
    )]
    pub fn add_countdown_acc_u32_bytes_node<C, A>(
        &self,
        graph: &Graph,
        deps: &[GraphNode],
        counter_buf: &DeviceBuffer<C>,
        counter_byte_offset: usize,
        acc_buf: &DeviceBuffer<A>,
        acc_byte_offset: usize,
        mut step: u32,
    ) -> Result<GraphNode, DriverError> {
        let mut counter_ptr = self.resolve_word_addr(graph, counter_buf, counter_byte_offset)?;
        let mut acc_ptr = self.resolve_word_addr(graph, acc_buf, acc_byte_offset)?;
        Self::check_disjoint_words(counter_ptr, acc_ptr)?;
        let mut args: [*mut c_void; 3] = [
            (&raw mut counter_ptr).cast::<c_void>(),
            (&raw mut acc_ptr).cast::<c_void>(),
            (&raw mut step).cast::<c_void>(),
        ];
        self.add_1thread_node(
            graph,
            deps,
            &self.countdown_acc_u32,
            &mut args,
            &[(counter_buf.storage(), true), (acc_buf.storage(), true)],
        )
    }

    /// Convenience wrapper around [`Self::add_countdown_acc_u32_bytes_node`] indexing `u32`
    /// buffers by element index.
    #[expect(
        clippy::too_many_arguments,
        reason = "two word-indexed device buffers (counter + accumulator), dependencies, and step"
    )]
    pub fn add_countdown_acc_u32_node(
        &self,
        graph: &Graph,
        deps: &[GraphNode],
        counter: &DeviceBuffer<u32>,
        counter_word: usize,
        acc: &DeviceBuffer<u32>,
        acc_word: usize,
        step: u32,
    ) -> Result<GraphNode, DriverError> {
        self.add_countdown_acc_u32_bytes_node(
            graph,
            deps,
            counter,
            Self::word_to_bytes(counter_word)?,
            acc,
            Self::word_to_bytes(acc_word)?,
            step,
        )
    }

    /// Adds a 1-thread kernel node that decrements the `u32` loop counter at `counter_byte_offset`
    /// when `> 0` and adds finite `step` to the `f32` accumulator at `acc_byte_offset`.
    ///
    /// Rejects non-finite `step` (`NaN` / `Inf`) and overlapping 4-byte `counter` and `acc` ranges.
    #[expect(
        clippy::too_many_arguments,
        reason = "two byte-addressed device buffers (counter + f32 accumulator), dependencies, and step"
    )]
    pub fn add_countdown_acc_f32_bytes_node<C, A>(
        &self,
        graph: &Graph,
        deps: &[GraphNode],
        counter_buf: &DeviceBuffer<C>,
        counter_byte_offset: usize,
        acc_buf: &DeviceBuffer<A>,
        acc_byte_offset: usize,
        mut step: f32,
    ) -> Result<GraphNode, DriverError> {
        if !step.is_finite() {
            return Err(invalid_value());
        }
        let mut counter_ptr = self.resolve_word_addr(graph, counter_buf, counter_byte_offset)?;
        let mut acc_ptr = self.resolve_word_addr(graph, acc_buf, acc_byte_offset)?;
        Self::check_disjoint_words(counter_ptr, acc_ptr)?;
        let mut args: [*mut c_void; 3] = [
            (&raw mut counter_ptr).cast::<c_void>(),
            (&raw mut acc_ptr).cast::<c_void>(),
            (&raw mut step).cast::<c_void>(),
        ];
        self.add_1thread_node(
            graph,
            deps,
            &self.countdown_acc_f32,
            &mut args,
            &[(counter_buf.storage(), true), (acc_buf.storage(), true)],
        )
    }

    /// Convenience wrapper around [`Self::add_countdown_acc_f32_bytes_node`] indexing `counter`
    /// and `acc` by `u32` / `f32` element index.
    #[expect(
        clippy::too_many_arguments,
        reason = "two word-indexed device buffers (counter + f32 accumulator), dependencies, and step"
    )]
    pub fn add_countdown_acc_f32_node(
        &self,
        graph: &Graph,
        deps: &[GraphNode],
        counter: &DeviceBuffer<u32>,
        counter_word: usize,
        acc: &DeviceBuffer<f32>,
        acc_word: usize,
        step: f32,
    ) -> Result<GraphNode, DriverError> {
        self.add_countdown_acc_f32_bytes_node(
            graph,
            deps,
            counter,
            Self::word_to_bytes(counter_word)?,
            acc,
            Self::word_to_bytes(acc_word)?,
            step,
        )
    }

    /// Adds a 1-thread kernel node that adds `delta` to the 4-byte aligned `u32` word at
    /// `byte_offset` inside `dst_buf` (`*dst += delta`).
    pub fn add_accumulate_u32_bytes_node<T>(
        &self,
        graph: &Graph,
        deps: &[GraphNode],
        dst_buf: &DeviceBuffer<T>,
        byte_offset: usize,
        mut delta: u32,
    ) -> Result<GraphNode, DriverError> {
        let mut dst_ptr = self.resolve_word_addr(graph, dst_buf, byte_offset)?;
        let mut args: [*mut c_void; 2] = [
            (&raw mut dst_ptr).cast::<c_void>(),
            (&raw mut delta).cast::<c_void>(),
        ];
        self.add_1thread_node(
            graph,
            deps,
            &self.add_u32,
            &mut args,
            &[(dst_buf.storage(), true)],
        )
    }

    /// Convenience wrapper around [`Self::add_accumulate_u32_bytes_node`] indexing `dst` by `u32`
    /// element index.
    pub fn add_accumulate_u32_node(
        &self,
        graph: &Graph,
        deps: &[GraphNode],
        dst: &DeviceBuffer<u32>,
        word_index: usize,
        delta: u32,
    ) -> Result<GraphNode, DriverError> {
        self.add_accumulate_u32_bytes_node(
            graph,
            deps,
            dst,
            Self::word_to_bytes(word_index)?,
            delta,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_zero_rejected_and_ptx_declares_8_4() {
        assert!(ConditionalType::Switch(0).raw_and_size().is_err());
        assert_eq!(ConditionalType::If.raw_and_size().unwrap().1, 1);
        assert_eq!(ConditionalType::IfElse.raw_and_size().unwrap().1, 2);
        assert_eq!(ConditionalType::While.raw_and_size().unwrap().1, 1);
        assert_eq!(ConditionalType::Switch(4).raw_and_size().unwrap().1, 4);
        assert!(SlotPredicateKernels::ptx_source().contains(".version 8.4"));
        assert!(SlotPredicateKernels::ptx_source().contains(".target sm_86"));
    }

    #[test]
    fn disjoint_word_validator_rejects_overlap_and_overflow() {
        assert!(SlotPredicateKernels::check_disjoint_words(0x1000, 0x1004).is_ok());
        assert!(SlotPredicateKernels::check_disjoint_words(0x1004, 0x1000).is_ok());
        assert!(SlotPredicateKernels::check_disjoint_words(0x1000, 0x1000).is_err());
        assert!(SlotPredicateKernels::check_disjoint_words(0x1000, 0x1002).is_err());
        assert!(SlotPredicateKernels::check_disjoint_words(u64::MAX - 2, 0x1000).is_err());
    }

    #[test]
    #[ignore = "requires CUDA 12.4+ GPU"]
    fn gpu_capture_finishes_despite_pending_context_error() {
        let ctx = Context::new(0).expect("CUDA context");
        let stream = ctx.new_stream().expect("CUDA stream");
        let injected = DriverError(sys::cudaError_enum_CUDA_ERROR_OUT_OF_MEMORY);
        for explicit in [true, false] {
            let mut graph = Graph::new(&ctx).unwrap();
            let capture = graph
                .begin_capture_to_graph(&stream, &[], CaptureMode::Relaxed)
                .unwrap();
            ctx.record_err::<()>(Err(injected));
            if explicit {
                assert_eq!(capture.end(), Err(injected));
            } else {
                drop(capture);
                assert_eq!(ctx.check_err(), Err(injected));
            }
            ctx.check_err().expect("the error must surface only once");
            // The old guard consumed the error but left this stream capturing.
            graph
                .begin_capture_to_graph(&stream, &[], CaptureMode::Relaxed)
                .expect("stream must accept another capture")
                .end()
                .unwrap();
            stream.synchronize().unwrap();
        }
    }

    #[test]
    #[ignore = "requires CUDA 12.4+ GPU"]
    fn gpu_empty_and_conditional_graph_smoke() {
        let ctx = Context::new(0).expect("CUDA context 0");
        let stream = ctx.new_stream().expect("CUDA stream");

        let g = Graph::new(&ctx).expect("create graph");
        assert!(!g.is_conditional_body());
        let start = g.add_empty_node(&[]).expect("empty node");
        let handle = g
            .create_conditional_handle(Some(1))
            .expect("create conditional handle");
        let cond = g
            .add_conditional_node(&[start], handle, ConditionalType::If)
            .expect("add IF conditional node");
        assert_eq!(cond.bodies.len(), 1);
        assert!(cond.bodies[0].is_conditional_body());
        assert!(cond.bodies[0].instantiate().is_err());
        let _body_node = cond.bodies[0].add_empty_node(&[]).expect("body empty node");

        let exec = g.instantiate().expect("instantiate conditional graph");
        exec.upload(&stream).expect("upload");
        exec.launch(&stream).expect("launch");
        stream.synchronize().expect("sync");
    }

    #[test]
    #[ignore = "requires CUDA 12.4+ GPU"]
    fn gpu_slot_predicate_rejects_bad_offsets_overlap_nan_and_foreign_handle() {
        let ctx = Context::new(0).expect("CUDA context 0");
        let stream = ctx.new_stream().expect("CUDA stream");
        let kernels = SlotPredicateKernels::new(&ctx).expect("load conditional PTX");

        let g1 = Graph::new(&ctx).expect("graph 1");
        let g2 = Graph::new(&ctx).expect("graph 2");
        let h1 = g1.create_conditional_handle(Some(0)).expect("handle 1");
        assert!(g1.owns_conditional_handle(h1));
        assert!(!g2.owns_conditional_handle(h1));
        assert!(
            g2.add_conditional_node(&[], h1, ConditionalType::If)
                .is_err()
        );

        let bytes = DeviceBuffer::<u8>::zeroed(&stream, 16).expect("16 B buffer");
        let fbuf = DeviceBuffer::<f32>::zeroed(&stream, 2).expect("f32 buffer");
        // Foreign graph handle rejected.
        assert!(
            kernels
                .add_set_conditional_bytes_node(&g2, &[], h1, &bytes, 0, PredicateMode::RawU32)
                .is_err()
        );
        // Misaligned byte offset rejected.
        assert!(
            kernels
                .add_set_conditional_bytes_node(&g1, &[], h1, &bytes, 2, PredicateMode::RawU32)
                .is_err()
        );
        // Out-of-bounds byte offset rejected.
        assert!(
            kernels
                .add_set_conditional_bytes_node(&g1, &[], h1, &bytes, 16, PredicateMode::RawU32)
                .is_err()
        );
        // Overlapping counter and accumulator in same buffer rejected.
        assert!(
            kernels
                .add_countdown_acc_u32_bytes_node(&g1, &[], &bytes, 4, &bytes, 4, 1)
                .is_err()
        );
        // Non-finite f32 step rejected.
        assert!(
            kernels
                .add_countdown_acc_f32_bytes_node(&g1, &[], &bytes, 0, &fbuf, 0, f32::NAN)
                .is_err()
        );
        assert!(
            kernels
                .add_countdown_acc_f32_bytes_node(&g1, &[], &bytes, 0, &fbuf, 0, f32::INFINITY)
                .is_err()
        );
    }

    #[test]
    #[ignore = "requires CUDA 12.4+ GPU"]
    fn gpu_dynamic_while_terminates_in_five_iterations_without_host_intervention() {
        let ctx = Context::new(0).expect("CUDA context 0");
        let stream = ctx.new_stream().expect("CUDA stream");
        let kernels = SlotPredicateKernels::new(&ctx).expect("load conditional PTX");

        // `[counter, u32_acc, post_loop_marker]` in one persistent buffer plus an f32 accumulator.
        let mut state = DeviceBuffer::<u32>::from_host(&stream, &[5, 0, 0]).expect("state u32");
        let acc_f32 = DeviceBuffer::<f32>::from_host(&stream, &[0.0]).expect("acc f32");

        let g = Graph::new(&ctx).expect("create root graph");
        let handle = g.create_conditional_handle(Some(0)).expect("while handle");
        let entry = kernels
            .add_set_conditional_u32_node(&g, &[], handle, &state, 0, PredicateMode::RawU32)
            .expect("entry predicate");
        let cond = g
            .add_conditional_node(&[entry], handle, ConditionalType::While)
            .expect("while node");
        let body = &cond.bodies[0];
        let step_u32 = kernels
            .add_countdown_acc_u32_node(body, &[], &state, 0, &state, 1, 7)
            .expect("u32 countdown +7");
        // Secondary f32 accumulator updated in the same iteration without touching counter again:
        // use a separate dummy zero counter word? Even cleaner: test a second WHILE or test
        // `add_accumulate_u32_node` inside the body so each iteration increments u32_acc by 7 + 3 = 10.
        let step_extra = kernels
            .add_accumulate_u32_node(body, &[step_u32], &state, 1, 3)
            .expect("body +3");
        let _back_edge = kernels
            .add_set_conditional_u32_node(
                body,
                &[step_extra],
                handle,
                &state,
                0,
                PredicateMode::RawU32,
            )
            .expect("back-edge predicate");
        let _tail = kernels
            .add_accumulate_u32_node(&g, &[cond.node], &state, 2, 1)
            .expect("post-while tail");

        let exec = g.instantiate().expect("instantiate WHILE graph");
        exec.upload(&stream).expect("upload WHILE graph");

        // Launch 1: counter starts at 5 -> executes 5 iterations on GPU -> counter=0, acc=50, tail=1.
        exec.launch(&stream).expect("launch 5-iter WHILE");
        assert_eq!(state.to_host_vec(&stream).expect("readback 1"), [0, 50, 1]);

        // Launch 2: counter is now 0 -> 0 iterations on GPU (zero graph recompile!) -> counter=0, acc=50, tail=2.
        exec.launch(&stream).expect("launch 0-iter WHILE");
        assert_eq!(state.to_host_vec(&stream).expect("readback 2"), [0, 50, 2]);

        // Launch 3: write counter = 3 on stream without recompiling -> 3 more iterations -> counter=0, acc=80, tail=3.
        state
            .copy_from_host(&stream, &[3, 50, 2])
            .expect("reload counter=3 on stream");
        exec.launch(&stream).expect("launch 3-iter WHILE");
        assert_eq!(state.to_host_vec(&stream).expect("readback 3"), [0, 80, 3]);

        // Also verify f32 countdown + caller buffer drop before launch (`GraphExec` retains leases).
        let g_f32 = Graph::new(&ctx).expect("f32 while graph");
        let h_f32 = g_f32
            .create_conditional_handle(Some(0))
            .expect("f32 while handle");
        let exec_f32 = {
            let temp_counter =
                DeviceBuffer::<u32>::from_host(&stream, &[4]).expect("ephemeral counter");
            let e = kernels
                .add_set_conditional_u32_node(
                    &g_f32,
                    &[],
                    h_f32,
                    &temp_counter,
                    0,
                    PredicateMode::NonZeroBool,
                )
                .expect("f32 entry");
            let c = g_f32
                .add_conditional_node(&[e], h_f32, ConditionalType::While)
                .expect("f32 while");
            let s = kernels
                .add_countdown_acc_f32_node(&c.bodies[0], &[], &temp_counter, 0, &acc_f32, 0, 1.5)
                .expect("f32 step");
            let _b = kernels
                .add_set_conditional_u32_node(
                    &c.bodies[0],
                    &[s],
                    h_f32,
                    &temp_counter,
                    0,
                    PredicateMode::NonZeroBool,
                )
                .expect("f32 back-edge");
            g_f32.instantiate().expect("instantiate f32 while")
        }; // `temp_counter` dropped here; `exec_f32` retains its `RawDeviceBuffer` allocation!
        exec_f32.launch(&stream).expect("launch after caller drop");
        assert_eq!(acc_f32.to_host_vec(&stream).expect("f32 readback"), [6.0]);
    }

    #[test]
    #[ignore = "requires CUDA 12.8+ GPU"]
    fn gpu_dynamic_if_else_and_switch_change_branches_without_recompile() {
        let ctx = Context::new(0).expect("CUDA context 0");
        let stream = ctx.new_stream().expect("CUDA stream");
        let kernels = SlotPredicateKernels::new(&ctx).expect("load conditional PTX");

        // Dynamic IF-ELSE: words = [selector, then_hits, else_hits, tail_hits].
        let mut words =
            DeviceBuffer::<u32>::from_host(&stream, &[0, 0, 0, 0]).expect("if-else words");
        let g_ie = Graph::new(&ctx).expect("if-else graph");
        let h_ie = g_ie.create_conditional_handle(Some(0)).expect("ie handle");
        let pred_ie = kernels
            .add_set_conditional_u32_node(&g_ie, &[], h_ie, &words, 0, PredicateMode::RawU32)
            .expect("ie pred");
        let cond_ie = g_ie
            .add_conditional_node(&[pred_ie], h_ie, ConditionalType::IfElse)
            .expect("ie node");
        kernels
            .add_accumulate_u32_node(&cond_ie.bodies[0], &[], &words, 1, 10)
            .expect("then +10");
        kernels
            .add_accumulate_u32_node(&cond_ie.bodies[1], &[], &words, 2, 100)
            .expect("else +100");
        kernels
            .add_accumulate_u32_node(&g_ie, &[cond_ie.node], &words, 3, 1)
            .expect("ie tail +1");

        let exec_ie = g_ie.instantiate().expect("instantiate if-else");
        exec_ie.upload(&stream).expect("upload if-else");

        // Selector = 0 -> else branch runs.
        exec_ie.launch(&stream).expect("ie launch 0");
        assert_eq!(words.to_host_vec(&stream).unwrap(), [0, 0, 100, 1]);

        // Update selector = 42 (non-zero -> then branch runs) without recompiling!
        words.copy_from_host(&stream, &[42, 0, 100, 1]).unwrap();
        exec_ie.launch(&stream).expect("ie launch 42");
        assert_eq!(words.to_host_vec(&stream).unwrap(), [42, 10, 100, 2]);

        // Update selector = 0 -> else branch runs again!
        words.copy_from_host(&stream, &[0, 10, 100, 2]).unwrap();
        exec_ie.launch(&stream).expect("ie launch 0 again");
        assert_eq!(words.to_host_vec(&stream).unwrap(), [0, 10, 200, 3]);

        // Dynamic SWITCH(3): sw_words = [selector, case0, case1, case2, tail].
        let mut sw =
            DeviceBuffer::<u32>::from_host(&stream, &[0, 0, 0, 0, 0]).expect("switch words");
        let g_sw = Graph::new(&ctx).expect("switch graph");
        let h_sw = g_sw.create_conditional_handle(Some(0)).expect("sw handle");
        let pred_sw = kernels
            .add_set_conditional_u32_node(&g_sw, &[], h_sw, &sw, 0, PredicateMode::RawU32)
            .expect("sw pred");
        let cond_sw = g_sw
            .add_conditional_node(&[pred_sw], h_sw, ConditionalType::Switch(3))
            .expect("sw node");
        for case_idx in 0..3 {
            kernels
                .add_accumulate_u32_node(&cond_sw.bodies[case_idx], &[], &sw, case_idx + 1, 1)
                .expect("case +1");
        }
        kernels
            .add_accumulate_u32_node(&g_sw, &[cond_sw.node], &sw, 4, 1)
            .expect("sw tail +1");

        let exec_sw = g_sw.instantiate().expect("instantiate switch");
        exec_sw.upload(&stream).expect("upload switch");

        for (sel, expected) in [
            (2_u32, [2, 0, 0, 1, 1]),
            (0_u32, [0, 1, 0, 1, 2]),
            (1_u32, [1, 1, 1, 1, 3]),
            (7_u32, [7, 1, 1, 1, 4]), // Out-of-range skips all cases, still runs tail.
        ] {
            let mut cur = sw.to_host_vec(&stream).unwrap();
            cur[0] = sel;
            sw.copy_from_host(&stream, &cur).unwrap();
            exec_sw.launch(&stream).expect("launch switch");
            assert_eq!(sw.to_host_vec(&stream).unwrap(), expected);
        }
    }
}
