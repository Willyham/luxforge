//! Soft proofing from the Export menu and the palette (`docs/design/soft-proofing.md`): choose a
//! printer's profile, show its paper, stop. The owner holds the proof in this client's session and
//! draws every preview through it; the desktop asks for the displayed entry again when it changes.
use super::{Editor, Message, message::export::ExportMessage, tasks::call};
use iced::Task;
use luxforge_core::ClientSession;
use serde_json::{Value, json};
use std::path::PathBuf;

/// One gesture on the proof, or its answer.
#[derive(Clone, Debug)]
pub(crate) enum ProofMessage {
    /// Proof with a profile…: the system file picker.
    Choose,
    /// What the picker answered: a profile, or nothing.
    Picked(Option<PathBuf>),
    /// Show or hide the paper's white and the ink's black.
    Paper,
    Stop,
    /// `proof.set` or `proof.clear` answered.
    Answered(Result<Box<ClientSession>, String>),
}

fn proof(message: ProofMessage) -> Message {
    Message::Export(ExportMessage::Proof(message))
}

impl Editor {
    pub(super) fn proof_update(&mut self, message: ProofMessage) -> Task<Message> {
        match message {
            ProofMessage::Choose => {
                self.close_export_menu();
                if self.view_state.picker_open || self.evidence.is_some() {
                    return Task::none();
                }
                self.view_state.picker_open = true;
                Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .set_title("Choose a Printer Profile")
                            .add_filter("ICC profile", &["icc", "icm", "ICC", "ICM"])
                            .pick_file()
                            .await
                            .map(|file| file.path().to_path_buf())
                    },
                    |path| proof(ProofMessage::Picked(path)),
                )
            }
            ProofMessage::Picked(path) => {
                self.view_state.picker_open = false;
                match path {
                    Some(path) => self.ask_proof("proof.set", json!({ "path": path })),
                    None => Task::none(),
                }
            }
            ProofMessage::Paper => {
                self.close_export_menu();
                match &self.session.proof {
                    Some(held) => {
                        let paper = !held.paper;
                        self.ask_proof("proof.set", json!({ "paper": paper }))
                    }
                    None => Task::none(),
                }
            }
            ProofMessage::Stop => {
                self.close_export_menu();
                self.ask_proof("proof.clear", json!({}))
            }
            ProofMessage::Answered(Ok(session)) => {
                let before = self.session.proof.clone();
                self.adopt(*session);
                self.status.text = match &self.session.proof {
                    Some(held) => format!("Proofing as {}", held.name),
                    None => "Soft proof off".into(),
                };
                // Two profiles may share a name, so any answer that leaves a proof draws again.
                if before.is_none() && self.session.proof.is_none() {
                    return Task::none();
                }
                self.request_current_preview()
            }
            ProofMessage::Answered(Err(error)) => {
                self.status.text = error;
                Task::none()
            }
        }
    }

    fn ask_proof(&self, method: &'static str, params: Value) -> Task<Message> {
        let (owner, client) = (self.owner.clone(), self.client);
        super::tasks::owner_task(
            move || {
                let (session, _) = call(&owner, client, method, params)?;
                super::tasks::parse::<ClientSession>(session).map(Box::new)
            },
            |answer| proof(ProofMessage::Answered(answer)),
        )
    }
}
