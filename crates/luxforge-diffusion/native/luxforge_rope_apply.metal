
// Local: GGML_OP_ROPE_APPLY, as ggml_compute_forward_rope_apply computes it on the CPU. One
// threadgroup turns one row: head tgpig.x of token tgpig.y of picture tgpig.z.
kernel void kernel_luxforge_rope_apply_f32(
        constant luxforge_kargs_rope_apply & args,
        device const char  * x,
        device const char  * pe,
        device       float * dst,
        ushort  tiitg[[thread_index_in_threadgroup]],
        ushort3 tptg [[threads_per_threadgroup]],
        uint3   tgpig[[threadgroup_position_in_grid]]) {
    device const char * x_row  = x + tgpig.x*args.nb01 + tgpig.y*args.nb02 + tgpig.z*args.nb03;
    device const char * pe_row = pe + tgpig.y*args.nb13;

    const int64_t row = ((int64_t) tgpig.z*args.heads + tgpig.x)*args.tokens + tgpig.y;
    device float * out = dst + row*2*args.pairs;

    for (int j = tiitg; j < args.pairs; j += tptg.x) {
        const int i0 = args.interleaved ? 2*j     : j;
        const int i1 = args.interleaved ? 2*j + 1 : j + args.pairs;

        const float a = *(device const float *) (x_row + i0*args.nb00);
        const float b = *(device const float *) (x_row + i1*args.nb00);

        device const char * turn = pe_row + j*args.nb12;

        const float c = *(device const float *) (turn);
        const float s = *(device const float *) (turn + args.nb11);

        if (args.interleaved) {
            const float neg_s = *(device const float *) (turn + args.nb10);
            const float c1    = *(device const float *) (turn + args.nb10 + args.nb11);

            out[i0] = a*c + b*neg_s;
            out[i1] = a*s + b*c1;
        } else {
            out[i0] = a*c - b*s;
            out[i1] = a*s + b*c;
        }
    }
}
