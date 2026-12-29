// The local hooks in StableDiffusionGGML: around get_learned_condition and the autoencoder's encode
// (build.rs stages the one patched file; THIRD_PARTY.md records the change). Defined in shim.cpp.
#pragma once

#include <string>

struct SDCondition;
namespace sd {
template <typename T>
class Tensor;
}

// When the shim holds a supplied conditioning, write it to `out` and answer true; the text
// encoder is then not run.
bool luxforge_condition_supplied(const std::string& text, SDCondition& out);
// Called with every conditioning the text encoder computes.
void luxforge_condition_observed(const std::string& text, const SDCondition& condition);
// Whether the context being opened has no text encoder: its tokenizer is then never used, and
// every prompt must have a supplied conditioning.
bool luxforge_text_encoder_absent();
// When the context encoded exactly this picture lately, write what the autoencoder made of it to
// `out` and answer true; it is then not run.
bool luxforge_encoded_supplied(const sd::Tensor<float>& picture, sd::Tensor<float>& out);
// Called with every picture the autoencoder encodes.
void luxforge_encoded_observed(const sd::Tensor<float>& picture, const sd::Tensor<float>& encoded);
