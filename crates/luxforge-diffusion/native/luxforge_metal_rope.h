// The arguments of the local Metal kernel for GGML_OP_ROPE_APPLY (build.rs stages it;
// THIRD_PARTY.md, "Local change"), shared by the encoder in C++ and the kernel in Metal.

typedef struct {
    int32_t  pairs;       // rotated pairs in a row of the picture's heads
    int32_t  tokens;
    int32_t  heads;
    int32_t  interleaved; // a pair is two neighbours, not one value from each half
    uint64_t nb00;
    uint64_t nb01;
    uint64_t nb02;
    uint64_t nb03;
    uint64_t nb10;
    uint64_t nb11;
    uint64_t nb12;
    uint64_t nb13;
} luxforge_kargs_rope_apply;
