//! The generative models `luxforge.ai` offers and how a run installs one.
//!
//! **The qualified model** ([`KLEIN`]) is FLUX.2 klein 4B, Q4_0, with fal's object removal LoRA
//! and the prompt-free removal conditioning, run by `luxforge-diffusion` (stable-diffusion.cpp)
//! under the backend name `metal` on macOS and `diffusion-cpu` on Linux. Its weights come from
//! their publishers on Hugging Face, pinned by revision, length and SHA-256; the conditioning is a
//! file the project computes and publishes on its GitHub releases. Its text encoder, which only
//! Replace needs, is a separate, optional resource, held loaded with the model by a second
//! `local-runtime` capability. Every run offers it.
//!
//! **The developer model** is the deterministic fake generator
//! ([`crate::inference::fake::FakeInference`]), which a developer host serves under the backend
//! name [`crate::inference::fake::FAKE_HOST_BACKEND`]; its resources are two small pinned files
//! whose URLs lie under the reserved `.invalid` domain, which never resolves. A developer run offers
//! it before the qualified model and installs it through the ordinary download grant and install
//! job, its transport wrapped in [`DeveloperModels`], which answers exactly those URLs from memory
//! and passes every other request to the transport it wraps. A host without the wrapper cannot
//! install them: the download fails, and nothing reaches the network.
//!
//! The file names inside a model's directory are the contract with `luxforge-diffusion`, whose
//! tests hold its layout to these descriptors.
use crate::{
    Error,
    capabilities::{
        descriptor::{
            CapabilityDescriptor, CapabilityKind, ModelKind, ResourceDescriptor, ResourceFile,
        },
        transport::{Method, SendOptions, Transport, TransportRequest, TransportResponse},
    },
    inference::Precision,
};
use std::{
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// The origin every developer model's URL is under.
pub(crate) const DEVELOPER_ORIGIN: &str = "https://developer.luxforge.invalid";

const GIB: u64 = 1024 * 1024 * 1024;

/// A generator's install purpose: the model that removes and fills. The desktop's consent notice
/// is titled by what precedes the colon and reads the rest as its first line.
const GENERATOR_PURPOSE: &str = "Set up AI editing: this downloads the model that removes objects \
    and fills in parts of a photo. It runs on this computer, so your photos stay on it";
/// The finder's install purpose, as [`GENERATOR_PURPOSE`]: it is part of the same setup.
const FINDER_PURPOSE: &str = "Set up AI editing: this downloads the model that finds an object's \
    shadow and reflection, so they go with it. It runs on this computer, so your photos stay on it";
/// A text encoder's install purpose: Replace, the add-on that reads a prompt.
const TEXT_ENCODER_PURPOSE: &str = "Add Replace: this downloads the model that reads what you \
    describe, so Replace can fill with it. It runs on this computer, so your photos stay on it";

/// A published file's download: its pinned URL and length.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Published {
    pub(crate) url: &'static str,
    pub(crate) bytes: u64,
}

/// A further file of a model's resource, installed beside its own file under `name`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FurtherFile {
    pub(crate) name: &'static str,
    pub(crate) url: &'static str,
    pub(crate) bytes: u64,
    pub(crate) sha256: &'static str,
    pub(crate) format: &'static str,
}

/// One installable resource of a model: its own file, any further files, and the capability that
/// installs it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ModelFile {
    pub(crate) resource: &'static str,
    pub(crate) title: &'static str,
    /// What installing it is for, in the feature's words, as the consent notice's first line says
    /// it: the model's name is in the rest of the disclosure and in Settings › Models.
    pub(crate) purpose: &'static str,
    pub(crate) version: &'static str,
    /// A developer fixture's whole content, which [`DeveloperModels`] serves; empty for a
    /// published file.
    pub(crate) bytes: &'static [u8],
    /// Where a published file comes from; `None` for a developer fixture.
    pub(crate) published: Option<Published>,
    pub(crate) sha256: &'static str,
    pub(crate) format: &'static str,
    pub(crate) license: &'static str,
    pub(crate) provenance: &'static str,
    /// The `download-artifact` capability that installs it.
    pub(crate) download: &'static str,
    pub(crate) files: &'static [FurtherFile],
    pub(crate) tradeoff: Option<&'static str>,
    /// What the weights' licence forbids, which the consent disclosure says.
    pub(crate) use_restriction: Option<&'static str>,
    pub(crate) min_memory_bytes: Option<u64>,
    pub(crate) redirect_origins: &'static [&'static str],
}

