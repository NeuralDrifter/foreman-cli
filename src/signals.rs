// Out-of-band signal protocol between the agent task and the TUI.
//
// The agent and the UI exchange a set of string-prefixed `system` messages that
// are NOT part of the model-facing chat history. They drive UI state that no
// model action can set directly:
//
//   DONE                 the agent finished a turn; the UI unlocks its input.
//                        Matched byte-for-byte, not by prefix.
//   PERMISSION_REQUEST:  a mutation/shell call wants human approval.
//   AUTO_APPROVED:       an approved-by-policy action ran without a prompt.
//   BLOCKED:             an action was refused (e.g. run_command under NoShell).
//   SKILL_ACTIVATE:      a skill was activated; the UI keeps the list in sync.
//   SKILL_DEACTIVATE:    a skill was deactivated.
//
// These strings used to be repeated as literals in agent.rs (sender) and ui.rs
// (receiver); a change in one silently broke the other. They now live here, and
// both sides import them, so the wire format has exactly one definition.
// ---------------------------------------------------------------------------

use crate::api::ChatMessage;
use crate::skills::sys_msg;

/// Signals the agent finished its turn. The UI compares this byte-for-byte, so
/// it must stay a bare token with no trailing separator (never a prefix of the
/// detail-bearing signals).
pub(crate) const DONE: &str = "DONE";

/// The agent completed a turn and sent its DONE signal; the UI should re-enable
/// input. Kept central because it is the one token matched by exact equality.
pub(crate) fn done_chat_message() -> ChatMessage {
    sys_msg(DONE.to_string())
}

/// Whether a `system` message content carries the DONE finished-signal.
pub(crate) fn is_done(content: &str) -> bool {
    content == DONE
}

/// The detail signals, each a prefix the sender writes onto a value and the
/// receiver strips. The trailing space is part of the wire format.
pub(crate) const PERMISSION_REQUEST: &str = "PERMISSION_REQUEST: ";
pub(crate) const AUTO_APPROVED: &str = "AUTO_APPROVED: ";
pub(crate) const BLOCKED: &str = "BLOCKED: ";
pub(crate) const SKILL_ACTIVATE: &str = "SKILL_ACTIVATE: ";
pub(crate) const SKILL_DEACTIVATE: &str = "SKILL_DEACTIVATE: ";
