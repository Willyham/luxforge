// luxforge-diffusion's C ABI over stable-diffusion.cpp: open a context, generate one image at a
// time from an image, a mask and an optional reference, cancel, close; record a text conditioning
// to a file and supply one from a file to a context so it needs no text encoder. Every entry
// catches C++ exceptions and reports failures through a caller-owned message buffer.
//
// A context's own state (whether it has a text encoder, the conditionings supplied to it) is the
// shim's `Context`, not process-wide: the hook in the staged engine reaches it through the context
// the calling thread is inside (`t_current`), which the shim sets around every call into the
// runtime that may consult it (opening the context and generating with it).
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <exception>
#include <fstream>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

#include "conditioning/conditioner.hpp"
#include "luxforge_condition_hook.h"
#include "luxforge_flux_tokens.h"
#include "pipeline/diffusion_engine.h"
#include "stable-diffusion.h"
#ifdef GGML_USE_METAL
#include "ggml-backend.h"
#include "ggml-metal.h"

// Defined by the staged ggml-metal-context.m (native/build.rs, THIRD_PARTY.md "Local change").
extern "C" void luxforge_ggml_metal_set_slice_us(int64_t slice_us);
#endif

extern "C" {

typedef struct {
    const char* diffusion_model;
    const char* vae;
    const char* llm;        // optional text encoder
    const char* tokenizer;  // optional tokenizer.json for the text encoder
    int32_t n_threads;      // <= 0: physical cores
    int32_t flash_attn;
    const char* params_backend;  // optional, upstream's assignment string
} lf_sd_open_options;

typedef struct {
    const uint8_t* init_rgb;  // width * height * 3
    const uint8_t* mask;      // width * height, 255 generates, 0 keeps; NULL for none
    uint32_t width;
    uint32_t height;
    const uint8_t* ref_rgb;  // optional reference image, ref_width * ref_height * 3
    uint32_t ref_width;
    uint32_t ref_height;
    const char* prompt;
    const char* lora_path;  // optional
    float lora_multiplier;
    int32_t steps;
    float cfg_scale;
    float strength;
    int64_t seed;
    const char* sample_method;  // optional, upstream's name
    int32_t token_margin;       // FLUX.2 with a mask and a reference: denoise only the tokens
                                // within this many of the mask's; < 0 for every token
    int32_t reuse_reference;    // compute the reference's keys and values at the second step and
                                // reuse them after it
                                // (the first step runs whole with either)
} lf_sd_request;

// One single-step removal (lf_sd_remove): the whole crop, and the mask of what to remove.
typedef struct {
    const uint8_t* rgb;   // width * height * 3
    const uint8_t* mask;  // width * height, 255 on what to remove, 0 elsewhere
    uint32_t width;       // a multiple of 8
    uint32_t height;
    const char* prompt;  // names a supplied conditioning
    int64_t seed;
} lf_sd_remove_request;

typedef void (*lf_sd_progress_cb)(int32_t step, int32_t steps, float seconds, void* user);

}  // extern "C"

// As upstream's stable-diffusion.cpp defines it, for the removal below, which drives the engine's
// autoencoder and UNet itself.
struct sd_ctx_t {
    StableDiffusionGGML* sd = nullptr;
};

thread_local LuxforgeFluxRun* luxforge_flux_run = nullptr;

namespace {

// Sets `luxforge_flux_run` for the scope of one generation.
struct FluxRun {
    LuxforgeFluxRun run;
    explicit FluxRun(const lf_sd_request& request) {
        if (request.mask == nullptr || request.ref_rgb == nullptr || (request.token_margin < 0 && request.reuse_reference == 0)) {
            return;
        }
        run.reuse_reference = request.reuse_reference != 0;
        if (request.token_margin >= 0) {
            keep_near_mask(request);
        }
        luxforge_flux_run = &run;
    }
    ~FluxRun() { luxforge_flux_run = nullptr; }