impl ModelFile {
    pub(crate) fn url(&self) -> String {
        match self.published {
            Some(published) => published.url.into(),
            None => format!(
                "{DEVELOPER_ORIGIN}/models/{}/{}/{}.bin",
                self.resource, self.version, self.resource
            ),
        }
    }

    /// The own file's length.
    pub(crate) fn length(&self) -> u64 {
        self.published
            .map_or(self.bytes.len() as u64, |published| published.bytes)
    }

    pub(crate) fn descriptor(&self) -> ResourceDescriptor {
        ResourceDescriptor {
            id: self.resource.into(),
            title: self.title.into(),
            version: self.version.into(),
            url: self.url(),
            bytes: self.length(),
            sha256: self.sha256.into(),
            format: self.format.into(),
            license: self.license.into(),
            provenance: self.provenance.into(),
            redirect_origins: self
                .redirect_origins
                .iter()
                .map(|origin| (*origin).into())
                .collect(),
            files: self
                .files
                .iter()
                .map(|file| ResourceFile {
                    name: file.name.into(),
                    url: file.url.into(),
                    bytes: file.bytes,
                    sha256: file.sha256.into(),
                })
                .collect(),
            tradeoff: self.tradeoff.map(Into::into),
            use_restriction: self.use_restriction.map(Into::into),
            min_memory_bytes: self.min_memory_bytes,
            flag: None,
        }
    }

    pub(crate) fn capability(&self) -> CapabilityDescriptor {
        CapabilityDescriptor {
            id: self.download.into(),
            kind: CapabilityKind::DownloadArtifact {
                resource: self.resource.into(),
            },
            purpose: self.purpose.into(),
        }
    }

    /// The format of the installed file named `name`: the own file's, or a further file's.
    pub(crate) fn format_of(&self, name: &str) -> Option<&'static str> {
        if name == self.resource {
            return Some(self.format);
        }
        self.files
            .iter()
            .find(|file| file.name == name)
            .map(|file| file.format)
    }
}

/// The `local-runtime` capability that holds a model's text encoder loaded with its generator, for
/// prompts: its resource is the text encoder and it opens with the generator's.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PromptRuntime {
    pub(crate) id: &'static str,
    pub(crate) resident_bytes: u64,
}

/// The model that says what a removal takes away: shown the scene around the region, it answers
/// the object with its shadow and reflection, and its picture of the place without them, which
/// the generator then starts from.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RegionFinder {
    pub(crate) file: ModelFile,
    /// The `local-runtime` capability that holds it loaded.
    pub(crate) runtime: &'static str,
    pub(crate) resident_bytes: u64,
    /// The largest square side it runs at, and the smaller ones, ascending.
    pub(crate) side: u32,
    pub(crate) smaller_sides: &'static [u32],
    /// The context it sees on every side of the region, as a share of its longer side
    /// (`fill::crop::plan_crop`): enough to tell the object's shadow from the ground's own.
    pub(crate) context_share: f64,
}

impl RegionFinder {
    /// Whether it runs at `side`.
    pub(crate) fn runs_at(&self, side: u32) -> bool {
        side == self.side || self.smaller_sides.contains(&side)
    }

    /// The side it runs at over a square crop of `crop` stage pixels.
    pub(crate) fn side_for(&self, crop: u32) -> u32 {
        side_for(self.side, self.smaller_sides, crop)
    }
}

/// The smallest of `smaller` (ascending) that holds a crop of `crop` stage pixels unreduced, or
/// `side`.
fn side_for(side: u32, smaller: &[u32], crop: u32) -> u32 {
    smaller
        .iter()
        .copied()
        .find(|&side| crop <= side)
        .unwrap_or(side)
}

