//! `proof.set` and `proof.clear` (`docs/design/soft-proofing.md`): the printer's profile one
//! client's canvas is drawn through. The file is read on the index lane's query thread
//! ([`files::ask`]) into tables the session holds until it ends; nothing is stored.
use super::{Call, Owner, files};
use crate::{
    Error,
    api::{
        methods::session_value,
        params::{NoParams, host_params},
    },
    proof::{MAX_PROFILE_BYTES, ProofState, ProofTables},
};
use serde_json::Value;
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

host_params! {
    /// `proof.set`.
    pub(in crate::api) struct ProofSet {
        path: Option<PathBuf> = path().notes("an absolute path to an ICC profile (.icc or .icm) of a printer, a press or an RGB space; left out, the profile this client proofs through now"),
        paper: Option<bool> = boolean().notes("show the paper's white and the ink's black; left out, as this client has it now, or false"),
    }
}

pub(in crate::api) fn set(
    owner: &mut Owner,
    call: &Call<'_>,
    params: ProofSet,
) -> Result<Value, Error> {
    let client = call.client;
    let held = owner.sessions.entry(client).or_default().proof.clone();
    let paper = params
        .paper
        .unwrap_or_else(|| held.as_ref().is_some_and(|proof| proof.paper));
    let Some(path) = params.path else {
        let proof = held.ok_or_else(|| {
            Error::validation("this client proofs through no profile; name one with path")
        })?;
        return hold(owner, client, Some(ProofState { paper, ..*proof }));
    };
    if !path.is_absolute() {
        return Err(Error::validation(format!(
            "{} is not an absolute path",
            path.display()
        )));
    }
    files::ask(owner, move || {
        let tables = read(&path);
        Box::new(move |owner: &mut Owner| {
            let tables = tables?;
            let proof = ProofState {
                name: tables.name.clone(),
                paper,
                tables: Some(Arc::new(tables)),
            };
            hold(owner, client, Some(proof))
        })
    })
}

pub(in crate::api) fn clear(
    owner: &mut Owner,
    call: &Call<'_>,
    _: NoParams,
) -> Result<Value, Error> {
    hold(owner, call.client, None)
}

/// Draw `client`'s previews from now on through `proof`, and answer its session.
fn hold(
    owner: &mut Owner,
    client: crate::ClientId,
    proof: Option<ProofState>,
) -> Result<Value, Error> {
    let session = owner.sessions.entry(client).or_default();
    let proof = proof.map(Box::new);
    if session.proof != proof {
        session.proof = proof;
        session.touch();
    }
    session_value(&owner.service, session)
}

fn read(path: &Path) -> Result<ProofTables, Error> {
    let shown = path.file_name().unwrap_or_default().to_string_lossy();
    let unreadable = |error| Error::file_access(format!("cannot read {shown}: {error}"));
    let file = File::open(path).map_err(unreadable)?;
    let mut bytes = Vec::new();
    file.take(MAX_PROFILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    if bytes.len() as u64 > MAX_PROFILE_BYTES {
        return Err(Error::resource_limit(format!(
            "{shown} is larger than the {MAX_PROFILE_BYTES} bytes a profile may hold"
        )));
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    ProofTables::read(&bytes, &stem)
}