    // A FLUX.2 token is 16 pixels square; the mask's are those any of whose pixels it covers.
    void keep_near_mask(const lf_sd_request& request) {
        const int64_t side = 16, w = request.width / side, h = request.height / side, margin = request.token_margin;
        std::vector<char> near(static_cast<size_t>(w * h), 0);
        for (int64_t y = 0; y < h * side; y++) {
            for (int64_t x = 0; x < w * side; x++) {
                if (request.mask[y * request.width + x] > 0) {
                    near[(y / side) * w + x / side] = 1;
                }
            }
        }
        std::vector<char> kept(near.size(), 0);
        for (int64_t y = 0; y < h; y++) {
            for (int64_t x = 0; x < w; x++) {
                if (near[y * w + x] == 0) {
                    continue;
                }
                for (int64_t v = std::max<int64_t>(y - margin, 0); v <= std::min(y + margin, h - 1); v++) {
                    for (int64_t u = std::max<int64_t>(x - margin, 0); u <= std::min(x + margin, w - 1); u++) {
                        kept[v * w + u] = 1;
                    }
                }
            }
        }
        for (size_t token = 0; token < kept.size(); token++) {
            if (kept[token] != 0) {
                run.keep.push_back(static_cast<int32_t>(token));
            }
        }
        int32_t row = 0;
        for (char keep : kept) {
            run.restore.push_back(keep != 0 ? row++ : static_cast<int32_t>(run.keep.size()));
        }
    }
};

// One opened context and what is supplied to it.
struct Context {
    sd_ctx_t* sd             = nullptr;
    bool text_encoder_absent = false;
    std::map<std::string, SDCondition> supplied;
    // The pictures encoded last and what the autoencoder made of each, newest first: another
    // candidate of the same fill encodes the same held-out picture and reference.
    std::vector<std::pair<sd::Tensor<float>, sd::Tensor<float>>> encoded;
};
// A fill's held-out picture and its reference.
constexpr size_t kEncodedKept = 2;

std::mutex g_mutex;
std::string g_last_error;
int g_log_level = SD_LOG_WARN;
#ifdef LUXFORGE_CAPTURE_CONDITIONING
// The qualification probe alone records encoded conditionings for save_condition. Keeping
// them in the editor would retain every Replace prompt and tensor after its model was unloaded.
std::map<std::string, SDCondition> g_observed;
#endif
lf_sd_progress_cb g_progress = nullptr;
void* g_progress_user        = nullptr;
// The context the calling thread is opening or generating with.
thread_local Context* t_current = nullptr;

// Sets `t_current` for the scope of one call into the runtime.
struct Inside {
    explicit Inside(Context* context) : previous(t_current) { t_current = context; }
    ~Inside() { t_current = previous; }
    Context* previous;
};

void log_callback(enum sd_log_level_t level, const char* text, void*) {
    if (level >= SD_LOG_ERROR) {
        std::lock_guard<std::mutex> lock(g_mutex);
        g_last_error = text;
        while (!g_last_error.empty() && (g_last_error.back() == '\n' || g_last_error.back() == '\r')) {
            g_last_error.pop_back();
        }
    }
    if (static_cast<int>(level) >= g_log_level) {
        std::fputs(text, stderr);
    }
}

void progress_callback(int step, int steps, float time, void*) {
    if (g_progress != nullptr) {
        g_progress(step, steps, time, g_progress_user);
    }
}

void install_callbacks() {
    static std::once_flag once;
    std::call_once(once, [] {
        sd_set_log_callback(log_callback, nullptr);
        sd_set_progress_callback(progress_callback, nullptr);
    });
}

void set_error(char* error, size_t error_len, const std::string& message) {
    if (error == nullptr || error_len == 0) {
        return;
    }
    std::snprintf(error, error_len, "%s", message.c_str());
}

std::string take_last_error(const char* fallback) {
    std::lock_guard<std::mutex> lock(g_mutex);
    std::string message = g_last_error.empty() ? std::string(fallback) : g_last_error;
    g_last_error.clear();
    return message;
}

// The conditioning file: "LFSDCOND", u32 version 1, u32 field count, then per field a u32 name
// length, the name, a u32 rank, i64 dimensions and f32 values. Only the float fields a text
// encoder produces are written; a conditioning with anything else is refused.
constexpr char kMagic[8] = {'L', 'F', 'S', 'D', 'C', 'O', 'N', 'D'};

bool only_float_fields(const SDCondition& c) {
    return c.c_t5_ids.empty() && c.c_t5_weights.empty() && c.c_input_ids.empty() &&
           c.c_position_ids.empty() && c.c_token_types.empty() && c.c_vinput_mask.empty() &&
           c.c_image_embeds.empty() && c.c_ref_images.empty() && c.c_ref_audios.empty() &&
           c.c_reference_blocks.empty() && c.extra_c_crossattns.empty() && c.c_concat.empty();
}

void write_field(std::ofstream& out, const char* name, const sd::Tensor<float>& tensor) {
    uint32_t name_len = static_cast<uint32_t>(std::strlen(name));
    out.write(reinterpret_cast<const char*>(&name_len), 4);
    out.write(name, name_len);
    const auto& shape = tensor.shape();
    uint32_t rank     = static_cast<uint32_t>(shape.size());
    out.write(reinterpret_cast<const char*>(&rank), 4);
    for (int64_t dim : shape) {
        out.write(reinterpret_cast<const char*>(&dim), 8);
    }
    const auto& values = tensor.values();
    out.write(reinterpret_cast<const char*>(values.data()), static_cast<std::streamsize>(values.size() * sizeof(float)));
}

std::string save_condition(const SDCondition& c, const char* path) {
    if (!only_float_fields(c)) {
        return "the recorded conditioning holds fields other than c_crossattn and c_vector";
    }
    std::ofstream out(path, std::ios::binary | std::ios::trunc);
    if (!out) {
        return std::string("cannot write ") + path;
    }
    out.write(kMagic, 8);
    uint32_t version = 1;
    uint32_t count   = (c.c_crossattn.empty() ? 0 : 1) + (c.c_vector.empty() ? 0 : 1);
    out.write(reinterpret_cast<const char*>(&version), 4);
    out.write(reinterpret_cast<const char*>(&count), 4);
    if (!c.c_crossattn.empty()) {
        write_field(out, "c_crossattn", c.c_crossattn);
    }
    if (!c.c_vector.empty()) {
        write_field(out, "c_vector", c.c_vector);
    }
    out.close();
    if (!out) {
        return std::string("failed writing ") + path;
    }
    return "";
}

// A null output validates the whole file's shape and length without allocating its tensor
// payloads: generator admission can reject bad conditioning before opening model weights.
std::string load_condition(const char* path, SDCondition* c) {
    std::ifstream in(path, std::ios::binary);
    if (!in) {
        return std::string("cannot read ") + path;
    }
    in.seekg(0, std::ios::end);
    const auto file_bytes = in.tellg();
    in.seekg(0, std::ios::beg);
    if (!in || file_bytes < 16) {
        return std::string(path) + ": truncated";
    }
    char magic[8];
    uint32_t version = 0;
    uint32_t count   = 0;
    in.read(magic, 8);
    in.read(reinterpret_cast<char*>(&version), 4);
    in.read(reinterpret_cast<char*>(&count), 4);
    if (!in || std::memcmp(magic, kMagic, 8) != 0 || version != 1 || count > 2) {
        return std::string(path) + " is not a version 1 conditioning file";
    }
    for (uint32_t i = 0; i < count; i++) {
        uint32_t name_len = 0;
        in.read(reinterpret_cast<char*>(&name_len), 4);
        if (!in || name_len > 64) {
            return std::string(path) + ": bad field name";
        }
        std::string name(name_len, '\0');
        in.read(name.data(), name_len);
        uint32_t rank = 0;
        in.read(reinterpret_cast<char*>(&rank), 4);
        if (!in || rank == 0 || rank > 8) {
            return std::string(path) + ": bad rank";
        }
        std::vector<int64_t> shape(rank);
        int64_t elements = 1;
        for (auto& dim : shape) {
            in.read(reinterpret_cast<char*>(&dim), 8);
            if (!in || dim <= 0 || dim > (1 << 24)) {
                return std::string(path) + ": bad dimension";
            }
            // Check before multiplying: eight individually legal dimensions can overflow i64.
            if (elements > (int64_t(1) << 28) / dim) {
                return std::string(path) + ": field too large";
            }
            elements *= dim;
        }
        const auto payload_bytes = static_cast<std::streamoff>(elements * sizeof(float));
        const auto position = in.tellg();
        if (!in || position < 0 || payload_bytes > file_bytes - position) {
            return std::string(path) + ": truncated";
        }
        if (name != "c_crossattn" && name != "c_vector") {
            return std::string(path) + ": unknown field " + name;
        }
        if (c == nullptr) {
            in.seekg(payload_bytes, std::ios::cur);
        } else {
            std::vector<float> values(static_cast<size_t>(elements));
            in.read(reinterpret_cast<char*>(values.data()), payload_bytes);
            if (!in) {
                return std::string(path) + ": truncated";
            }
            sd::Tensor<float> tensor(shape, std::move(values));
            if (name == "c_crossattn") {
                c->c_crossattn = std::move(tensor);
            } else {
                c->c_vector = std::move(tensor);
            }
        }
    }
    if (in.peek() != std::char_traits<char>::eof()) {
        return std::string(path) + ": trailing bytes";
    }
    return "";
}

// The single-step removal model (OSOR on SDXL inpainting) is distilled to one timestep.
constexpr int kRemoveTimestep = 400;
constexpr int kRemovePooled   = 1280;

// SDXL's cumulative alpha at `timestep`: a scaled-linear schedule of 1000 steps.
float sdxl_alpha_cumprod(int timestep) {
    double product = 1.0;
    const double first = std::sqrt(0.00085), last = std::sqrt(0.012);
    for (int i = 0; i <= timestep; i++) {
        const double beta = first + (last - first) * i / 999.0;
        product *= 1.0 - beta * beta;
    }
    return static_cast<float>(product);
}

// SDXL's vector conditioning: the pooled text encoding, then each size value's 256-wide timestep
// embedding (cosines, then sines): original height and width, no crop offset, target size.
sd::Tensor<float> sdxl_vector(const sd::Tensor<float>& pooled, uint32_t width, uint32_t height) {
    std::vector<float> values(pooled.values().begin(), pooled.values().end());
    const float h = static_cast<float>(height), w = static_cast<float>(width);
    for (float size : {h, w, 0.f, 0.f, h, w}) {
        for (int part = 0; part < 2; part++) {
            for (int i = 0; i < 128; i++) {
                const double angle = size * std::exp(-std::log(10000.0) * i / 128.0);
                values.push_back(static_cast<float>(part == 0 ? std::cos(angle) : std::sin(angle)));
            }
        }
    }
    const auto count = static_cast<int64_t>(values.size());
    return sd::Tensor<float>({count, 1}, std::move(values));
}

// One removal: the crop's latents noised to the model's timestep, one UNet pass over them with the
// mask and the clean latents beside, and its answer decoded. The UNet's fifth output channel is
// the model's own mask of what it changed (the object, its shadow and its reflections): latents
// outside it are the crop's, and `out_alpha` returns it enlarged to the crop.
std::string remove_object(Context* context, const lf_sd_remove_request* request, uint8_t* out_rgb, uint8_t* out_alpha) {
    StableDiffusionGGML* sd = context->sd->sd;
    if (sd->version != VERSION_SDXL_INPAINT) {
        return "the opened model is not an SDXL inpainting UNet";
    }
    auto found = context->supplied.find(request->prompt);
    if (found == context->supplied.end() || found->second.c_crossattn.empty() ||
        found->second.c_vector.numel() != kRemovePooled) {
        return "no removal conditioning was supplied for the prompt";
    }
    StableDiffusionGGML::ExecutionScope execution(*sd);
    if (!execution.ready) {
        return "the context is busy or its files changed";
    }
    const auto cancelled = [&] { return sd->get_cancel_flag() == SD_CANCEL_ALL; };
    const int64_t width = request->width, height = request->height;
    const int64_t w = width / 8, h = height / 8, area = w * h;

    sd::Tensor<float> image({width, height, 3, 1});
    for (int64_t c = 0; c < 3; c++) {
        for (int64_t i = 0; i < width * height; i++) {
            image[c * width * height + i] = request->rgb[i * 3 + c] / 255.f;
        }
    }
    sd->rng->manual_seed(request->seed);
    const sd::Tensor<float> known = sd->encode_first_stage(image);
    if (known.empty() || known.numel() != area * 4) {
        return take_last_error("the crop could not be encoded");
    }
    if (cancelled()) {
        return "cancelled";
    }

    // The mask at latent size, set wherever any of a latent's pixels is, then the clean latents.
    sd::Tensor<float> beside = sd::Tensor<float>::zeros({w, h, 5, 1});
    for (int64_t y = 0; y < height; y++) {
        for (int64_t x = 0; x < width; x++) {
            if (request->mask[y * width + x] > 127) {
                beside[(y / 8) * w + x / 8] = 1.f;
            }
        }
    }
    std::copy_n(known.values().begin(), area * 4, beside.values().begin() + area);

    const float alpha_cumprod = sdxl_alpha_cumprod(kRemoveTimestep);
    const float signal = std::sqrt(alpha_cumprod), sigma = std::sqrt(1.f - alpha_cumprod);
    sd->rng->manual_seed(request->seed);
    const sd::Tensor<float> noised =
        known * signal + sd::Tensor<float>::randn(known.shape(), sd->rng) * sigma;

    const sd::Tensor<float> timesteps({1}, std::vector<float>{static_cast<float>(kRemoveTimestep)});
    const sd::Tensor<float> vector = sdxl_vector(found->second.c_vector, request->width, request->height);
    DiffusionParams params;
    params.x         = &noised;
    params.timesteps = &timesteps;
    params.context   = &found->second.c_crossattn;
    params.c_concat  = &beside;
    params.y         = &vector;
    params.extra     = UNetDiffusionExtra{};
    const sd::Tensor<float> answer = sd->diffusion_model->compute(sd->n_threads, params);
    if (answer.empty() || answer.numel() != area * 5) {
        return take_last_error("the UNet did not answer noise and a mask");
    }
    if (cancelled()) {
        return "cancelled";
    }

    sd::Tensor<float> latents = known;
    std::vector<float> alpha(static_cast<size_t>(area));
    for (int64_t i = 0; i < area; i++) {
        alpha[i] = 1.f / (1.f + std::exp(-answer[area * 4 + i]));
        for (int64_t c = 0; c < 4; c++) {
            const int64_t at    = c * area + i;
            const float removed = (noised[at] - sigma * answer[at]) / signal;
            latents[at]         = removed * alpha[i] + known[at] * (1.f - alpha[i]);
        }
    }
    sd->diffusion_model->runner_end();
    const sd::Tensor<float> decoded = sd->decode_first_stage(latents);
    if (decoded.empty() || decoded.numel() != width * height * 3) {
        return take_last_error("the removal could not be decoded");
    }
    const auto code = [](float value) {
        return static_cast<uint8_t>(std::lround(std::min(std::max(value, 0.f), 1.f) * 255.f));
    };
    for (int64_t y = 0; y < height; y++) {
        const float fy   = std::min(std::max((y + 0.5f) / 8.f - 0.5f, 0.f), static_cast<float>(h - 1));
        const int64_t y0 = static_cast<int64_t>(fy), y1 = std::min(y0 + 1, h - 1);
        for (int64_t x = 0; x < width; x++) {
            const float fx   = std::min(std::max((x + 0.5f) / 8.f - 0.5f, 0.f), static_cast<float>(w - 1));
            const int64_t x0 = static_cast<int64_t>(fx), x1 = std::min(x0 + 1, w - 1);
            const float top    = alpha[y0 * w + x0] + (alpha[y0 * w + x1] - alpha[y0 * w + x0]) * (fx - x0);
            const float bottom = alpha[y1 * w + x0] + (alpha[y1 * w + x1] - alpha[y1 * w + x0]) * (fx - x0);
            const int64_t at   = y * width + x;
            out_alpha[at]      = code(top + (bottom - top) * (fy - y0));
            for (int64_t c = 0; c < 3; c++) {
                out_rgb[at * 3 + c] = code(decoded[c * width * height + at]);
            }
        }
    }
    return "";
}

}  // namespace