/// One generative model the Generative tier offers.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GenerativeModel {
    /// The model's identity in a request's `model`: its generator resource's.
    pub(crate) id: &'static str,
    pub(crate) generator: ModelFile,
    /// The `local-runtime` capability that holds the generator loaded.
    pub(crate) runtime: &'static str,
    pub(crate) resident_bytes: u64,
    pub(crate) backends: &'static [&'static str],
    pub(crate) precision: Precision,
    /// The largest square side the model generates at.
    pub(crate) side: u32,
    /// Smaller sides it was qualified at, ascending: a region whose crop fits one is generated
    /// there, since a larger side would only enlarge the crop.
    pub(crate) smaller_sides: &'static [u32],
    /// Denoising steps per candidate, and the last of them a removal runs when it starts from the
    /// finder's picture.
    pub(crate) steps: u32,
    pub(crate) refining_steps: u32,
    /// The model that finds what a removal takes away; a Replace fills the region as it is.
    pub(crate) finder: Option<RegionFinder>,
    /// The text encoder a prompt needs, a separate optional resource.
    pub(crate) text_encoder: Option<ModelFile>,
    /// The capability a prompt runs on, when the generator's own runtime does not load the text
    /// encoder: it holds the encoder with the generator, at its own resident size.
    pub(crate) prompt_runtime: Option<PromptRuntime>,
}

impl GenerativeModel {
    /// The side a region whose square crop is `crop` stage pixels is generated at: the smallest
    /// qualified side that holds the crop unreduced, or the largest.
    pub(crate) fn side_for(&self, crop: u32) -> u32 {
        side_for(self.side, self.smaller_sides, crop)
    }

    /// The capabilities the model declares: its files' downloads, its generator's runtime and, with
    /// a prompt runtime, the runtime that holds the text encoder with it.
    pub(crate) fn capabilities(&self) -> Vec<CapabilityDescriptor> {
        let runtime = |id: &str, resource: &str, resident_bytes: u64, with: Vec<String>| {
            CapabilityDescriptor {
                id: id.into(),
                kind: CapabilityKind::LocalRuntime {
                    resource: resource.into(),
                    model: ModelKind::Generator,
                    resident_bytes,
                    backends: self.backends.iter().map(|b| (*b).into()).collect(),
                    precision: self.precision,
                    with,
                },
                purpose: format!("Generate fills with {}", self.generator.title),
            }
        };
        let mut capabilities = vec![
            self.generator.capability(),
            runtime(
                self.runtime,
                self.generator.resource,
                self.resident_bytes,
                Vec::new(),
            ),
        ];
        if let Some(finder) = self.finder {
            let mut held = runtime(
                finder.runtime,
                finder.file.resource,
                finder.resident_bytes,
                Vec::new(),
            );
            held.purpose = format!("Find what to remove with {}", finder.file.title);
            capabilities.extend([finder.file.capability(), held]);
        }
        if let Some(encoder) = self.text_encoder {
            capabilities.push(encoder.capability());
            if let Some(prompt) = self.prompt_runtime {
                let mut held = runtime(
                    prompt.id,
                    encoder.resource,
                    prompt.resident_bytes,
                    vec![self.generator.resource.into()],
                );
                held.purpose = format!("Replace with {}", self.generator.title);
                capabilities.push(held);
            }
        }
        capabilities
    }

    /// Every resource of the model.
    pub(crate) fn files(&self) -> impl Iterator<Item = ModelFile> {
        std::iter::once(self.generator)
            .chain(self.finder.map(|finder| finder.file))
            .chain(self.text_encoder)
    }

    /// The capabilities a request uses: the generator's runtime for a removal, with its finder's; for a prompt the
    /// prompt runtime, or the generator's with the encoder's install when the generator's runtime
    /// encodes the prompt itself. `None` when the model takes no prompt.
    pub(crate) fn uses(&self, prompt: bool) -> Option<Vec<&'static str>> {
        if !prompt {
            let finder = self.finder.map(|finder| finder.runtime);
            return Some(std::iter::once(self.runtime).chain(finder).collect());
        }
        let encoder = self.text_encoder?;
        Some(match self.prompt_runtime {
            Some(runtime) => vec![runtime.id],
            None => vec![self.runtime, encoder.download],
        })
    }

    /// The `local-runtime` capability a request generates with.
    pub(crate) fn runtime_for(&self, prompt: bool) -> &'static str {
        match self.prompt_runtime {
            Some(runtime) if prompt => runtime.id,
            _ => self.runtime,
        }
    }
}

