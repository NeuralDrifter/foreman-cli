use crate::api::*;
use crate::change_review::ChangeReview;
use crate::file_tools::*;
use crate::language_service::{CompletionMenu, Diagnostic, LanguageService};
use crate::policy::*;
use crate::project::ProjectWorkspace;
use crate::skill_installer::*;
use crate::skills::*;
use ratatui::layout::Rect;
use ratatui::widgets::ListState;
use syntect::highlighting::ThemeSet;
use syntect::parsing::SyntaxSet;
use tokio::sync::mpsc;

#[derive(Clone)]
pub(crate) struct FileEntry {
    pub(crate) name: String,
    pub(crate) path: std::path::PathBuf,
    pub(crate) is_dir: bool,
    pub(crate) is_special_save: bool,
}

pub(crate) enum PopupType {
    ImportWarning {
        selected: usize,
    }, // 0: Import, 1: Export/Import, 2: Cancel
    UnsavedEditorQuit,
    UnsavedTabClose,
    EditorFind {
        query: String,
        reverse: bool,
    },
    EditorReplace {
        query: String,
        replacement: String,
        editing_replacement: bool,
    },
    NewProjectFile {
        name: String,
    },
    RenameProjectEntry {
        name: String,
    },
    RevertProjectChange,
    Message(String),
    SearchPrompt {
        query: String,
    },
    FileSelector {
        is_export: bool,
        current_dir: std::path::PathBuf,
        entries: Vec<FileEntry>,
        list_state: ListState,
    },
    SkillViewer {
        list_state: ListState,
    },
    SkillInstallerPrompt {
        url: String,
    },
    SkillInstallConfirmation {
        summary: String,
    },
    CommandApproval {
        cmd: String,
    },
}

pub(crate) struct App {
    // Chat State
    pub(crate) chat_history: Vec<ChatMessage>,
    pub(crate) chat_scroll_state: ListState,
    pub(crate) chat_line_count: usize,
    pub(crate) auto_scroll: bool,
    pub(crate) is_dirty: bool,
    pub(crate) popup: Option<PopupType>,
    pub(crate) input_buffer: String,
    pub(crate) project: ProjectWorkspace,
    pub(crate) change_review: ChangeReview,
    pub(crate) language_service: LanguageService,
    pub(crate) completions: CompletionMenu,
    pub(crate) diagnostics: std::collections::HashMap<std::path::PathBuf, Vec<Diagnostic>>,
    pub(crate) editor_search_query: String,
    pub(crate) is_waiting_for_llm: bool,

    // Menu Bar State
    pub(crate) active_menu_index: Option<usize>,
    pub(crate) dropdown_state: ListState,

    // Hitboxes
    pub(crate) menu_button_areas: Vec<Rect>,
    pub(crate) dropdown_area: Rect,

    // API State
    pub(crate) deepseek_key: Option<String>,

    // Search State
    pub(crate) active_search_query: Option<String>,
    pub(crate) search_match_lines: Vec<usize>,
    pub(crate) current_search_index: usize,

    // Syntax Highlighting
    pub(crate) syntax_set: SyntaxSet,
    pub(crate) theme_set: ThemeSet,

    // Skills
    pub(crate) skills: Vec<Skill>,
    pub(crate) skill_tx: mpsc::UnboundedSender<SkillInstallEvent>,
    pub(crate) skill_rx: mpsc::UnboundedReceiver<SkillInstallEvent>,
    pub(crate) pending_skill_install: Option<PendingSkillInstall>,
    pub(crate) llm_action_tx: Option<mpsc::UnboundedSender<bool>>,
    pub(crate) active_skills: Vec<String>,
    pub(crate) shell_policy: ShellPolicy,
    pub(crate) auto_approve_tools: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Which files have been read, and at what content — the basis of the
    /// read-before-write and staleness checks. Shared with the LLM task.
    pub(crate) file_tracker: std::sync::Arc<std::sync::Mutex<FileTracker>>,

    // Abort State
    pub(crate) llm_task_handle: Option<tokio::task::JoinHandle<()>>,
    pub(crate) last_escape_time: Option<std::time::Instant>,
    pub(crate) exit_requested: bool,
}
