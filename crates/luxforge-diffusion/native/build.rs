//! Builds stable-diffusion.cpp and ggml from the pinned trees in `vendor/` with the `cc` crate:
//! no CMake, no Python, no download. THIRD_PARTY.md records the pins, the selection and the
//! local changes. On macOS the ggml Metal backend is compiled in and its kernels are embedded as
//! source, exactly as upstream's `GGML_METAL_EMBED_LIBRARY` does; on Linux the CPU backend alone.
//! Windows builds nothing: the crate's runtime then offers no backend (THIRD_PARTY.md says why).
//!
//! This file is a module of two build scripts, `luxforge-diffusion`'s own `build.rs` and the object
//! removal probe's (`probes/object-removal/diffusion/build.rs`), calling [`build`] and
//! [`build_probe`] respectively with this crate's directory, so only the probe records text
//! conditionings for inspection and both build these pinned sources rather than copies.

use std::{
    collections::hash_map::DefaultHasher,
    env, fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
};

// The compiled library, kept once for every worktree.
#[path = "../../../tools/native_cache.rs"]
mod native_cache;

/// The one static library this script compiles.
const LIBRARY: &[&str] = &["luxforge_sdcpp"];

const SD: &str = "vendor/stable-diffusion.cpp-1b0ba108";
const GGML: &str = "vendor/ggml-d25b121c";
/// The pinned upstream commits, compiled into the library's version strings.
const SD_COMMIT: &str = "1b0ba10";
const SD_VERSION: &str = "master-956-1b0ba10";
const GGML_VERSION: &str = "0.25.3";
const GGML_COMMIT: &str = "d25b121c";

/// The Metal kernel sources, in upstream's order (`ggml-metal/CMakeLists.txt`); each becomes one
/// embedded source library with `ggml_metallib_<kind>_{start,end}` symbols.
const METAL_KERNELS: &[&str] = &[
    "fa",
    "mul_mv",
    "mul_mm",
    "quantize",
    "softmax",
    "norm",
    "unary",
    "binbcast",
    "reduce",
    "tri",
    "ssm",
    "wkv",
    "gated_delta_net",
    "solve_tri",
    "rope",
    "conv",
    "upscale",
    "argsort",
    "pool",
    "misc",
];

/// The first local change, in three places: a hook around `get_learned_condition`, so the harness
/// can record a text conditioning and later supply it without a text encoder, and (for a context
/// opened without a text encoder) the encoder's absent weights are not required. Each anchor must
/// match exactly once.
const HOOK_INCLUDE_ANCHOR: &str = "#include \"diffusion_engine.h\"\n";
const HOOK_INCLUDE: &str =
    "#include \"diffusion_engine.h\"\n#include \"luxforge_condition_hook.h\"\n";
const HOOK_ANCHOR: &str =
    "SDCondition StableDiffusionGGML::get_learned_condition(const ConditionerParams& params) {
    return conditioning_cache_->get(*cond_stage_model, n_threads, params);
}
";
const HOOK_REPLACEMENT: &str =
    "SDCondition StableDiffusionGGML::get_learned_condition(const ConditionerParams& params) {
    SDCondition luxforge_supplied;
    if (luxforge_condition_supplied(params.text, luxforge_supplied)) {
        return luxforge_supplied;
    }
    SDCondition condition = conditioning_cache_->get(*cond_stage_model, n_threads, params);
    luxforge_condition_observed(params.text, condition);
    return condition;
}
";

