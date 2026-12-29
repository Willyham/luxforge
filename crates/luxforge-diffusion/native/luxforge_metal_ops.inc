// Local: encodes GGML_OP_ROPE_APPLY (luxforge_rope_apply.metal).
static int luxforge_metal_op_rope_apply(ggml_metal_op_t ctx, int idx) {
    ggml_tensor * op = ctx->node(idx);

    const ggml_tensor * x  = op->src[0];
    const ggml_tensor * pe = op->src[1];

    ggml_metal_library_t lib = ctx->lib;
    ggml_metal_encoder_t enc = ctx->enc;

    luxforge_kargs_rope_apply args = {
        /*.pairs       =*/ (int32_t) (x->ne[0]/2),
        /*.tokens      =*/ (int32_t) x->ne[2],
        /*.heads       =*/ (int32_t) x->ne[1],
        /*.interleaved =*/ ggml_get_op_params_i32(op, 0) != 0 ? 1 : 0,
        /*.nb00        =*/ x->nb[0],
        /*.nb01        =*/ x->nb[1],
        /*.nb02        =*/ x->nb[2],
        /*.nb03        =*/ x->nb[3],
        /*.nb10        =*/ pe->nb[0],
        /*.nb11        =*/ pe->nb[1],
        /*.nb12        =*/ pe->nb[2],
        /*.nb13        =*/ pe->nb[3],
    };

    const char * name = "kernel_luxforge_rope_apply_f32";

    ggml_metal_pipeline_with_params pipeline = ggml_metal_library_get_pipeline(lib, name);
    if (!pipeline.pipeline) {
        pipeline = ggml_metal_library_compile_pipeline(lib, name, name, nullptr);
    }

    const int nth = std::min(ggml_metal_pipeline_max_theads_per_threadgroup(pipeline), args.pairs);

    ggml_metal_encoder_set_pipeline(enc, pipeline);
    ggml_metal_encoder_set_bytes   (enc, &args, sizeof(args), 0);
    ggml_metal_encoder_set_buffer  (enc, ggml_metal_get_buffer_id(x),  1);
    ggml_metal_encoder_set_buffer  (enc, ggml_metal_get_buffer_id(pe), 2);
    ggml_metal_encoder_set_buffer  (enc, ggml_metal_get_buffer_id(op), 3);

    ggml_metal_encoder_dispatch_threadgroups(enc, x->ne[1], x->ne[2], x->ne[3], nth, 1, 1);

    return 1;
}

// Local: encodes GGML_OP_IM2COL (luxforge_im2col.metal) with upstream's arguments.
static int luxforge_metal_im2col(ggml_metal_op_t ctx, ggml_tensor * op, const ggml_metal_kargs_im2col & args, int OW, int OH) {
    ggml_metal_library_t lib = ctx->lib;
    ggml_metal_encoder_t enc = ctx->enc;

    const char * name = op->type == GGML_TYPE_F16 ? "kernel_luxforge_im2col_f16" : "kernel_luxforge_im2col_f32";

    ggml_metal_pipeline_with_params pipeline = ggml_metal_library_get_pipeline(lib, name);
    if (!pipeline.pipeline) {
        pipeline = ggml_metal_library_compile_pipeline(lib, name, name, nullptr);
    }

    const int nth = std::min(ggml_metal_pipeline_max_theads_per_threadgroup(pipeline), args.CHW/args.KHW);

    ggml_metal_encoder_set_pipeline(enc, pipeline);
    ggml_metal_encoder_set_bytes   (enc, const_cast<ggml_metal_kargs_im2col *>(&args), sizeof(args), 0);
    ggml_metal_encoder_set_buffer  (enc, ggml_metal_get_buffer_id(op->src[1]), 1);
    ggml_metal_encoder_set_buffer  (enc, ggml_metal_get_buffer_id(op),         2);

    ggml_metal_encoder_dispatch_threadgroups(enc, OW, OH, args.N, nth, 1, 1);

    return 1;
}

