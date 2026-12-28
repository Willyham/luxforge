// The local changes to the FLUX transformer (build.rs stages the patched flux.hpp; THIRD_PARTY.md
// records them), which leave out work a masked edit with a reference image does not need. Both are
// off unless the shim sets a run around the generation on this thread:
//
// - Only the picture tokens near the hole are denoised. Upstream puts every latent outside the
//   mask back to the known picture after each step, and the reference shows the model the whole
//   picture, so what the transformer predicts there is thrown away. The others leave the sequence;
//   the kept ones keep their positions, and the rest of the prediction is zero.
// - The reference's keys and values are computed at the second step and reused by the later ones,
//   which then run over the text and the picture tokens alone.
//
// The first step runs whole: it decides what the hole becomes, and with either shortcut there the
// model may keep what it was asked to take away.
#pragma once

#include <cstdint>
#include <optional>
#include <string>
#include <vector>

#include "core/ggml_extend_backend.h"
#include "core/ggml_runner.h"
#include "core/ggml_tensor_utils.h"
#include "model/common/rope.hpp"

struct LuxforgeFluxRun {
    enum class Reference { WHOLE, STORE, REUSE };

    // What the shim asks for. `keep` names picture tokens in ascending order, none for all of
    // them; `restore` gives every picture token its row among the kept ones, or their count.
    std::vector<int32_t> keep;
    std::vector<int32_t> restore;
    bool reuse_reference = false;

    // Whether `timestep` is the generation's first; a graph is built more than once a step.
    bool first_step(float timestep) {
        if (!first_timestep.has_value()) {
            first_timestep = timestep;
        }
        return *first_timestep == timestep;
    }
    std::optional<float> first_timestep;

    // The graph being built.
    Reference reference       = Reference::WHOLE;
    int64_t reference_tokens  = 0;
    ggml_tensor* keep_rows    = nullptr;
    ggml_tensor* restore_rows = nullptr;
};

// The run of the generation on this thread, null for upstream's graphs. Defined in shim.cpp.
extern thread_local LuxforgeFluxRun* luxforge_flux_run;

// The positions a graph's sequence keeps, of `text`, then `image`, then reference tokens with
// `width` values each.
inline std::vector<float> luxforge_flux_positions(const LuxforgeFluxRun& run, const std::vector<float>& all, int64_t width, int64_t text, int64_t image) {
    std::vector<float> kept;
    kept.reserve(all.size());
    const auto take = [&](int64_t from, int64_t to) {
        kept.insert(kept.end(), all.begin() + from * width, all.begin() + to * width);
    };
    take(0, text);
    if (run.keep_rows == nullptr) {
        take(text, text + image);
    } else {
        for (int32_t token : run.keep) {
            take(text + token, text + token + 1);
        }
    }
    if (run.reference != LuxforgeFluxRun::Reference::REUSE) {
        take(text + image, static_cast<int64_t>(all.size()) / width);
    }
    return kept;
}

// Rope::attention for the block `name`, whose sequence ends with the reference's tokens at the
// step that stores them and lacks them at the steps that reuse them.
inline ggml_tensor* luxforge_flux_attention(GGMLRunnerContext* ctx, const std::string& name, ggml_tensor* q, ggml_tensor* k, ggml_tensor* v, ggml_tensor* pe, ggml_tensor* mask) {
    const LuxforgeFluxRun* run = luxforge_flux_run;
    if (run == nullptr || run->reference == LuxforgeFluxRun::Reference::WHOLE) {
        return Rope::attention(ctx, q, k, v, pe, mask);
    }
    const int64_t head = q->ne[0], heads = q->ne[1], tokens = run->reference_tokens;
    q = Rope::apply_rope(ctx, q, pe);  // [head, tokens, heads, 1]
    k = Rope::apply_rope(ctx, k, pe);
    const std::string key = "luxforge.reference." + name;
    if (run->reference == LuxforgeFluxRun::Reference::STORE) {
        // The copies are written with their own block, before a later one's keys are made.
        ctx->expand_graph(q);
        const auto store = [&](ggml_tensor* tensor, int axis, const char* part) {
            auto rows = ggml_ext_slice(ctx->ggml_ctx, tensor, axis, tensor->ne[axis] - tokens, tensor->ne[axis]);
            rows      = ggml_reshape_2d(ctx->ggml_ctx, rows, head * heads, tokens);
            ctx->persist_cache_tensor(key + part, ggml_cast(ctx->ggml_ctx, rows, GGML_TYPE_F16));
        };
        store(k, 1, ".k");
        store(v, 2, ".v");
    } else {
        auto stored_k = ctx->load_cache_tensor(key + ".k");
        auto stored_v = ctx->load_cache_tensor(key + ".v");
        GGML_ASSERT(stored_k != nullptr && stored_v != nullptr);
        stored_k = ggml_reshape_3d(ctx->ggml_ctx, ggml_cast(ctx->ggml_ctx, stored_k, k->type), head, tokens, heads);
        stored_v = ggml_reshape_3d(ctx->ggml_ctx, ggml_cast(ctx->ggml_ctx, stored_v, v->type), head, heads, tokens);
        k        = ggml_concat(ctx->ggml_ctx, k, stored_k, 1);
        v        = ggml_concat(ctx->ggml_ctx, v, stored_v, 2);
    }
    return ggml_ext_attention_ext(ctx, q, k, v, heads, mask, true, ctx->flash_attn_enabled, 1.f);
}