const IGNORE_ANCHOR: &str = "    model_manager->set_common_ignore_tensors(ignore_tensors);\n";
const IGNORE_REPLACEMENT: &str = "    if (luxforge_text_encoder_absent()) {
        ignore_tensors.insert(\"text_encoders.\");
        ignore_tensors.insert(\"cond_stage_model.\");
    }
    model_manager->set_common_ignore_tensors(ignore_tensors);\n";

/// The second local change, to ggml's Metal context (macOS only): a graph can run in slices of
/// about a set GPU time, each committed and waited for before the next, so the editor's own
/// command queue reaches the GPU between them (THIRD_PARTY.md, "Local change"). Slices end only
/// between fused groups, and never across the points where upstream splits a graph between its
/// command buffers, so they encode upstream's kernels. A slice target of 0, the default, runs
/// every graph as upstream does. The slicing itself is Objective-C in
/// `luxforge_metal_slices.inc`, inserted before `ggml_metal_graph_compute`, whose opening then
/// hands a graph to it while a target is set.
const SLICE_FUNCTIONS: &str = include_str!("luxforge_metal_slices.inc");
const SLICE_ANCHOR: &str = r##"enum ggml_status ggml_metal_graph_compute(ggml_metal_t ctx, struct ggml_cgraph * gf) {
    if (ctx->has_error) {
        GGML_LOG_ERROR("%s: backend is in error state from a previous command buffer failure - recreate the backend to recover\n", __func__);
        return GGML_STATUS_FAILED;
    }
"##;
/// What follows the anchor in the staged `ggml_metal_graph_compute`.
const SLICE_DISPATCH: &str = r##"
    {
        // A capture (GGML_METAL_CAPTURE_COMPUTE) runs as upstream does.
        const int64_t slice_us = atomic_load(&luxforge_slice_us);
        if (slice_us > 0 && ctx->capture_compute != 1) {
            return luxforge_graph_compute_sliced(ctx, gf, slice_us);
        }
    }
"##;

/// The third local change, to the FLUX transformer, in seven places: the shim can have a masked edit
/// denoise only the picture tokens near its hole and compute its reference's keys and values once
/// (`luxforge_flux_tokens.h`, THIRD_PARTY.md, "Local change"). With no run set the graphs are
/// upstream's.
const FLUX_PATCHES: &[(&str, &str)] = &[
    (
        "#include \"model_loader.h\"\n\n#define FLUX_GRAPH_SIZE 10240\n",
        "#include \"model_loader.h\"\n#include \"luxforge_flux_tokens.h\"\n\n#define FLUX_GRAPH_SIZE 10240\n",
    ),
    (
        "            auto attn         = Rope::attention(ctx, q, k, v, pe, mask);  // [N, n_txt_token + n_img_token, n_head*d_head]\n",
        "            auto attn         = luxforge_flux_attention(ctx, \"double.\" + std::to_string(idx), q, k, v, pe, mask);\n",
    ),
    (
        "            auto attn = Rope::attention(ctx, q, k, v, pe, mask);  // [N, n_token, hidden_size]\n",
        "            auto attn = luxforge_flux_attention(ctx, \"single.\" + std::to_string(idx), q, k, v, pe, mask);\n",
    ),
    (
        "            if (ref_latents.size() > 0) {
                for (ggml_tensor* ref : ref_latents) {
                    ref = DiT::pad_and_patchify(ctx, ref, patch_size, patch_size);
                    img = ggml_concat(ctx->ggml_ctx, img, ref, 1);
                }
            }

            auto out = forward_orig(ctx, img, context, timestep, y, guidance, pe, mod_index_arange, skip_layers,
                                    pulid_id, pulid_id_weight);  // [N, num_tokens, C * patch_size * patch_size]
",
        "            ggml_tensor* luxforge_restore = nullptr;
            if (luxforge_flux_run != nullptr && luxforge_flux_run->keep_rows != nullptr) {
                luxforge_restore = luxforge_flux_run->restore_rows;
                img              = ggml_get_rows(ctx->ggml_ctx, img, luxforge_flux_run->keep_rows);
                img_tokens       = img->ne[1];
            }

            if (ref_latents.size() > 0) {
                for (ggml_tensor* ref : ref_latents) {
                    ref = DiT::pad_and_patchify(ctx, ref, patch_size, patch_size);
                    img = ggml_concat(ctx->ggml_ctx, img, ref, 1);
                }
            }

            auto out = forward_orig(ctx, img, context, timestep, y, guidance, pe, mod_index_arange, skip_layers,
                                    pulid_id, pulid_id_weight);  // [N, num_tokens, C * patch_size * patch_size]
",
    ),
    (
        "                out = ggml_cont(ctx->ggml_ctx, out);
            }

            out = DiT::unpatchify_and_crop(ctx->ggml_ctx, out, H, W, patch_size, patch_size);  // [N, C, H, W]
            return out;
        }

        ggml_tensor* forward(",
        "                out = ggml_cont(ctx->ggml_ctx, out);
            }
            if (luxforge_restore != nullptr) {
                // One zero token after the kept ones: the row every other token takes.
                out = ggml_pad(ctx->ggml_ctx, out, 0, 1, 0, 0);
                out = ggml_get_rows(ctx->ggml_ctx, out, luxforge_restore);
            }

            out = DiT::unpatchify_and_crop(ctx->ggml_ctx, out, H, W, patch_size, patch_size);  // [N, C, H, W]
            return out;
        }

        ggml_tensor* forward(",
    ),
    (
        "            int pos_len = static_cast<int>(pe_vec.size() / config.axes_dim_sum / 2);
            // LOG_VERBOSE(\"pos_len %d\", pos_len);
",
        "            if (luxforge_flux_run != nullptr) {
                LuxforgeFluxRun& run        = *luxforge_flux_run;
                const int64_t position      = config.axes_dim_sum * 2;
                const int64_t text_tokens   = context->ne[1];
                const int64_t image_tokens  = x->ne[0] * x->ne[1] / (config.patch_size * config.patch_size);
                run.reference_tokens        = static_cast<int64_t>(pe_vec.size()) / position - text_tokens - image_tokens;
                run.reference               = LuxforgeFluxRun::Reference::WHOLE;
                run.keep_rows               = nullptr;
                run.restore_rows            = nullptr;
                const bool whole            = run.first_step(timesteps_tensor.data()[0]);
                if (!whole && run.reuse_reference && run.reference_tokens > 0) {
                    auto stored   = get_cache_tensor_by_name(\"luxforge.reference.double.0.k\");
                    run.reference = stored != nullptr && stored->ne[1] == run.reference_tokens
                                        ? LuxforgeFluxRun::Reference::REUSE
                                        : LuxforgeFluxRun::Reference::STORE;
                }
                if (!whole && !run.keep.empty()) {
                    GGML_ASSERT(static_cast<int64_t>(run.restore.size()) == image_tokens);
                    run.keep_rows    = ggml_new_tensor_1d(compute_ctx, GGML_TYPE_I32, run.keep.size());
                    run.restore_rows = ggml_new_tensor_1d(compute_ctx, GGML_TYPE_I32, run.restore.size());
                    set_backend_tensor_data(run.keep_rows, run.keep.data());
                    set_backend_tensor_data(run.restore_rows, run.restore.data());
                }
                pe_vec = luxforge_flux_positions(run, pe_vec, position, text_tokens, image_tokens);
                if (run.reference == LuxforgeFluxRun::Reference::REUSE) {
                    ref_latents.clear();
                }
            }
            int pos_len = static_cast<int>(pe_vec.size() / config.axes_dim_sum / 2);
            // LOG_VERBOSE(\"pos_len %d\", pos_len);
",
    ),
    (
        "            auto runner_ctx = get_context();\n",
        "            auto runner_ctx = get_context(gf);\n",
    ),
];