/// The developer generator's file.
pub(crate) const FAKE_GENERATOR: ModelFile = ModelFile {
    resource: "fake-generator",
    title: "Developer fake generator",
    purpose: GENERATOR_PURPOSE,
    version: "1",
    bytes: b"Luxforge developer fake generator, version 1.\n",
    published: None,
    sha256: "ed04660c7aef25e09c822083df086a020160d9d8a80a082b37557e5070b65206",
    format: "luxforge-fake-generator",
    license: "GPL-3.0-or-later",
    provenance: "A Luxforge developer fixture: a deterministic stand-in for a generative model, run by the fake inference runtime",
    download: "download-fake-generator",
    files: &[],
    tradeoff: None,
    use_restriction: None,
    // Two gigabytes, which every machine a developer run is on has and which covers the model, the
    // held candidates and the analysis cache, so the setup sheet's memory fact
    // and a machine below the minimum (an evidence run's `--evidence-machine-memory`) can be shown
    // over the fakes as over the qualified model.
    min_memory_bytes: Some(2 * GIB),
    redirect_origins: &[],
};

/// The developer text encoder's file.
pub(crate) const FAKE_TEXT_ENCODER: ModelFile = ModelFile {
    resource: "fake-text-encoder",
    title: "Developer fake text encoder",
    purpose: TEXT_ENCODER_PURPOSE,
    version: "1",
    bytes: b"Luxforge developer fake text encoder, version 1.\n",
    published: None,
    sha256: "76f363a0a32ab7362bad24a0f2e2c4f329dd1fa57be4f9c84395542527933fdb",
    format: "luxforge-fake-text-encoder",
    license: "GPL-3.0-or-later",
    provenance: "A Luxforge developer fixture: stands in for a generative model's text encoder, which a prompt needs",
    download: "download-fake-text-encoder",
    files: &[],
    tradeoff: None,
    use_restriction: None,
    min_memory_bytes: None,
    redirect_origins: &[],
};

/// The developer model: the fake generator, with its fake text encoder.
pub(crate) const FAKE_MODEL: GenerativeModel = GenerativeModel {
    id: "fake-generator",
    generator: FAKE_GENERATOR,
    runtime: "run-fake-generator",
    resident_bytes: 64 * 1024 * 1024,
    backends: &[crate::inference::fake::FAKE_HOST_BACKEND],
    precision: Precision::Fp32,
    side: 512,
    smaller_sides: &[],
    steps: 8,
    refining_steps: 4,
    finder: None,
    text_encoder: Some(FAKE_TEXT_ENCODER),
    prompt_runtime: Some(PromptRuntime {
        id: "run-fake-generator-replace",
        resident_bytes: 128 * 1024 * 1024,
    }),
};

/// The fake runtime's finder, which no run offers: tests pair it with the fake generator.
#[cfg(test)]
pub(crate) const FAKE_FINDER: ModelFile = ModelFile {
    resource: crate::inference::fake::FAKE_FINDER,
    title: "Developer fake finder",
    purpose: FINDER_PURPOSE,
    bytes: b"Luxforge developer fake finder, version 1.\n",
    sha256: "e6e5e336997b70d5859b6cc04e75a7a1f749bf2f41470f0983e41fbfd783fa0c",
    format: "luxforge-fake-finder",
    download: "download-fake-finder",
    ..FAKE_GENERATOR
};

/// The fake generator with the fake finder before it.
#[cfg(test)]
pub(crate) const PAIRED_MODELS: &[GenerativeModel] = &[GenerativeModel {
    finder: Some(RegionFinder {
        file: FAKE_FINDER,
        runtime: "run-fake-finder",
        resident_bytes: 64 * 1024 * 1024,
        side: 512,
        smaller_sides: &[],
        context_share: 1.75,
    }),
    ..FAKE_MODEL
}];

