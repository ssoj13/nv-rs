// Device kernels for CUDA 12.4/12.8 Conditional Graph Nodes (`cuda-core-ext::graph`).
//
// Evaluates device-resident `u32` predicate / switch-index slots and executes
// host-free loop countdown + accumulation steps without stream-captured buffer
// retirement events or D2H round-trips.
//
// Regenerate PTX with:
//   nvcc --ptx -arch=sm_86 --std=c++17 -o graph_cond.ptx graph_cond.cu
// (Pin `.version 8.4` in `graph_cond.ptx` for CUDA 12.4+ driver compatibility.)

#include <cuda_runtime.h>
#include <stdint.h>

extern "C" __global__ void nv_graph_set_conditional_u32(
    cudaGraphConditionalHandle handle,
    uint64_t slot_ptr
) {
    if (threadIdx.x == 0u && blockIdx.x == 0u) {
        const uint32_t value = *reinterpret_cast<const volatile uint32_t*>(slot_ptr);
        cudaGraphSetConditional(handle, value);
    }
}

extern "C" __global__ void nv_graph_set_conditional_nonzero_u32(
    cudaGraphConditionalHandle handle,
    uint64_t slot_ptr
) {
    if (threadIdx.x == 0u && blockIdx.x == 0u) {
        const uint32_t value = *reinterpret_cast<const volatile uint32_t*>(slot_ptr);
        cudaGraphSetConditional(handle, value != 0u ? 1u : 0u);
    }
}

extern "C" __global__ void nv_graph_countdown_acc_u32(
    uint64_t counter_ptr,
    uint64_t acc_ptr,
    uint32_t step
) {
    if (threadIdx.x == 0u && blockIdx.x == 0u) {
        volatile uint32_t* counter = reinterpret_cast<volatile uint32_t*>(counter_ptr);
        volatile uint32_t* acc = reinterpret_cast<volatile uint32_t*>(acc_ptr);
        const uint32_t cur = *counter;
        if (cur > 0u) {
            *counter = cur - 1u;
        }
        *acc = *acc + step;
    }
}

extern "C" __global__ void nv_graph_countdown_acc_f32(
    uint64_t counter_ptr,
    uint64_t acc_ptr,
    float step
) {
    if (threadIdx.x == 0u && blockIdx.x == 0u) {
        volatile uint32_t* counter = reinterpret_cast<volatile uint32_t*>(counter_ptr);
        volatile float* acc = reinterpret_cast<volatile float*>(acc_ptr);
        const uint32_t cur = *counter;
        if (cur > 0u) {
            *counter = cur - 1u;
        }
        *acc = *acc + step;
    }
}

extern "C" __global__ void nv_graph_add_u32(
    uint64_t dst_ptr,
    uint32_t delta
) {
    if (threadIdx.x == 0u && blockIdx.x == 0u) {
        volatile uint32_t* dst = reinterpret_cast<volatile uint32_t*>(dst_ptr);
        *dst = *dst + delta;
    }
}