/// The fourth local change, to ggml's Metal backend: a kernel for `GGML_OP_ROPE_APPLY`, the rotary
/// position embedding stable-diffusion.cpp asks for in one operation wherever the backend has it
/// (`Rope::apply_rope`), and otherwise builds from copies, repeats and products. Upstream has it on
/// the CPU only. The kernel follows the CPU's arithmetic (THIRD_PARTY.md, "Local change").
const ROPE_KERNEL: &str = concat!(
    include_str!("luxforge_metal_rope.h"),
    include_str!("luxforge_rope_apply.metal")
);
/// Beside it, the picture-to-columns step of every convolution, which is most of the autoencoder's
/// time: the same columns, with its threads grouped by pixel rather than by patch.
const IM2COL_KERNEL: &str = include_str!("luxforge_im2col.metal");
const METAL_OPS_PATCHES: &[(&str, &str)] = &[
    (
        "#include \"ggml-metal-tuning.h\"\n",
        concat!(
            "#include \"ggml-metal-tuning.h\"\n",
            include_str!("luxforge_metal_rope.h")
        ),
    ),
    (
        "static int ggml_metal_op_encode_impl(ggml_metal_op_t ctx, int idx) {\n",
        concat!(
            include_str!("luxforge_metal_ops.inc"),
            "static int ggml_metal_op_encode_impl(ggml_metal_op_t ctx, int idx) {\n"
        ),
    ),
    (
        "        case GGML_OP_IM2COL:
            {
",
        "        case GGML_OP_ROPE_APPLY:
            {
                n_fuse = luxforge_metal_op_rope_apply(ctx, idx);
            } break;
        case GGML_OP_IM2COL:
            {
",
    ),
    (
        "    auto pipeline = ggml_metal_library_get_pipeline_im2col(lib, op);\n",
        "    if (KH*KW <= 1024) {
        return luxforge_metal_im2col(ctx, op, args, OW, OH);
    }

    auto pipeline = ggml_metal_library_get_pipeline_im2col(lib, op);\n",
    ),
];
const ROPE_SUPPORT_ANCHOR: &str = "        case GGML_OP_ROPE_BACK:
            return true;
";
const ROPE_SUPPORT: &str = "        case GGML_OP_ROPE_BACK:
            return true;
        case GGML_OP_ROPE_APPLY:
            return op->type == GGML_TYPE_F32 &&
                op->src[0]->type == GGML_TYPE_F32 &&
                op->src[1]->type == GGML_TYPE_F32 &&
                ggml_is_contiguous(op);
";

/// The fifth local change, to the staged engine: the pictures the autoencoder encoded last are
/// kept with the open context, so another candidate of the same fill does not encode them again.
const ENCODE_ANCHOR: &str = "    auto latents = first_stage_model->encode(n_threads, x, vae_tiling_params, circular_x, circular_y);
    if (latents.empty()) {
        return {};
    }
";
const ENCODE_REPLACEMENT: &str = "    sd::Tensor<float> latents;
    if (!luxforge_encoded_supplied(x, latents)) {
        latents = first_stage_model->encode(n_threads, x, vae_tiling_params, circular_x, circular_y);
        if (latents.empty()) {
            return {};
        }
        luxforge_encoded_observed(x, latents);
    }
";

/// Whether a target compiles the runtime: macOS (Metal) and Linux (CPU). The crate's
/// `cfg(luxforge_sdcpp)` is set when it does.
pub fn builds_runtime(target_os: &str) -> bool {
    matches!(target_os, "macos" | "linux")
}

/// Compile the vendored runtime under `root`, `luxforge-diffusion`'s directory, into static
/// libraries in `OUT_DIR` and link them; set `cfg(luxforge_sdcpp)` when this target builds it.
#[allow(dead_code)] // This shared module's probe caller uses only `build_probe`.
pub fn build(root: &Path) {
    build_with_capture(root, false);
}

/// Compile the probe with its conditioning inspection enabled. Production never keeps copies
/// of encoded prompts or their tensors in the shim's inspection store.
#[allow(dead_code)] // This shared module's production caller uses only `build`.
pub fn build_probe(root: &Path) {
    build_with_capture(root, true);
}

fn build_with_capture(root: &Path, capture_conditioning: bool) {
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    println!("cargo:rustc-check-cfg=cfg(luxforge_sdcpp)");
    for watched in ["native", "vendor"] {
        println!("cargo:rerun-if-changed={}", root.join(watched).display());
    }
    if !builds_runtime(&target_os) {
        return;
    }
    println!("cargo:rustc-cfg=luxforge_sdcpp");
    let metal = target_os == "macos";
    let sd = root.join(SD);
    let ggml = root.join(GGML);

    let generated = out.join("generated");
    fs::create_dir_all(generated.join("oniguruma")).unwrap();
    fs::write(
        generated.join("ggml-version.h"),
        format!(
            "#pragma once\n\n#define GGML_VERSION \"{GGML_VERSION}\"\n#define GGML_COMMIT  \"{GGML_COMMIT}\"\n"
        ),
    )
    .unwrap();
    fs::copy(
        root.join("native/oniguruma-config.h"),
        generated.join("oniguruma/config.h"),
    )
    .unwrap();

    // The staged engine, the first patched file.
    let engine = sd.join("src/pipeline/diffusion_engine.cpp");
    let staged = generated.join("diffusion_engine.cpp");
    let text = fs::read_to_string(&engine).unwrap();
    let text = replace_once(&text, HOOK_INCLUDE_ANCHOR, HOOK_INCLUDE);
    let text = replace_once(&text, HOOK_ANCHOR, HOOK_REPLACEMENT);
    let text = replace_once(&text, IGNORE_ANCHOR, IGNORE_REPLACEMENT);
    let text = replace_once(&text, ENCODE_ANCHOR, ENCODE_REPLACEMENT);
    fs::write(&staged, text).unwrap();

    // The staged FLUX transformer, found before the vendored one by the include path.
    let flux = Path::new("model/diffusion/flux.hpp");
    let mut text = fs::read_to_string(sd.join("src").join(flux)).unwrap();
    for (anchor, replacement) in FLUX_PATCHES {
        text = replace_once(&text, anchor, replacement);
    }
    fs::create_dir_all(generated.join("model/diffusion")).unwrap();
    fs::write(generated.join(flux), text).unwrap();

    // The staged Metal context, compiled only on macOS but staged on every target that builds
    // the runtime, so an upstream change that moves an anchor fails a Linux build too.
    let context = ggml.join("src/ggml-metal/ggml-metal-context.m");
    let staged_context = generated.join("ggml-metal-context.m");
    let text = fs::read_to_string(&context).unwrap();
    let text = replace_once(
        &text,
        SLICE_ANCHOR,
        &format!("{SLICE_FUNCTIONS}\n{SLICE_ANCHOR}{SLICE_DISPATCH}"),
    );
    fs::write(&staged_context, text).unwrap();

    // The staged Metal operations and device with the rotary kernel, staged everywhere likewise.
    let mut text = fs::read_to_string(ggml.join("src/ggml-metal/ggml-metal-ops.cpp")).unwrap();
    for (anchor, replacement) in METAL_OPS_PATCHES {
        text = replace_once(&text, anchor, replacement);
    }
    fs::write(generated.join("ggml-metal-ops.cpp"), text).unwrap();
    let text = fs::read_to_string(ggml.join("src/ggml-metal/ggml-metal-device.m")).unwrap();
    let text = replace_once(&text, ROPE_SUPPORT_ANCHOR, ROPE_SUPPORT);
    fs::write(generated.join("ggml-metal-device.m"), text).unwrap();

    let cached = native_cache::Entry::of(
        if capture_conditioning {
            "sdcpp-probe"
        } else {
            "sdcpp"
        },
        root,
        &["native", "vendor"],
    );
    println!(
        "cargo:rerun-if-changed={}",
        root.join("../../tools/native_cache.rs").display()
    );
    if !cached.link(LIBRARY) {
        compile_runtime(root, &generated, capture_conditioning);
        cached.store(LIBRARY);
    }

    if metal {
        for framework in ["Foundation", "Metal", "MetalKit", "Accelerate"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
    // The C++ runtime the archive needs.
    if target_os == "linux" {
        println!("cargo:rustc-link-lib=dylib=stdc++");
    } else {
        println!("cargo:rustc-link-lib=dylib=c++");
    }
}

/// Compile the vendored sources, with the staged files in `generated`, into the static library.
fn compile_runtime(root: &Path, generated: &Path, capture_conditioning: bool) {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let metal = target_os == "macos";
    let sd = root.join(SD);
    let ggml = root.join(GGML);
    let engine = sd.join("src/pipeline/diffusion_engine.cpp");
    let staged = generated.join("diffusion_engine.cpp");
    let staged_context = generated.join("ggml-metal-context.m");
    let common_defines: &[(&str, Option<&str>)] = &[
        ("NDEBUG", None),
        ("GGML_MAX_NAME", Some("160")),
        ("GGML_SCHED_MAX_COPIES", Some("4")),
        ("GGML_USE_CPU", None),
        ("_XOPEN_SOURCE", Some("600")),
    ];
    let mut defines: Vec<(&str, Option<&str>)> = common_defines.to_vec();
    if metal {
        defines.push(("GGML_USE_METAL", None));
        defines.push(("GGML_METAL_EMBED_LIBRARY", None));
        defines.push(("_DARWIN_C_SOURCE", None));
        defines.push(("GGML_USE_ACCELERATE", None));
        defines.push(("ACCELERATE_NEW_LAPACK", None));
        defines.push(("ACCELERATE_LAPACK_ILP64", None));
    }
    if target_os == "linux" {
        defines.push(("_GNU_SOURCE", None));
    }
    // Apple silicon's baseline (dotprod and fp16 arithmetic, no i8mm), so the library runs on
    // every M-series Mac rather than only the one that built it.
    let arch_flags: &[&str] = match (target_os.as_str(), target_arch.as_str()) {
        ("macos", "aarch64") => &["-mcpu=apple-m1"],
        _ => &[],
    };
    let ggml_includes = [
        ggml.join("include"),
        ggml.join("src"),
        ggml.join("src/ggml-cpu"),
        generated.to_path_buf(),
    ];

    let configure = |build: &mut cc::Build, cpp: bool| {
        build
            .opt_level(3)
            .debug(false)
            .warnings(false)
            .extra_warnings(false);
        for (name, value) in &defines {
            build.define(name, *value);
        }
        for flag in arch_flags {
            build.flag(flag);
        }
        if cpp {
            build.cpp(true).std("c++17");
        } else {
            build.std("c11");
        }
    };

    // Every object, archived once at the end.
    let mut objects: Vec<PathBuf> = Vec::new();

    // ggml: C sources.
    let mut c = cc::Build::new();
    configure(&mut c, false);
    c.includes(&ggml_includes);
    for file in [
        "src/ggml.c",
        "src/ggml-alloc.c",
        "src/ggml-quants.c",
        "src/ggml-cpu/ggml-cpu.c",
        "src/ggml-cpu/quants.c",
    ] {
        c.file(ggml.join(file));
    }
    // ggml's per-architecture CPU kernels; THIRD_PARTY.md lists the two vendored.
    let arch = match target_arch.as_str() {
        "aarch64" => "arm",
        "x86_64" => "x86",
        other => panic!(
            "luxforge-diffusion vendors ggml's CPU kernels for aarch64 and x86_64, not {other}"
        ),
    };
    c.file(ggml.join(format!("src/ggml-cpu/arch/{arch}/quants.c")));
    objects.extend(c.compile_intermediates());

    // ggml: C++ sources.
    let mut cpp = cc::Build::new();
    configure(&mut cpp, true);
    cpp.includes(&ggml_includes);
    for file in [
        "src/ggml.cpp",
        "src/ggml-backend.cpp",
        "src/ggml-backend-meta.cpp",
        "src/ggml-backend-reg.cpp",
        "src/ggml-backend-dl.cpp",
        "src/ggml-opt.cpp",
        "src/ggml-threading.cpp",
        "src/gguf.cpp",
        "src/ggml-cpu/ggml-cpu.cpp",
        "src/ggml-cpu/repack.cpp",
        "src/ggml-cpu/iqp.cpp",
        "src/ggml-cpu/hbm.cpp",
        "src/ggml-cpu/traits.cpp",
        "src/ggml-cpu/amx/amx.cpp",
        "src/ggml-cpu/amx/mmq.cpp",
        "src/ggml-cpu/binary-ops.cpp",
        "src/ggml-cpu/unary-ops.cpp",
        "src/ggml-cpu/vec.cpp",
        "src/ggml-cpu/ops.cpp",
    ] {
        cpp.file(ggml.join(file));
    }
    cpp.file(ggml.join(format!("src/ggml-cpu/arch/{arch}/repack.cpp")));
    if metal {
        for file in [
            "src/ggml-metal/ggml-metal.cpp",
            "src/ggml-metal/ggml-metal-device.cpp",
            "src/ggml-metal/ggml-metal-common.cpp",
            "src/ggml-metal/ggml-metal-fusion.cpp",
            "src/ggml-metal/ggml-metal-tuning.cpp",
        ] {
            cpp.file(ggml.join(file));
        }
        // The staged operations find their neighbours' headers here.
        cpp.include(ggml.join("src/ggml-metal"));
        cpp.file(generated.join("ggml-metal-ops.cpp"));
    }
    objects.extend(cpp.compile_intermediates());

    if metal {
        // Objective-C, without ARC as upstream builds it.
        let mut objc = cc::Build::new();
        configure(&mut objc, false);
        objc.includes(&ggml_includes);
        // The staged context finds its neighbours' headers here, as the vendored one does beside
        // them.
        objc.include(ggml.join("src/ggml-metal"));
        objc.file(generated.join("ggml-metal-device.m"));
        objc.file(&staged_context);
        objects.extend(objc.compile_intermediates());

        let mut asm = cc::Build::new();
        asm.flag("-Wno-unused-command-line-argument");
        for kind in METAL_KERNELS {
            asm.file(embed_metal_kernel(&ggml, generated, kind));
        }
        objects.extend(asm.compile_intermediates());
    }

    // Third-party C under stable-diffusion.cpp/thirdparty.
    let third = sd.join("thirdparty");
    let mut tc = cc::Build::new();
    configure(&mut tc, false);
    tc.define("ONIG_STATIC", None)
        .define("UTF8PROC_STATIC", None)
        .include(&third)
        .include(third.join("oniguruma"))
        .include(generated.join("oniguruma"))
        .include(third.join("utf8proc"));
    tc.file(third.join("zip.c"));
    for file in [
        "ascii.c",
        "regcomp.c",
        "regenc.c",
        "regerror.c",
        "regexec.c",
        "regparse.c",
        "st.c",
        "unicode.c",
        "unicode_fold1_key.c",
        "unicode_fold2_key.c",
        "unicode_fold3_key.c",
        "unicode_unfold_key.c",
        "utf8.c",
    ] {
        tc.file(third.join("oniguruma").join(file));
    }
    tc.file(third.join("utf8proc/utf8proc.c"));
    objects.extend(tc.compile_intermediates());

    // stable-diffusion.cpp itself, upstream's source glob, with the staged engine and the local
    // vocabulary and shim sources in place of the generated vocabulary tables.
    let src = sd.join("src");
    let mut sources = Vec::new();
    for dir in [
        "",
        "conditioning",
        "core",
        "extensions",
        "pipeline",
        "runtime",
        "model_io",
        "tokenizers",
    ] {
        sources.extend(cpp_files(&src.join(dir)));
    }
    for entry in fs::read_dir(src.join("model")).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources.extend(cpp_files(&path));
        }
    }
    let excluded = [engine.clone(), src.join("tokenizers/vocab/vocab.cpp")];
    for path in &excluded {
        assert!(path.is_file(), "excluded source missing: {path:?}");
    }
    sources.retain(|path| !excluded.contains(path));
    sources.sort();
    let mut sdb = cc::Build::new();
    configure(&mut sdb, true);
    sdb.define("ONIG_STATIC", None)
        .define("UTF8PROC_STATIC", None)
        .include(generated)
        .include(&sd)
        .include(&src)
        .include(sd.join("include"))
        .include(src.join("core"))
        .include(src.join("pipeline"))
        .include(&third)
        .include(third.join("oniguruma"))
        .include(third.join("utf8proc"))
        .include(root.join("native"))
        .includes(&ggml_includes);
    for source in &sources {
        sdb.file(source);
    }
    sdb.file(&staged);
    sdb.file(root.join("native/vocab.cpp"));
    sdb.file(root.join("native/shim.cpp"));
    sdb.file(root.join("native/metal_check.cpp"));
    if capture_conditioning {
        sdb.define("LUXFORGE_CAPTURE_CONDITIONING", None);
    }
    // version.cpp reads these, as CMake sets them from git.
    sdb.define("SDCPP_BUILD_COMMIT", Some(SD_COMMIT))
        .define("SDCPP_BUILD_VERSION", Some(SD_VERSION));
    objects.extend(sdb.compile_intermediates());

    // One archive of every object: GNU ld resolves an archive's members against each other
    // whatever their order, but not one archive against an earlier one, and stable-diffusion.cpp,
    // its third-party code and ggml's C, C++ and Metal parts call each other in both directions.
    cc::Build::new().objects(&objects).compile("luxforge_sdcpp");
}

fn replace_once(text: &str, anchor: &str, replacement: &str) -> String {
    let count = text.matches(anchor).count();
    assert_eq!(
        count, 1,
        "the local patch's anchor matched {count} times in the vendored source; an upstream update \
         must be reviewed: {anchor:?}"
    );
    text.replacen(anchor, replacement, 1)
}

fn cpp_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("read {dir:?}: {error}"))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "cpp"))
        .collect();
    files.sort();
    files
}

