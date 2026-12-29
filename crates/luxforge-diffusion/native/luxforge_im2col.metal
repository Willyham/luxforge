
// Local: GGML_OP_IM2COL with the threads of a group shared over a pixel's channels, each writing
// its channel's whole patch. Upstream gives each channel of each pixel a group of one patch, nine
// threads for a 3 by 3 kernel. One group makes column tgpig.x of row tgpig.y of picture tgpig.z.
template <typename T>
kernel void kernel_luxforge_im2col(
        constant ggml_metal_kargs_im2col & args,
        device const float * x,
        device           T * dst,
        ushort  tiitg[[thread_index_in_threadgroup]],
        ushort3 tptg [[threads_per_threadgroup]],
        uint3   tgpig[[threadgroup_position_in_grid]],
        uint3   tgpg [[threadgroups_per_grid]]) {
    const int channels = args.CHW/args.KHW;

    const int left = (int) tgpig.x*args.s0 - args.p0;
    const int top  = (int) tgpig.y*args.s1 - args.p1;

    device const float * picture = x + tgpig.z*args.ofs0;
    device           T * column  = dst + (((int64_t) tgpig.z*tgpg.y + tgpig.y)*tgpg.x + tgpig.x)*args.CHW;

    for (int channel = tiitg; channel < channels; channel += tptg.x) {
        device const float * plane = picture + channel*args.ofs1;
        device           T * patch = column + channel*args.KHW;

        for (int ikh = 0; ikh < args.KH; ikh++) {
            const int  iih    = top + ikh*args.d1;
            const bool inside = iih >= 0 && iih < args.IH;

            for (int ikw = 0; ikw < args.KW; ikw++) {
                const int iiw = left + ikw*args.d0;

                *patch++ = inside && iiw >= 0 && iiw < args.IW ? T(plane[(int64_t) iih*args.IW + iiw]) : T(0.0f);
            }
        }
    }
}

template [[host_name("kernel_luxforge_im2col_f32")]] kernel void kernel_luxforge_im2col<float>(constant ggml_metal_kargs_im2col &, device const float *, device float *, ushort, ushort3, uint3, uint3);
template [[host_name("kernel_luxforge_im2col_f16")]] kernel void kernel_luxforge_im2col<half>(constant ggml_metal_kargs_im2col &, device const float *, device half *, ushort, ushort3, uint3, uint3);