bool luxforge_condition_supplied(const std::string& text, SDCondition& out) {
    Context* context = t_current;
    if (context == nullptr) {
        return false;
    }
    auto found = context->supplied.find(text);
    if (found == context->supplied.end()) {
        if (context->text_encoder_absent) {
            throw std::runtime_error("no text encoder is loaded and no conditioning was supplied for the prompt \"" + text + "\"");
        }
        return false;
    }
    out = found->second;
    return true;
}

bool luxforge_encoded_supplied(const sd::Tensor<float>& picture, sd::Tensor<float>& out) {
    if (t_current == nullptr) {
        return false;
    }
    for (const auto& [known, encoded] : t_current->encoded) {
        if (known.shape() == picture.shape() &&
            std::memcmp(known.data(), picture.data(), size_t(picture.numel()) * sizeof(float)) == 0) {
            out = encoded;
            return true;
        }
    }
    return false;
}

void luxforge_encoded_observed(const sd::Tensor<float>& picture, const sd::Tensor<float>& encoded) {
    if (t_current == nullptr) {
        return;
    }
    auto& kept = t_current->encoded;
    kept.emplace(kept.begin(), picture, encoded);
    if (kept.size() > kEncodedKept) {
        kept.resize(kEncodedKept);
    }
}

bool luxforge_text_encoder_absent() {
    return t_current != nullptr && t_current->text_encoder_absent;
}