/// Where Hugging Face redirects a pinned download (its CDN and Xet bridges), and where GitHub
/// redirects a release asset.
const HUGGING_FACE_REDIRECTS: &[&str] = &[
    "https://us.aws.cdn.hf.co",
    "https://eu.aws.cdn.hf.co",
    "https://us.gcp.cdn.hf.co",
    "https://cas-bridge.xethub.hf.co",
    "https://cdn-lfs.hf.co",
];
const KLEIN_REDIRECTS: &[&str] = &[
    "https://us.aws.cdn.hf.co",
    "https://eu.aws.cdn.hf.co",
    "https://us.gcp.cdn.hf.co",
    "https://cas-bridge.xethub.hf.co",
    "https://cdn-lfs.hf.co",
    "https://release-assets.githubusercontent.com",
    "https://objects.githubusercontent.com",
];

/// The removal conditioning's release asset: the project publishes it on its GitHub releases under
/// this tag and name (`docs/design/ai-editing.md`, "Prompt-free fill, prompted Replace").
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const CONDITIONING_RELEASE_TAG: &str = "models-generative-1";
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const CONDITIONING_ASSET: &str = "klein-4b-removal-conditioning-ba26d15a.lfsdcond";
pub(crate) const CONDITIONING_URL: &str = "https://github.com/Willyham/luxforge/releases/download/models-generative-1/klein-4b-removal-conditioning-ba26d15a.lfsdcond";

/// FLUX.2 klein 4B's resource: the Q4_0 transformer as its own file, with the VAE, fal's removal
/// LoRA and the removal conditioning.
pub(crate) const KLEIN_GENERATOR: ModelFile = ModelFile {
    resource: "generative-klein-4b",
    title: "FLUX.2 klein 4B with the object removal LoRA",
    purpose: GENERATOR_PURPOSE,
    version: "klein-4b-q4_0-3b1f5a9d-lora-0e3f5879-cond-ba26d15a",
    bytes: &[],
    published: Some(Published {
        url: "https://huggingface.co/leejet/FLUX.2-klein-4B-GGUF/resolve/3b1f5a9dc3abb32238b053aeb3d823c30afdacbd/flux-2-klein-4b-Q4_0.gguf",
        bytes: 2_460_378_560,
    }),
    sha256: "d1023499ef3f2f82ff7c50e6778495195c1b6cc34835741778868428111f9ff4",
    format: "gguf",
    license: "Apache-2.0",
    provenance: "Black Forest Labs FLUX.2 klein 4B (black-forest-labs/FLUX.2-klein-4B@e7b7dc27), quantised to GGUF Q4_0 by leejet (leejet/FLUX.2-klein-4B-GGUF@3b1f5a9d); fal's object removal LoRA (fal/flux-2-klein-4B-object-remove-lora@0e3f5879, ComfyUI-converted); the removal conditioning computed by Luxforge with Qwen3-4B Q8_0 through the pinned stable-diffusion.cpp",
    download: "download-klein",
    files: &[
        FurtherFile {
            name: "vae.safetensors",
            url: "https://huggingface.co/black-forest-labs/FLUX.2-klein-4B/resolve/e7b7dc27f91deacad38e78976d1f2b499d76a294/vae/diffusion_pytorch_model.safetensors",
            bytes: 168_120_878,
            sha256: "ca70d2202afe6415bdbcb8793ba8cd99fd159cfe6192381504d6c4d3036e0f04",
            format: "safetensors",
        },
        FurtherFile {
            name: "removal-lora.safetensors",
            url: "https://huggingface.co/fal/flux-2-klein-4B-object-remove-lora/resolve/0e3f58790356bf1319b263fc56b333c294b42ff7/kDEkt5q7tDLKOpQJIVMPx_pytorch_lora_weights_comfy_converted.safetensors",
            bytes: 76_038_936,
            sha256: "dc197de62e174863f83fc4052465603f4389de7c3a78e17f3d41a1f6f11488ec",
            format: "safetensors",
        },
        FurtherFile {
            name: "removal-conditioning.lfsdcond",
            url: CONDITIONING_URL,
            bytes: 15_728_691,
            sha256: "ba26d15a8b280abf7f436cbd817d2caaba412b9e186aa6a2163cf6a73c199141",
            format: "lfsdcond-1",
        },
    ],
    tradeoff: Some(
        "Rebuilds hidden detail; half a minute for a small area to 2 minutes for a large one on an M4 Pro",
    ),
    use_restriction: None,
    min_memory_bytes: Some(16 * GIB),
    redirect_origins: KLEIN_REDIRECTS,
};

