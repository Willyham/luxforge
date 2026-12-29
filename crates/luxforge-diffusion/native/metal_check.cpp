// Checks of the local Metal kernels (THIRD_PARTY.md, "Local change"): the same operation on the GPU
// and the CPU, for the crate's own tests.

#include <cmath>
#include <cstdint>
#include <vector>

#include "ggml-alloc.h"
#include "ggml-backend.h"
#include "ggml.h"

namespace {

constexpr int64_t kSide = 128, kHeads = 6, kTokens = 40, kPictures = 2;

// Turns the same picture on one backend; empty when the backend does not have the operation.
std::vector<float> turned(enum ggml_backend_dev_type device, bool interleaved, bool permuted) {
    ggml_backend_t backend = ggml_backend_init_by_type(device, nullptr);
    if (backend == nullptr) {
        return {};
    }
    ggml_context* ctx = ggml_init({16 * ggml_tensor_overhead() + ggml_graph_overhead(), nullptr, true});
    // Heads before tokens as the attention has them, or stored the other way round and permuted.
    ggml_tensor* stored = ggml_new_tensor_4d(ctx, GGML_TYPE_F32, kSide, permuted ? kTokens : kHeads, permuted ? kHeads : kTokens, kPictures);
    ggml_tensor* x      = permuted ? ggml_permute(ctx, stored, 0, 2, 1, 3) : stored;
    ggml_tensor* pe     = ggml_new_tensor_4d(ctx, GGML_TYPE_F32, 2, 2, kSide / 2, kTokens);
    ggml_tensor* out    = ggml_rope_apply(ctx, x, pe, interleaved);
    std::vector<float> result;
    if (ggml_backend_supports_op(backend, out)) {
        ggml_cgraph* graph = ggml_new_graph(ctx);
        ggml_build_forward_expand(graph, out);
        ggml_backend_buffer_t buffer = ggml_backend_alloc_ctx_tensors(ctx, backend);
        std::vector<float> values(ggml_nelements(stored)), turns(ggml_nelements(pe));
        for (size_t i = 0; i < values.size(); i++) {
            values[i] = std::sin(float(i) * 0.37f) * 3.0f;
        }
        for (size_t i = 0; i < turns.size(); i += 4) {
            const float angle = float(i) * 0.013f;
            turns[i]          = std::cos(angle);
            turns[i + 1]      = -std::sin(angle);
            turns[i + 2]      = std::sin(angle);
            turns[i + 3]      = std::cos(angle);
        }
        ggml_backend_tensor_set(stored, values.data(), 0, ggml_nbytes(stored));
        ggml_backend_tensor_set(pe, turns.data(), 0, ggml_nbytes(pe));
        if (ggml_backend_graph_compute(backend, graph) == GGML_STATUS_SUCCESS) {
            result.resize(ggml_nelements(out));
            ggml_backend_tensor_get(out, result.data(), 0, ggml_nbytes(out));
        }
        ggml_backend_buffer_free(buffer);
    }
    ggml_free(ctx);
    ggml_backend_free(backend);
    return result;
}

// One picture's columns for a convolution on one backend, as 32-bit floats.
std::vector<float> columns(enum ggml_backend_dev_type device, enum ggml_type type, int kernel, int stride, int padding, int64_t channels) {
    ggml_backend_t backend = ggml_backend_init_by_type(device, nullptr);
    if (backend == nullptr) {
        return {};
    }
    ggml_context* ctx    = ggml_init({16 * ggml_tensor_overhead() + ggml_graph_overhead(), nullptr, true});
    ggml_tensor* weights = ggml_new_tensor_4d(ctx, GGML_TYPE_F16, kernel, kernel, channels, 1);
    ggml_tensor* picture = ggml_new_tensor_4d(ctx, GGML_TYPE_F32, 23, 17, channels, kPictures);
    ggml_tensor* out     = ggml_im2col(ctx, weights, picture, stride, stride, padding, padding, 1, 1, true, type);
    ggml_cgraph* graph   = ggml_new_graph(ctx);
    ggml_build_forward_expand(graph, out);
    ggml_backend_buffer_t buffer = ggml_backend_alloc_ctx_tensors(ctx, backend);
    std::vector<float> values(ggml_nelements(picture)), result;
    for (size_t i = 0; i < values.size(); i++) {
        values[i] = std::sin(float(i) * 0.37f) * 3.0f;
    }
    ggml_backend_tensor_set(picture, values.data(), 0, ggml_nbytes(picture));
    if (ggml_backend_graph_compute(backend, graph) == GGML_STATUS_SUCCESS) {
        result.resize(ggml_nelements(out));
        if (type == GGML_TYPE_F16) {
            std::vector<ggml_fp16_t> halves(result.size());
            ggml_backend_tensor_get(out, halves.data(), 0, ggml_nbytes(out));
            ggml_fp16_to_fp32_row(halves.data(), result.data(), int64_t(result.size()));
        } else {
            ggml_backend_tensor_get(out, result.data(), 0, ggml_nbytes(out));
        }
    }
    ggml_backend_buffer_free(buffer);
    ggml_free(ctx);
    ggml_backend_free(backend);
    return result;
}

// The largest difference between two answers, or a negative number when either is missing.
float difference(const std::vector<float>& a, const std::vector<float>& b) {
    if (a.empty() || a.size() != b.size()) {
        return -1.0f;
    }
    float worst = 0.0f;
    for (size_t i = 0; i < a.size(); i++) {
        worst = std::fmax(worst, std::fabs(a[i] - b[i]));
    }
    return worst;
}

// Whether this machine offers a GPU at all.
bool has_gpu() {
    ggml_backend_t backend = ggml_backend_init_by_type(GGML_BACKEND_DEVICE_TYPE_GPU, nullptr);
    if (backend == nullptr) {
        return false;
    }
    ggml_backend_free(backend);
    return true;
}

}  // namespace

