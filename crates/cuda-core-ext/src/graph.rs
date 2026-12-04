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
use std::sync::Arc;

/// Owns a root `CUgraph`; destroyed only after the root [`Graph`] and all conditional body
/// [`Graph`] handles derived from it have been dropped.
struct GraphOwner {
    raw: sys::CUgraph,
    ctx: Arc<Context>,
}

// SAFETY: `CUgraph` is a driver handle destroyed exclusively by this owner.
unsafe impl Send for GraphOwner {}
// SAFETY: shared ownership only keeps the handle alive; graph mutations require `&Graph` / sync.
unsafe impl Sync for GraphOwner {}

impl Drop for GraphOwner {
    fn drop(&mut self) {
        let raw = self.raw;
        // SAFETY: `raw` is a live root `CUgraph` owned by this `GraphOwner`.
        teardown(&self.ctx, || unsafe { sys::cuGraphDestroy(raw) });
    }
}

/// Opaque handle to a node inside a [`Graph`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GraphNode {
    raw: sys::CUgraphNode,
}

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
pub struct Graph {
    raw: sys::CUgraph,
    owner: Arc<GraphOwner>,
}

// SAFETY: `Graph` holds a `CUgraph` handle and keeps the root `GraphOwner` alive via `Arc`.
unsafe impl Send for Graph {}
// SAFETY: driver graph APIs are externally synchronized or guarded by context binding.
unsafe impl Sync for Graph {}

impl Graph {
    /// Creates an empty CUDA graph (`cuGraphCreate`) associated with `ctx`.
    pub fn new(ctx: &Arc<Context>) -> Result<Self, DriverError> {
        ctx.bind_to_thread()?;
        let mut raw: sys::CUgraph = std::ptr::null_mut();
        // SAFETY: valid out-pointer and flags = 0.
        unsafe { sys::cuGraphCreate(&mut raw, 0) }.result()?;
        let owner = Arc::new(GraphOwner {
            raw,
            ctx: ctx.clone(),
        });
        Ok(Self { raw, owner })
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
        self.owner.ctx.bind_to_thread()?;
        let dep_raws: Vec<sys::CUgraphNode> = deps.iter().map(|d| d.raw).collect();
        let dep_ptr = if dep_raws.is_empty() {
            std::ptr::null()
        } else {
            dep_raws.as_ptr()
        };
        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: `self.raw` is a live graph; `dep_ptr` is valid for `dep_raws.len()` entries.
        unsafe { sys::cuGraphAddEmptyNode(&mut node, self.raw, dep_ptr, dep_raws.len()) }
            .result()?;
        Ok(GraphNode { raw: node })
    }

    /// Adds a child graph node (`cuGraphAddChildGraphNode`), cloning `child`'s current topology.
    pub fn add_child_graph_node(
        &self,
        deps: &[GraphNode],
        child: &Graph,
    ) -> Result<GraphNode, DriverError> {
        if !same_context(&self.owner.ctx, &child.owner.ctx) {
            return Err(invalid_value());
        }
        self.owner.ctx.bind_to_thread()?;
        let dep_raws: Vec<sys::CUgraphNode> = deps.iter().map(|d| d.raw).collect();
        let dep_ptr = if dep_raws.is_empty() {
            std::ptr::null()
        } else {
            dep_raws.as_ptr()
        };
        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: both `self.raw` and `child.raw` are live graphs on the same context.
        unsafe {
            sys::cuGraphAddChildGraphNode(&mut node, self.raw, dep_ptr, dep_raws.len(), child.raw)
        }
        .result()?;
        Ok(GraphNode { raw: node })
    }

    /// Adds an event-record node (`cuGraphAddEventRecordNode`).
    pub fn add_event_record_node(
        &self,
        deps: &[GraphNode],
        event: &Event,
    ) -> Result<GraphNode, DriverError> {
        self.owner.ctx.bind_to_thread()?;
        let dep_raws: Vec<sys::CUgraphNode> = deps.iter().map(|d| d.raw).collect();
        let dep_ptr = if dep_raws.is_empty() {
            std::ptr::null()
        } else {
            dep_raws.as_ptr()
        };
        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: `self.raw` is live and `event.cu_event()` is a valid event handle.
        unsafe {
            sys::cuGraphAddEventRecordNode(
                &mut node,
                self.raw,
                dep_ptr,
                dep_raws.len(),
                event.cu_event(),
            )
        }
        .result()?;
        Ok(GraphNode { raw: node })
    }

    /// Adds an event-wait node (`cuGraphAddEventWaitNode`).
    pub fn add_event_wait_node(
        &self,
        deps: &[GraphNode],
        event: &Event,
    ) -> Result<GraphNode, DriverError> {
        self.owner.ctx.bind_to_thread()?;
        let dep_raws: Vec<sys::CUgraphNode> = deps.iter().map(|d| d.raw).collect();
        let dep_ptr = if dep_raws.is_empty() {
            std::ptr::null()
        } else {
            dep_raws.as_ptr()
        };
        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: `self.raw` is live and `event.cu_event()` is a valid event handle.
        unsafe {
            sys::cuGraphAddEventWaitNode(
                &mut node,
                self.raw,
                dep_ptr,
                dep_raws.len(),
                event.cu_event(),
            )
        }
        .result()?;
        Ok(GraphNode { raw: node })
    }