void luxforge_condition_observed(const std::string& text, const SDCondition& condition) {
#ifdef LUXFORGE_CAPTURE_CONDITIONING
    std::lock_guard<std::mutex> lock(g_mutex);
    g_observed[text] = condition;
#else
    (void)text;
    (void)condition;
#endif
}

extern "C" {

void lf_sd_set_log_level(int32_t level) {
    g_log_level = level;
    install_callbacks();
}

void lf_sd_set_progress(lf_sd_progress_cb cb, void* user) {
    install_callbacks();
    std::lock_guard<std::mutex> lock(g_mutex);
    g_progress      = cb;
    g_progress_user = user;
}

const char* lf_sd_system_info(void) {
    return sd_get_system_info();
}

// Compile the Metal kernels on this machine (the first time; the system caches them) by opening
// and closing the Metal backend, so a context's first generation does not. Nothing to do on a CPU
// build. Answers 0, or 1 with a message when the backend cannot be opened.
int32_t lf_sd_warm(char* error, size_t error_len) {
    install_callbacks();
#ifdef GGML_USE_METAL
    try {
        ggml_backend_t backend = ggml_backend_metal_init();
        if (backend == nullptr) {
            set_error(error, error_len, take_last_error("the Metal backend did not open"));
            return 1;
        }
        ggml_backend_free(backend);
    } catch (const std::exception& e) {
        set_error(error, error_len, e.what());
        return 1;
    }
#else
    (void)error;
    (void)error_len;
#endif
    return 0;
}

// Run Metal graphs in slices of about `slice_us` microseconds of GPU time, each waited for before
// the next, or whole as upstream does for 0 or less. Process-wide, as the Metal backend's queue is;
// nothing on a CPU build.
void lf_sd_set_gpu_slice_us(int64_t slice_us) {
#ifdef GGML_USE_METAL
    luxforge_ggml_metal_set_slice_us(slice_us);
#else
    (void)slice_us;
#endif
}

// The sampler and scheduler a context denoises with by default, as upstream names them.
const char* lf_sd_default_sampler(const Context* ctx) {
    return sd_sample_method_name(sd_get_default_sample_method(ctx->sd));
}

const char* lf_sd_default_scheduler(const Context* ctx) {
    return sd_scheduler_name(sd_get_default_scheduler(ctx->sd, sd_get_default_sample_method(ctx->sd)));
}

Context* lf_sd_open(const lf_sd_open_options* options, char* error, size_t error_len) {
    install_callbacks();
    try {
        auto context                 = std::make_unique<Context>();
        context->text_encoder_absent = options->llm == nullptr || options->llm[0] == '\0';
        Inside inside(context.get());
        sd_ctx_params_t params;
        sd_ctx_params_init(&params);
        params.diffusion_model_path = options->diffusion_model;
        params.vae_path             = options->vae;
        params.llm_path             = options->llm;
        params.tokenizer            = options->tokenizer;
        params.n_threads            = options->n_threads > 0 ? options->n_threads : sd_get_num_physical_cores();
        params.diffusion_flash_attn = options->flash_attn != 0;
        params.flash_attn           = options->flash_attn != 0;
        if (options->params_backend != nullptr) {
            params.params_backend = options->params_backend;
        }
        context->sd = new_sd_ctx(&params);
        if (context->sd == nullptr) {
            set_error(error, error_len, take_last_error("new_sd_ctx failed"));
            return nullptr;
        }
        return context.release();
    } catch (const std::exception& e) {
        set_error(error, error_len, e.what());
    } catch (...) {
        set_error(error, error_len, "unknown exception in lf_sd_open");
    }
    return nullptr;
}

void lf_sd_close(Context* ctx) {
    if (ctx != nullptr) {
        free_sd_ctx(ctx->sd);
        delete ctx;
    }
}

// Callable from any thread while a generation runs: upstream sets an atomic flag it checks at
// every sampling step and between its encode and decode stages.
void lf_sd_cancel(Context* ctx) {
    if (ctx != nullptr) {
        sd_cancel_generation(ctx->sd, SD_CANCEL_ALL);
    }
}

const char* lf_sd_model_version(const Context* ctx) {
    return sd_get_model_version_name(ctx->sd);
}

int32_t lf_sd_generate(Context* context, const lf_sd_request* request, uint8_t* out_rgb, char* error, size_t error_len) {
    try {
        Inside inside(context);
        sd_ctx_t* ctx = context->sd;
        sd_cancel_generation(ctx, SD_CANCEL_RESET);
        std::vector<uint8_t> init(request->init_rgb, request->init_rgb + size_t(request->width) * request->height * 3);
        std::vector<uint8_t> mask;
        if (request->mask != nullptr) {
            mask.assign(request->mask, request->mask + size_t(request->width) * request->height);
        }
        std::vector<uint8_t> ref;
        sd_image_t ref_image{};
        if (request->ref_rgb != nullptr) {
            ref.assign(request->ref_rgb, request->ref_rgb + size_t(request->ref_width) * request->ref_height * 3);
            ref_image = sd_image_t{request->ref_width, request->ref_height, 3, ref.data()};
        }
        sd_lora_t lora{};
        sd_img_gen_params_t params;
        sd_img_gen_params_init(&params);
        if (request->lora_path != nullptr) {
            lora.is_high_noise = false;
            lora.multiplier    = request->lora_multiplier;
            lora.path          = request->lora_path;
            params.loras       = &lora;
            params.lora_count  = 1;
        }
        params.prompt          = request->prompt != nullptr ? request->prompt : "";
        params.negative_prompt = "";
        params.init_image      = sd_image_t{request->width, request->height, 3, init.data()};
        if (!mask.empty()) {
            params.mask_image = sd_image_t{request->width, request->height, 1, mask.data()};
        }
        // The reference is encoded at its own size: by default stable-diffusion.cpp resizes it to
        // the output's area (up to 1024²), which would undo a smaller reference.
        std::string ref_args;
        if (!ref.empty()) {
            params.ref_images       = &ref_image;
            params.ref_images_count = 1;
            ref_args = "vae_input_max_pixels=" + std::to_string(uint64_t(request->ref_width) * request->ref_height);
            params.ref_image_args = ref_args.c_str();
        }
        params.width                                = static_cast<int>(request->width);
        params.height                               = static_cast<int>(request->height);
        params.strength                             = request->strength;
        params.seed                                 = request->seed;
        params.batch_count                          = 1;
        params.sample_params.sample_steps           = request->steps;
        params.sample_params.guidance.txt_cfg       = request->cfg_scale;
        if (request->sample_method != nullptr) {
            params.sample_params.sample_method = str_to_sample_method(request->sample_method);
        }
        sd_image_t* images = nullptr;
        int count          = 0;
        const FluxRun flux_run(*request);
        bool ok            = generate_image(ctx, &params, &images, &count);
        if (!ok || images == nullptr || count < 1) {
            set_error(error, error_len, take_last_error("generate_image produced no image"));
            if (images != nullptr) {
                for (int i = 0; i < count; i++) {
                    std::free(images[i].data);
                }
                std::free(images);
            }
            return 1;
        }
        int32_t status = 0;
        if (images[0].width != request->width || images[0].height != request->height || images[0].channel != 3) {
            set_error(error, error_len, "generate_image returned an image of another size or format");
            status = 1;
        } else {
            std::memcpy(out_rgb, images[0].data, size_t(request->width) * request->height * 3);
        }
        for (int i = 0; i < count; i++) {
            std::free(images[i].data);
        }
        std::free(images);
        return status;
    } catch (const std::exception& e) {
        set_error(error, error_len, e.what());
    } catch (...) {
        set_error(error, error_len, "unknown exception in lf_sd_generate");
    }
    return 1;
}

// Remove what the mask covers in one step, writing the whole crop to `out_rgb` and the model's own
// mask of what it changed to `out_alpha` (width * height). Upstream's cancel is checked between
// the encode, the UNet and the decode.
int32_t lf_sd_remove(Context* context, const lf_sd_remove_request* request, uint8_t* out_rgb, uint8_t* out_alpha, char* error, size_t error_len) {
    try {
        Inside inside(context);
        sd_cancel_generation(context->sd, SD_CANCEL_RESET);
        const std::string message = remove_object(context, request, out_rgb, out_alpha);
        if (message.empty()) {
            return 0;
        }
        set_error(error, error_len, message);
    } catch (const std::exception& e) {
        set_error(error, error_len, e.what());
    } catch (...) {
        set_error(error, error_len, "unknown exception in lf_sd_remove");
    }
    return 1;
}

// Write the conditioning the text encoder last computed for `text` to `path`.
int32_t lf_sd_condition_save(const char* text, const char* path, char* error, size_t error_len) {
#ifdef LUXFORGE_CAPTURE_CONDITIONING
    try {
        SDCondition condition;
        {
            std::lock_guard<std::mutex> lock(g_mutex);
            auto found = g_observed.find(text);
            if (found == g_observed.end()) {
                set_error(error, error_len, "no conditioning was computed for that text");
                return 1;
            }
            condition = found->second;
        }
        std::string message = save_condition(condition, path);
        if (!message.empty()) {
            set_error(error, error_len, message);
            return 1;
        }
        return 0;
    } catch (const std::exception& e) {
        set_error(error, error_len, e.what());
    }
    return 1;
#else
    (void)text;
    (void)path;
    set_error(error, error_len, "conditioning capture is disabled outside the qualification probe");
    return 1;
#endif
}

// Supply the conditioning in `path` to `ctx` for `text`, or with a NULL path stop supplying one.
// Not called while `ctx` generates.
int32_t lf_sd_condition_validate(const char* path, char* error, size_t error_len) {
    try {
        const std::string message = load_condition(path, nullptr);
        if (message.empty()) {
            return 0;
        }
        set_error(error, error_len, message);
    } catch (const std::exception& e) {
        set_error(error, error_len, e.what());
    } catch (...) {
        set_error(error, error_len, "unknown exception validating conditioning");
    }
    return 1;
}

int32_t lf_sd_condition_supply(Context* ctx, const char* text, const char* path, char* error, size_t error_len) {
    try {
        if (path == nullptr) {
            ctx->supplied.erase(text);
            return 0;
        }
        SDCondition condition;
        std::string message = load_condition(path, &condition);
        if (!message.empty()) {
            set_error(error, error_len, message);
            return 1;
        }
        ctx->supplied[text] = std::move(condition);
        return 0;
    } catch (const std::exception& e) {
        set_error(error, error_len, e.what());
    }
    return 1;
}

}  // extern "C"