// Whether the checks below can run: a hosted machine may offer no GPU.
extern "C" int32_t lf_sd_metal_check_possible() {
    return has_gpu() ? 1 : 0;
}

// The largest difference between the GPU's turn and the CPU's over every layout, or a negative
// number when either backend could not make one.
extern "C" float lf_sd_rope_check() {
    float worst = 0.0f;
    for (int layout = 0; layout < 4; layout++) {
        const float found = difference(turned(GGML_BACKEND_DEVICE_TYPE_GPU, (layout & 1) != 0, (layout & 2) != 0),
                                       turned(GGML_BACKEND_DEVICE_TYPE_CPU, (layout & 1) != 0, (layout & 2) != 0));
        if (found < 0.0f) {
            return found;
        }
        worst = std::fmax(worst, found);
    }
    return worst;
}

// Likewise for a convolution's columns: kernels of 1 and 3, a stride of 2, and more channels than
// one threadgroup holds threads.
extern "C" float lf_sd_im2col_check() {
    float worst = 0.0f;
    const struct {
        int kernel, stride, padding;
        int64_t channels;
    } shapes[] = {{3, 1, 1, 6}, {3, 2, 0, 5}, {1, 1, 0, 40}, {3, 1, 1, 1500}};
    for (const auto& shape : shapes) {
        for (const enum ggml_type type : {GGML_TYPE_F16, GGML_TYPE_F32}) {
            const float found = difference(columns(GGML_BACKEND_DEVICE_TYPE_GPU, type, shape.kernel, shape.stride, shape.padding, shape.channels),
                                           columns(GGML_BACKEND_DEVICE_TYPE_CPU, type, shape.kernel, shape.stride, shape.padding, shape.channels));
            if (found < 0.0f) {
                return found;
            }
            worst = std::fmax(worst, found);
        }
    }
    return worst;
}
