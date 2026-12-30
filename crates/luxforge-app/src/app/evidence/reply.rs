//! An analysis button or merge progress row can disappear between requesting a
//! screenshot and reading it back. The job still runs immediately. Only for a
//! script asking to see that transient state, deliver its completion to the UI
//! after saving the frame. No timer or delay in an ordinary or timed gesture.
use crate::app::message::{
    Message, action::ActionMessage, select::SelectMessage, select_merge::MergeMessage,
};

#[derive(Default)]
pub(crate) enum CaptureReply {
    #[default]
    Live,
    Analysis(u64),
    Merge(String),
    Held(Box<Message>),
}

impl CaptureReply {
    /// Progress, unrelated requests and errors from a merge stay live. Each
    /// watched job sends one terminal record and each action one answer.
    pub(crate) fn matches(&self, message: &Message) -> bool {
        match (self, message) {
            (Self::Analysis(expected), Message::Action(ActionMessage::Analysed { serial, .. })) => {
                expected == serial
            }
            (
                Self::Merge(expected),
                Message::Select(SelectMessage::Merge(MergeMessage::Watched {
                    job,
                    result: Ok(record),
                })),
            ) => expected == job && record["status"] == "ready",
            _ => false,
        }
    }

    pub(crate) fn hold(&mut self, message: Message) {
        *self = Self::Held(Box::new(message));
    }

    /// A late answer follows the ordinary path. Dispatch an early answer
    /// exactly once, when the next step can observe it.
    pub(super) fn saved(&mut self) -> Option<Message> {
        match std::mem::take(self) {
            Self::Held(message) => Some(*message),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_requested_analysis_waits_for_its_busy_frame() {
        let reply = |serial| {
            Message::Action(ActionMessage::Analysed {
                action: "auto-tone".into(),
                query: "query.auto-tone".into(),
                serial,
                result: Err("refused".into()),
            })
        };
        let mut capture = CaptureReply::Analysis(7);
        assert!(!capture.matches(&reply(6)));
        assert!(capture.matches(&reply(7)));
        capture.hold(reply(7));
        assert!(matches!(
            capture.saved(),
            Some(Message::Action(ActionMessage::Analysed { serial: 7, .. }))
        ));
        assert!(capture.saved().is_none());
    }

    #[test]
    fn merge_progress_stays_live_and_a_late_completion_never_waits() {
        let reply = |job: &str, status: &str| {
            Message::Select(SelectMessage::Merge(MergeMessage::Watched {
                job: job.into(),
                result: Ok(json!({"status": status})),
            }))
        };
        let mut capture = CaptureReply::Merge("active".into());
        assert!(!capture.matches(&reply("other", "ready")));
        assert!(!capture.matches(&reply("active", "running")));
        assert!(!capture.matches(&reply("active", "failed")));
        assert!(capture.matches(&reply("active", "ready")));
        assert!(capture.saved().is_none());
        assert!(!capture.matches(&reply("active", "ready")));
    }
}
