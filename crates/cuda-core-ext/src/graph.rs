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
//!
//! **Why.** Stream-capture-only wrappers cannot construct conditional nodes (`WHILE` substep loops,
//! `IF` masked resets, `SWITCH` multi-rate dispatch) or perform in-place parameter updates.
//! **Used by** `tars-gpu-graph`, `tars-cuda`, `tars-render-cuda`, and `gracefold-rs`.

use crate::{invalid_value, same_context, teardown};
use cuda_core::sys;
use cuda_core::{Context, DriverError, Event, IntoResult, Stream};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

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
    /// True once any conditional node has been added to this graph tree (CUDA forbids using a
    /// graph containing conditional nodes as a child graph in `cuGraphAddChildGraphNode`).
    has_conditionals: AtomicBool,
}

// SAFETY: `CUgraph` is a driver handle destroyed exclusively by this owner and serialized by `lock`.
unsafe impl Send for GraphOwner {}
// SAFETY: every `CUgraph` operation acquires `lock`, and `retained_events` is mutex-protected.
unsafe impl Sync for GraphOwner {}

impl GraphOwner {
    fn lock_graph(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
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
            has_conditionals: AtomicBool::new(false),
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
        let _guard = self.owner.lock_graph();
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
        let _guard = self.owner.lock_graph();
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
        let _guard = self.owner.lock_graph();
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
        let _guard = self.owner.lock_graph();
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
        let _guard = self.owner.lock_graph();
        let cu_ctx = self.current_cu_ctx()?;
        let (val, flags) = match default_value {
            Some(v) => (v, sys::CU_GRAPH_COND_ASSIGN_DEFAULT),
            None => (0, 0),
        };
        let mut handle: sys::CUgraphConditionalHandle = 0;
        // SAFETY: `self.raw` and `cu_ctx` are live; `handle` is a valid out-pointer.
        unsafe { sys::cuGraphConditionalHandleCreate(&mut handle, self.raw, cu_ctx, val, flags) }
            .result()?;
        Ok(ConditionalHandle { raw: handle })
    }

    /// Adds a CUDA 12.4/12.8 conditional node (`CU_GRAPH_NODE_TYPE_CONDITIONAL`) via
    /// `cuGraphAddNode_v2`, returning the node handle and its CUDA-owned body [`Graph`]s.
    pub fn add_conditional_node(
        &self,
        deps: &[GraphNode],
        handle: ConditionalHandle,
        kind: ConditionalType,
    ) -> Result<ConditionalNode, DriverError> {
        let _guard = self.owner.lock_graph();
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
        let _guard = self.owner.lock_graph();
        self.owner.ctx.bind_to_thread()?;
        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: upheld by caller contract.
        unsafe {
            sys::cuGraphAddKernelNode_v2(&mut node, self.raw, deps_ptr(deps), deps.len(), params)
        }
        .result()?;
        Ok(GraphNode { raw: node })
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
        let _guard = self.owner.lock_graph();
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
        let _guard = self.owner.lock_graph();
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
        let guard = self.owner.lock_graph();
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
        let _guard = self.owner.lock_graph();
        self.owner.ctx.bind_to_thread()?;
        let mut exec: sys::CUgraphExec = std::ptr::null_mut();
        // SAFETY: `self.raw` is a live root graph on the bound context.
        unsafe { sys::cuGraphInstantiateWithFlags(&mut exec, self.raw, 0) }.result()?;
        Ok(GraphExec {
            raw: exec,
            ctx: self.owner.ctx.clone(),
            _retained_events: self.owner.snapshot_events(),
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
        // bind_to_thread checks the sticky error before binding. Preserve it
        // separately so it cannot prevent the matching cuStreamEndCapture.
        let pending = self.graph.owner.ctx.check_err();
        if let Err(error) = self.graph.owner.ctx.bind_to_thread() {
            return pending.and(Err(error));
        }
        let mut out_graph: sys::CUgraph = std::ptr::null_mut();
        // Once attempted, end must not be repeated, even on capture invalidation.
        self.active = false;
        // SAFETY: `self.stream` is actively capturing into `self.graph` on this thread.
        let ended = unsafe { sys::cuStreamEndCapture(self.stream.cu_stream(), &mut out_graph) };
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
    pub fn launch(&self, stream: &Stream) -> Result<(), DriverError> {
        if !same_context(&self.ctx, stream.context()) {
            return Err(invalid_value());
        }
        self.ctx.bind_to_thread()?;
        // SAFETY: `self.raw` and `stream` belong to the same bound context; `!Sync` ensures
        // single-thread access.
        unsafe { sys::cuGraphLaunch(self.raw, stream.cu_stream()) }.result()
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
        let _guard = graph.owner.lock_graph();
        self.ctx.bind_to_thread()?;
        // SAFETY: zeroed output struct filled by `cuGraphExecUpdate_v2`.
        let mut info: sys::CUgraphExecUpdateResultInfo = unsafe { std::mem::zeroed() };
        // SAFETY: `self.raw` and `graph.raw` belong to the same bound context.
        let res = unsafe { sys::cuGraphExecUpdate_v2(self.raw, graph.raw, &mut info) }.result();
        match res {
            Ok(()) => {
                self._retained_events = graph.owner.snapshot_events();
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
        // SAFETY: owned `CUgraphExec` destroyed on drop before `_retained_events` drop.
        teardown(&self.ctx, || unsafe { sys::cuGraphExecDestroy(raw) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_zero_rejected() {
        assert!(ConditionalType::Switch(0).raw_and_size().is_err());
        assert_eq!(ConditionalType::If.raw_and_size().unwrap().1, 1);
        assert_eq!(ConditionalType::IfElse.raw_and_size().unwrap().1, 2);
        assert_eq!(ConditionalType::While.raw_and_size().unwrap().1, 1);
        assert_eq!(ConditionalType::Switch(4).raw_and_size().unwrap().1, 4);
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
}
