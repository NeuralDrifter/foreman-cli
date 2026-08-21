use crate::api::ChatMessage;

/// Events from an agent task to the UI. Provider-produced chat data can enter
/// only through `Message`; it cannot impersonate permission, lifecycle, or
/// completion control flow by choosing a special string.
#[derive(Clone)]
pub(crate) enum AgentEvent {
    Message(ChatMessage),
    PermissionRequested(String),
    SkillActivated(String),
    SkillDeactivated(String),
    Finished,
}

impl AgentEvent {
    pub(crate) fn message(message: ChatMessage) -> Self {
        Self::Message(message)
    }
}
