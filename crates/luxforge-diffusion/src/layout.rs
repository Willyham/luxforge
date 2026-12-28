//! Where a model's files are inside its installed resources: the contract between the
//! `luxforge.ai` module's resource descriptors (`crates/luxforge-core/src/modules/ai/models.rs`)
//! and this runtime, which the tests hold to the registered descriptors.
//!
//! - **The generator resource** is the transformer (GGUF) as its own file, with [`VAE`],
//!   [`REMOVAL_LORA`] and [`REMOVAL_CONDITIONING`] beside it.
//! - **The text encoder resource** is the encoder (GGUF) as its own file, with [`TOKENIZER`]
//!   beside it. A model opened from it carries the generator resource as its one companion.
//! - **The single-step removal resource** is the UNet (GGUF) as its own file, with [`VAE`] and
//!   [`SINGLE_STEP_CONDITIONING`] beside it; that conditioning is what tells it from klein's.
use luxforge_core::{Error, ErrorKind, inference::ModelFile};
use std::path::{Path, PathBuf};

/// The autoencoder, beside the transformer.
pub const VAE: &str = "vae.safetensors";
/// fal's object removal LoRA, beside the transformer.
pub const REMOVAL_LORA: &str = "removal-lora.safetensors";
/// The removal prompt's recorded conditioning (`LFSDCOND` version 1), beside the transformer.
pub const REMOVAL_CONDITIONING: &str = "removal-conditioning.lfsdcond";
/// The text encoder's tokenizer, beside the encoder.
pub const TOKENIZER: &str = "tokenizer.json";

/// The single-step removal model's recorded conditioning, beside its UNet.
pub const SINGLE_STEP_CONDITIONING: &str = "single-step-conditioning.lfsdcond";

/// Whether `model` is the single-step removal model: its conditioning is beside it.
pub fn is_remover(model: &ModelFile) -> bool {
    model.companions().is_empty()
        && parent(model.path()).is_ok_and(|dir| dir.join(SINGLE_STEP_CONDITIONING).is_file())
}

/// The files the single-step removal model opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoverFiles {
    pub unet: PathBuf,
    pub vae: PathBuf,
    pub conditioning: PathBuf,
}

impl RemoverFiles {
    /// The files of `model`. Each must be there; a missing one is `source-unavailable` by name.
    pub fn of(model: &ModelFile) -> Result<Self, Error> {
        let dir = parent(model.path())?;
        let files = Self {
            unet: model.path().to_path_buf(),
            vae: dir.join(VAE),
            conditioning: dir.join(SINGLE_STEP_CONDITIONING),
        };
        present(model, [&files.unet, &files.vae, &files.conditioning])?;
        Ok(files)
    }
}

/// The files one klein context opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Files {
    pub transformer: PathBuf,
    pub vae: PathBuf,
    pub lora: PathBuf,
    pub conditioning: PathBuf,
    /// The text encoder and its tokenizer, for a model opened for prompts.
    pub encoder: Option<(PathBuf, PathBuf)>,
}

impl Files {
    /// The files of `model`: a generator resource, or a text encoder resource with the generator
    /// as its one companion. Each must be there; a missing one is `source-unavailable` by name.
    pub fn of(model: &ModelFile) -> Result<Self, Error> {
        let (generator, encoder) = match model.companions() {
            [] => (model, None),
            [generator] => {
                let dir = parent(model.path())?;
                (
                    generator,
                    Some((model.path().to_path_buf(), dir.join(TOKENIZER))),
                )
            }
            more => {
                return Err(Error::incompatible(format!(
                    "a klein model opens with at most one companion, the generator; {} has {}",
                    model.identity().id,
                    more.len()
                )));
            }
        };
        let dir = parent(generator.path())?;
        let files = Self {
            transformer: generator.path().to_path_buf(),
            vae: dir.join(VAE),
            lora: dir.join(REMOVAL_LORA),
            conditioning: dir.join(REMOVAL_CONDITIONING),
            encoder,
        };
        present(model, files.paths())?;
        Ok(files)
    }

    /// Every path, the encoder's included.
    pub fn paths(&self) -> Vec<&Path> {
        let mut paths = vec![
            self.transformer.as_path(),
            self.vae.as_path(),
            self.lora.as_path(),
            self.conditioning.as_path(),
        ];
        if let Some((encoder, tokenizer)) = &self.encoder {
            paths.push(encoder);
            paths.push(tokenizer);
        }
        paths
    }
}

/// Every one of `paths` is a file, or the first that is not is named `source-unavailable`.
fn present<P: AsRef<Path>>(
    model: &ModelFile,
    paths: impl IntoIterator<Item = P>,
) -> Result<(), Error> {
    for path in paths {
        let path = path.as_ref();
        if !path.is_file() {
            return Err(Error::new(
                ErrorKind::SourceUnavailable,
                format!(
                    "model file of {} is missing: {}",
                    model.identity().id,
                    path.display()
                ),
            ));
        }
    }
    Ok(())
}

fn parent(path: &Path) -> Result<&Path, Error> {
    path.parent()
        .ok_or_else(|| Error::validation(format!("{} has no directory", path.display())))
}