/// klein's text encoder for Replace: Qwen3-4B, Q4_K_M, with its tokenizer.
pub(crate) const KLEIN_TEXT_ENCODER: ModelFile = ModelFile {
    resource: "generative-klein-text-encoder",
    title: "Text encoder for Replace (Qwen3-4B)",
    purpose: TEXT_ENCODER_PURPOSE,
    version: "qwen3-4b-q4_k_m-22c9fc8a-tokenizer-e7b7dc27",
    bytes: &[],
    published: Some(Published {
        url: "https://huggingface.co/unsloth/Qwen3-4B-GGUF/resolve/22c9fc8a8c7700b76a1789366280a6a5a1ad1120/Qwen3-4B-Q4_K_M.gguf",
        bytes: 2_497_281_312,
    }),
    sha256: "f6f851777709861056efcdad3af01da38b31223a3ba26e61a4f8bf3a2195813a",
    format: "gguf",
    license: "Apache-2.0",
    provenance: "Alibaba Qwen3-4B, quantised to GGUF Q4_K_M by Unsloth (unsloth/Qwen3-4B-GGUF@22c9fc8a); tokenizer from black-forest-labs/FLUX.2-klein-4B@e7b7dc27",
    download: "download-klein-text-encoder",
    files: &[FurtherFile {
        name: "tokenizer.json",
        url: "https://huggingface.co/black-forest-labs/FLUX.2-klein-4B/resolve/e7b7dc27f91deacad38e78976d1f2b499d76a294/tokenizer/tokenizer.json",
        bytes: 11_422_654,
        sha256: "aeb13307a71acd8fe81861d94ad54ab689df773318809eed3cbe794b4492dae4",
        format: "json",
    }],
    tradeoff: Some("Reads what you ask Replace to put in the photo"),
    use_restriction: None,
    min_memory_bytes: Some(24 * GIB),
    redirect_origins: HUGGING_FACE_REDIRECTS,
};

/// The single-step remover's release: the project converts OSOR's published LoRA and SDXL
/// inpainting's UNet to one Q4_0 GGUF and publishes it, with its recorded conditioning, on its
/// GitHub releases under this tag.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const REMOVER_RELEASE_TAG: &str = "models-removal-1";

/// OSOR-SDXL's resource: its Q4_0 UNet as its own file, with SDXL's VAE and the conditioning.
pub(crate) const OSOR_FINDER: ModelFile = ModelFile {
    resource: "generative-osor-sdxl",
    title: "OSOR object and shadow finder (SDXL)",
    purpose: FINDER_PURPOSE,
    version: "osor-sdxl-q4_0-d74ce86b-vae-235745af-cond-70a4b056",
    bytes: &[],
    published: Some(Published {
        url: "https://github.com/Willyham/luxforge/releases/download/models-removal-1/osor-sdxl-q4_0-d74ce86b.gguf",
        bytes: 1_964_642_464,
    }),
    sha256: "d74ce86bd186f356e5028794134fb5c04b7e747354f733d9701924b9cba8a792",
    format: "gguf",
    license: "CreativeML OpenRAIL++-M",
    provenance: "OSOR (Zhouqm-Git/osor, MIT code), its object removal LoRA merged by Luxforge into SDXL inpainting's UNet (diffusers/stable-diffusion-xl-1.0-inpainting-0.1@115134f3) and quantised to GGUF Q4_0; the fp16 SDXL VAE (madebyollin/sdxl-vae-fp16-fix@207b116d, MIT); the removal conditioning computed by Luxforge with SDXL's text encoders",
    download: "download-osor",
    files: &[
        FurtherFile {
            name: "vae.safetensors",
            url: "https://huggingface.co/madebyollin/sdxl-vae-fp16-fix/resolve/207b116dae70ace3637169f1ddd2434b91b3a8cd/sdxl_vae.safetensors",
            bytes: 334_641_162,
            sha256: "235745af8d86bf4a4c1b5b4f529868b37019a10f7c0b2e79ad0abca3a22bc6e1",
            format: "safetensors",
        },
        FurtherFile {
            name: "single-step-conditioning.lfsdcond",
            url: "https://github.com/Willyham/luxforge/releases/download/models-removal-1/osor-sdxl-conditioning-70a4b056.lfsdcond",
            bytes: 635_979,
            sha256: "70a4b0562091971bf880e3ba04101263155c7be9401aa69f5559f5d08e85d2af",
            format: "lfsdcond-1",
        },
    ],
    tradeoff: Some("Finds the object's shadow and reflection, so they go with it"),
    use_restriction: Some(
        "Not for the harmful uses its licence lists, such as deceiving, harassing or exploiting people",
    ),
    min_memory_bytes: Some(16 * GIB),
    redirect_origins: KLEIN_REDIRECTS,
};