/// Upstream's embed step for one kernel source: the shared kernel headers it includes, then the
/// source, without the internal includes and `#pragma once`, with `ggml-common.h` and
/// `ggml-metal-impl.h` inlined; then an assembly file that places the text between two symbols.
fn embed_metal_kernel(ggml: &Path, generated: &Path, kind: &str) -> PathBuf {
    let metal = ggml.join("src/ggml-metal");
    let source = fs::read_to_string(metal.join(format!("kernels/{kind}.metal"))).unwrap();
    let mut parts = vec![fs::read_to_string(metal.join("kernels/common.h")).unwrap()];
    if source.contains("#include \"dequantize.h\"") {
        parts.push(fs::read_to_string(metal.join("kernels/dequantize.h")).unwrap());
    }
    if source.contains("#include \"quantize.h\"") {
        parts.push(fs::read_to_string(metal.join("kernels/quantize.h")).unwrap());
    }
    parts.push(source);
    let common = fs::read_to_string(ggml.join("src/ggml-common.h")).unwrap();
    let impl_header = fs::read_to_string(metal.join("ggml-metal-impl.h")).unwrap();
    let mut text = String::new();
    for line in parts.concat().lines() {
        if line.contains("#include \"common.h\"")
            || line.contains("#include \"dequantize.h\"")
            || line.contains("#include \"quantize.h\"")
            || line.contains("#pragma once")
        {
            continue;
        }
        if line.contains("__embed_ggml-common.h__") {
            text.push_str(&common);
            if !common.ends_with('\n') {
                text.push('\n');
            }
            continue;
        }
        if line.contains("#include \"ggml-metal-impl.h\"") {
            text.push_str(&impl_header);
            if !impl_header.ends_with('\n') {
                text.push('\n');
            }
            continue;
        }
        text.push_str(line);
        text.push('\n');
    }
    if kind == "rope" {
        text.push_str(ROPE_KERNEL);
    }
    if kind == "conv" {
        text.push_str(IM2COL_KERNEL);
    }
    // The assembly file only names the kernel text, so a compiler cache would answer changed kernels
    // with an old object; the name carries the text's hash.
    let mut digest = DefaultHasher::new();
    text.hash(&mut digest);
    let digest = digest.finish();
    let embedded = generated.join(format!("ggml-metal-embed-{kind}-{digest:016x}.metal"));
    fs::write(&embedded, text).unwrap();
    let asm = generated.join(format!("ggml-metal-embed-{kind}.s"));
    fs::write(
        &asm,
        format!(
            ".section __DATA,__ggml_metallib\n.globl _ggml_metallib_{kind}_start\n_ggml_metallib_{kind}_start:\n.incbin \"{}\"\n.globl _ggml_metallib_{kind}_end\n_ggml_metallib_{kind}_end:\n",
            embedded.display()
        ),
    )
    .unwrap();
    asm
}