    /// Adds directed dependency edges `from[i] -> to[i]` (`cuGraphAddDependencies`).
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
        self.owner.ctx.bind_to_thread()?;
        let from_raws: Vec<sys::CUgraphNode> = from.iter().map(|n| n.raw).collect();
        let to_raws: Vec<sys::CUgraphNode> = to.iter().map(|n| n.raw).collect();
        // SAFETY: `from_raws` and `to_raws` have equal non-zero length and belong to `self.raw`.
        unsafe {
            sys::cuGraphAddDependencies_v2(
                self.raw,
                from_raws.as_ptr(),
                to_raws.as_ptr(),
                std::ptr::null(),
                from_raws.len(),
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
        let cu_ctx = self.current_cu_ctx()?;
        let (val, flags) = match default_value {
            Some(v) => (v, sys::CU_GRAPH_COND_ASSIGN_DEFAULT),
            None => (0, 0),
        };
        let mut handle: sys::CUgraphConditionalHandle = 0;
        // SAFETY: `self.raw` and `cu_ctx` are live; `handle` is a valid out-pointer.
        unsafe {
            sys::cuGraphConditionalHandleCreate(&mut handle, self.raw, cu_ctx, val, flags)
        }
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
        let cu_ctx = self.current_cu_ctx()?;
        let (cond_type, size) = kind.raw_and_size()?;
        let dep_raws: Vec<sys::CUgraphNode> = deps.iter().map(|d| d.raw).collect();
        let dep_ptr = if dep_raws.is_empty() {
            std::ptr::null()
        } else {
            dep_raws.as_ptr()
        };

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
                dep_ptr,
                std::ptr::null(),
                dep_raws.len(),
                &mut params,
            )
        }
        .result()?;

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
        self.owner.ctx.bind_to_thread()?;
        let dep_raws: Vec<sys::CUgraphNode> = deps.iter().map(|d| d.raw).collect();
        let dep_ptr = if dep_raws.is_empty() {
            std::ptr::null()
        } else {
            dep_raws.as_ptr()
        };
        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: upheld by caller contract.
        unsafe {
            sys::cuGraphAddKernelNode_v2(&mut node, self.raw, dep_ptr, dep_raws.len(), params)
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
        let cu_ctx = self.current_cu_ctx()?;
        let dep_raws: Vec<sys::CUgraphNode> = deps.iter().map(|d| d.raw).collect();
        let dep_ptr = if dep_raws.is_empty() {
            std::ptr::null()
        } else {
            dep_raws.as_ptr()
        };
        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: upheld by caller contract.
        unsafe {
            sys::cuGraphAddMemcpyNode(
                &mut node,
                self.raw,
                dep_ptr,
                dep_raws.len(),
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
        let cu_ctx = self.current_cu_ctx()?;
        let dep_raws: Vec<sys::CUgraphNode> = deps.iter().map(|d| d.raw).collect();
        let dep_ptr = if dep_raws.is_empty() {
            std::ptr::null()
        } else {
            dep_raws.as_ptr()
        };
        let mut node: sys::CUgraphNode = std::ptr::null_mut();
        // SAFETY: upheld by caller contract.
        unsafe {
            sys::cuGraphAddMemsetNode(
                &mut node,
                self.raw,
                dep_ptr,
                dep_raws.len(),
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
    /// Call [`CaptureGuard::end`] when done; dropping the guard without calling `end` still ends
    /// capture via `teardown` so the stream is never left stuck in capture mode.
    pub fn begin_capture_to_graph<'a>(
        &self,
        stream: &'a Stream,
        deps: &[GraphNode],
        mode: CaptureMode,
    ) -> Result<CaptureGuard<'a>, DriverError> {
        if !same_context(&self.owner.ctx, stream.context()) {
            return Err(invalid_value());
        }
        self.owner.ctx.bind_to_thread()?;
        let dep_raws: Vec<sys::CUgraphNode> = deps.iter().map(|d| d.raw).collect();
        let dep_ptr = if dep_raws.is_empty() {
            std::ptr::null()
        } else {
            dep_raws.as_ptr()
        };
        // SAFETY: `stream` and `self.raw` belong to the same bound context; `dep_ptr` is valid.
        unsafe {
            sys::cuStreamBeginCaptureToGraph(
                stream.cu_stream(),
                self.raw,
                dep_ptr,
                std::ptr::null(),
                dep_raws.len(),
                mode.raw(),
            )
        }
        .result()?;
        Ok(CaptureGuard {
            stream,
            ctx: self.owner.ctx.clone(),
            active: true,
        })
    }

    /// Instantiates this graph into an executable [`GraphExec`] (`cuGraphInstantiateWithFlags`).
    pub fn instantiate(&self) -> Result<GraphExec, DriverError> {
        self.owner.ctx.bind_to_thread()?;
        let mut exec: sys::CUgraphExec = std::ptr::null_mut();
        // SAFETY: `self.raw` is a live graph on the bound context.
        unsafe { sys::cuGraphInstantiateWithFlags(&mut exec, self.raw, 0) }.result()?;
        Ok(GraphExec {
            raw: exec,
            ctx: self.owner.ctx.clone(),
        })
    }
}

/// RAII guard for an active `cuStreamBeginCaptureToGraph` session.
pub struct CaptureGuard<'a> {
    stream: &'a Stream,
    ctx: Arc<Context>,
    active: bool,
}

impl CaptureGuard<'_> {
    /// Ends stream capture (`cuStreamEndCapture`), returning any driver error directly.
    pub fn end(mut self) -> Result<(), DriverError> {
        self.active = false;
        self.ctx.bind_to_thread()?;
        let mut out_graph: sys::CUgraph = std::ptr::null_mut();
        // SAFETY: `self.stream` is actively capturing into a graph owned by the caller.
        unsafe { sys::cuStreamEndCapture(self.stream.cu_stream(), &mut out_graph) }.result()
    }
}

impl Drop for CaptureGuard<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let raw_stream = self.stream.cu_stream();
        teardown(&self.ctx, || {
            let mut out_graph: sys::CUgraph = std::ptr::null_mut();
            // SAFETY: ending an abandoned capture prevents the stream from staying poisoned.
            unsafe { sys::cuStreamEndCapture(raw_stream, &mut out_graph) }
        });
    }
}