/// The backends `luxforge-diffusion` serves klein under: Metal on macOS, the CPU elsewhere.
pub(crate) const DIFFUSION_BACKENDS: &[&str] = &["metal", "diffusion-cpu"];

/// The qualified model: at most 1024 px, four flow steps, one candidate at a time;
/// about 5 GiB resident for a removal and 9 GiB with the text encoder for Replace, as measured.
pub(crate) const KLEIN: GenerativeModel = GenerativeModel {
    id: "generative-klein-4b",
    generator: KLEIN_GENERATOR,
    runtime: "run-klein",
    resident_bytes: 5 * GIB,
    backends: DIFFUSION_BACKENDS,
    precision: Precision::Mixed,
    side: 1024,
    smaller_sides: &[512, 768],
    steps: 4,
    refining_steps: 2,
    finder: Some(OSOR),
    text_encoder: Some(KLEIN_TEXT_ENCODER),
    prompt_runtime: Some(PromptRuntime {
        id: "run-klein-replace",
        resident_bytes: 9 * GIB,
    }),
};

/// What finds an object with its shadow for klein to fill: one step at 768 or 1024 px.
pub(crate) const OSOR: RegionFinder = RegionFinder {
    file: OSOR_FINDER,
    runtime: "run-osor",
    resident_bytes: 5 * GIB,
    side: 1024,
    smaller_sides: &[768],
    context_share: 1.75,
};

/// The models an ordinary run offers.
pub(crate) const PRODUCT_MODELS: &[GenerativeModel] = &[KLEIN];

/// The models a developer run offers: the fake first, then the qualified model.
pub(crate) const DEVELOPER_MODELS: &[GenerativeModel] = &[FAKE_MODEL, KLEIN];

/// How a developer run's transport hands over the developer models: each file whole at once, or,
/// in an evidence run that asks, in [`PIECES`] paced pieces, checking for a cancel after each, and
/// with the first transfer of one named resource cut halfway as a lost connection. A frame can then
/// be captured while a setup installs, once it was interrupted and once it resumed: the staged
/// bytes resume with a `Range` request, which the developer transport answers as a server does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeveloperDownloads {
    /// The pause after each piece; `None` hands each file over whole.
    pub pace: Option<Duration>,
    /// The resource whose first transfer is cut halfway.
    pub cut: Option<String>,
}

/// How many pieces a paced developer download arrives in.
const PIECES: usize = 8;

/// A transport that answers the developer models' URLs from memory and passes every other request
/// to the transport it wraps: what a developer run installs its fake models through. Only a
/// developer host wraps its transport in it.
#[derive(Debug)]
pub struct DeveloperModels {
    inner: Arc<dyn Transport>,
    downloads: DeveloperDownloads,
    /// The named resource's transfer has been cut once.
    cut_done: AtomicBool,
}

impl DeveloperModels {
    /// `inner`, answering the developer models' URLs itself.
    pub fn wrap(inner: Arc<dyn Transport>) -> Arc<dyn Transport> {
        Self::wrap_with(inner, DeveloperDownloads::default())
    }

    /// `inner`, answering the developer models' URLs itself as `downloads` says.
    pub fn wrap_with(
        inner: Arc<dyn Transport>,
        downloads: DeveloperDownloads,
    ) -> Arc<dyn Transport> {
        Arc::new(Self {
            inner,
            downloads,
            cut_done: AtomicBool::new(false),
        })
    }

