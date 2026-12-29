//! `preset.import-lut` (`docs/design/creative-profiles.md`): a `.cube` file becomes a derived
//! artifact of the catalog and the preset that applies it. The file is read, checked and published
//! on the index lane's query thread ([`files::ask`]); the owner records the artifact and the preset.
use super::{Call, Owner, files};
use crate::{
    Error,
    api::{announce_once, params::host_params},
    artifacts::{ArtifactMeta, ArtifactWriter},
    modules::{
        CREATIVE_MODULE, Cube, MAX_CUBE_BYTES, MAX_PRESET_NAME, PROFILE_KIND, creative_settings,
    },
    presets::MAX_PRESET_GROUP,
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

/// The group a profile's preset joins unless the request names one.
const GROUP: &str = "Profiles";

host_params! {
    /// `preset.import-lut`.
    pub(in crate::api) struct ImportLut {
        path: PathBuf = path().notes("an absolute path to a .cube file holding a 3D LUT"),
        mutation: MutationRequest,
        name: Option<String> = string(MAX_PRESET_NAME).notes("the preset's and the profile's name; default the file's name without .cube"),
        group: Option<String> = string(MAX_PRESET_GROUP).notes("default Profiles"),
    }
}

pub(in crate::api) fn import(
    owner: &mut Owner,
    call: &Call<'_>,
    params: ImportLut,
) -> Result<Value, Error> {
    let ImportLut {
        path,
        mutation,
        name,
        group,
    } = params;
    if !path.is_absolute() {
        return Err(Error::validation(format!(
            "{} is not an absolute path",
            path.display()
        )));
    }
    let name = name.unwrap_or_else(|| {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        stem.trim().chars().take(MAX_PRESET_NAME).collect()
    });
    let writer = owner.service.artifact_writer()?;
    let origin = call.origin.clone();
    files::ask(owner, move || {
        let published = publish(&writer, &path);
        Box::new(move |owner: &mut Owner| {
            let (record, prepared) = published?;
            let settings = creative_settings(&record.id, name.trim());
            owner.service.register_artifact(record, prepared, true)?;
            let group = group.as_deref().unwrap_or(GROUP);
            let preset =
                owner
                    .service
                    .create_preset(&name, Some(group), &settings, &mutation.actor)?;
            announce_once(&mut owner.announced, &origin);
            Ok(json!({"preset": preset, "deduplicated": false}))
        })
    })
}

type Published = (
    crate::artifacts::ArtifactRecord,
    std::sync::Arc<crate::artifacts::PreparedArtifact>,
);

fn publish(writer: &ArtifactWriter, path: &Path) -> Result<Published, Error> {
    let shown = path.file_name().unwrap_or_default().to_string_lossy();
    let unreadable = |error| Error::file_access(format!("cannot read {shown}: {error}"));
    let file = File::open(path).map_err(unreadable)?;
    let mut bytes = Vec::new();
    file.take(MAX_CUBE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > MAX_CUBE_BYTES {
        return Err(Error::resource_limit(format!(
            "{shown} is larger than the {MAX_CUBE_BYTES} bytes a .cube file may hold"
        )));
    }
    // Only its keywords and numbers are read, which are ASCII; a title may be in any encoding.
    let cube = Cube::parse(&String::from_utf8_lossy(&bytes))?;
    let meta = ArtifactMeta {
        kind: PROFILE_KIND.into(),
        width: None,
        height: None,
        colour: Some("srgb".into()),
    };
    writer.write(&cube.bytes(), meta, CREATIVE_MODULE)
}