/// An instantiated, launchable CUDA graph (`CUgraphExec`).
pub struct GraphExec {
    raw: sys::CUgraphExec,
    ctx: Arc<Context>,
}

// SAFETY: `CUgraphExec` is an owned driver handle; mutable updates require `&mut self`.
unsafe impl Send for GraphExec {}
// SAFETY: launching a `CUgraphExec` on a stream is externally ordered by the stream.
unsafe impl Sync for GraphExec {}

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
        // SAFETY: `self.raw` and `stream` belong to the same bound context.
        unsafe { sys::cuGraphUpload(self.raw, stream.cu_stream()) }.result()
    }

    /// Launches the executable graph on `stream` (`cuGraphLaunch`).
    pub fn launch(&self, stream: &Stream) -> Result<(), DriverError> {
        if !same_context(&self.ctx, stream.context()) {
            return Err(invalid_value());
        }
        self.ctx.bind_to_thread()?;
        // SAFETY: `self.raw` and `stream` belong to the same bound context.
        unsafe { sys::cuGraphLaunch(self.raw, stream.cu_stream()) }.result()
    }

    /// Attempts an in-place update from `graph` (`cuGraphExecUpdate_v2`) without re-instantiating.
    ///
    /// Returns [`GraphUpdateStatus::Success`] if updated in place, or a typed reason why the
    /// caller must call [`Graph::instantiate`] instead.
    pub fn update(&mut self, graph: &Graph) -> Result<GraphUpdateStatus, DriverError> {
        if !same_context(&self.ctx, &graph.owner.ctx) {
            return Err(invalid_value());
        }
        self.ctx.bind_to_thread()?;
        // SAFETY: zeroed output struct filled by `cuGraphExecUpdate_v2`.
        let mut info: sys::CUgraphExecUpdateResultInfo = unsafe { std::mem::zeroed() };
        // SAFETY: `self.raw` and `graph.raw` belong to the same bound context.
        let res = unsafe { sys::cuGraphExecUpdate_v2(self.raw, graph.raw, &mut info) }.result();
        match res {
            Ok(()) => Ok(GraphUpdateStatus::from_raw(info.result)),
            Err(_)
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
        // SAFETY: owned `CUgraphExec` destroyed on drop.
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
    fn gpu_empty_and_conditional_graph_smoke() {
        let ctx = Context::new(0).expect("CUDA context 0");
        let stream = ctx.new_stream().expect("CUDA stream");

        let g = Graph::new(&ctx).expect("create graph");
        let start = g.add_empty_node(&[]).expect("empty node");
        let handle = g
            .create_conditional_handle(Some(1))
            .expect("create conditional handle");
        let cond = g
            .add_conditional_node(&[start], handle, ConditionalType::If)
            .expect("add IF conditional node");
        assert_eq!(cond.bodies.len(), 1);
        let _body_node = cond.bodies[0].add_empty_node(&[]).expect("body empty node");

        let exec = g.instantiate().expect("instantiate conditional graph");
        exec.upload(&stream).expect("upload");
        exec.launch(&stream).expect("launch");
        stream.synchronize().expect("sync");
    }
}