    /// A run's transport: `inner` wrapped in a developer run, `inner` itself otherwise.
    pub fn for_run(developer: bool, inner: Arc<dyn Transport>) -> Arc<dyn Transport> {
        Self::for_run_with(developer, inner, DeveloperDownloads::default())
    }

    /// A run's transport, its developer downloads handed over as `downloads` says.
    pub fn for_run_with(
        developer: bool,
        inner: Arc<dyn Transport>,
        downloads: DeveloperDownloads,
    ) -> Arc<dyn Transport> {
        if developer {
            Self::wrap_with(inner, downloads)
        } else {
            inner
        }
    }

    /// The byte a `Range: bytes=N-` request asks to start from, when it is inside the file.
    fn offset(request: &TransportRequest, length: u64) -> u64 {
        request
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("range"))
            .and_then(|(_, value)| {
                value
                    .trim()
                    .strip_prefix("bytes=")?
                    .strip_suffix('-')?
                    .parse()
                    .ok()
            })
            .filter(|offset| *offset < length)
            .unwrap_or(0)
    }

    fn file(request: &TransportRequest) -> Option<ModelFile> {
        if request.method != Method::Get {
            return None;
        }
        let url = request.endpoint.url.as_str();
        let fakes = [FAKE_GENERATOR, FAKE_TEXT_ENCODER].into_iter();
        #[cfg(test)]
        let fakes = fakes.chain([FAKE_FINDER]);
        fakes
            .chain(
                super::analysis::models::DEVELOPER_ANALYSIS
                    .models
                    .iter()
                    .map(|model| model.file),
            )
            .find(|file| file.url() == url)
    }
}

impl Transport for DeveloperModels {
    fn send(
        &self,
        request: &TransportRequest,
        mut options: SendOptions<'_>,
        sink: &mut dyn Write,
    ) -> Result<TransportResponse, Error> {
        let Some(file) = Self::file(request) else {
            return self.inner.send(request, options, sink);
        };
        options.control.checkpoint()?;
        let length = file.bytes.len() as u64;
        if length > options.max_response_bytes {
            return Err(Error::resource_limit(format!(
                "{} is {length} bytes, past the {} the request accepts",
                file.resource, options.max_response_bytes
            )));
        }
        // A resumed transfer is answered from the byte it asks for, as a server answers a range.
        let offset = Self::offset(request, length);
        let body = &file.bytes[offset as usize..];
        let status = if offset > 0 { 206 } else { 200 };
        let mut fields = vec![("content-length".to_owned(), body.len().to_string())];
        if offset > 0 {
            fields.push((
                "content-range".to_owned(),
                format!("bytes {offset}-{}/{length}", length - 1),
            ));
        }
        if let Some(head) = options.head.as_mut() {
            head(status, &fields)?;
        }
        let write = |sink: &mut dyn Write, piece: &[u8]| {
            sink.write_all(piece)
                .map_err(|error| Error::file_access(format!("writing {}: {error}", file.resource)))
        };
        let cut = self.downloads.cut.as_deref() == Some(file.resource)
            && !self.cut_done.swap(true, Ordering::SeqCst);
        if self.downloads.pace.is_none() && !cut {
            write(sink, body)?;
            (options.progress)(body.len() as u64, Some(body.len() as u64));
        } else {
            let piece = body.len().div_ceil(PIECES).max(1);
            let mut written = 0;
            for chunk in body.chunks(piece) {
                if cut && written >= body.len() / 2 {
                    return Err(Error::file_access(format!(
                        "the connection to {} was lost",
                        DEVELOPER_ORIGIN.trim_start_matches("https://")
                    )));
                }
                write(sink, chunk)?;
                written += chunk.len();
                (options.progress)(written as u64, Some(body.len() as u64));
                if let Some(pace) = self.downloads.pace {
                    std::thread::sleep(pace);
                }
                options.control.checkpoint()?;
            }
        }
        Ok(TransportResponse {
            status,
            headers: fields,
            final_url: request.endpoint.url.clone(),
            received: body.len() as u64,
        })
    }
}
