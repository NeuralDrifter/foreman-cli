use crate::agent::fetch_deepseek_key;
use crate::api::ChatMessage;
use crate::policy::*;
use crate::skills::sys_msg;
use crate::state::*;
use ratatui::widgets::ListState;

pub(crate) fn get_menu_item_count(menu_idx: usize) -> usize {
    match menu_idx {
        0 => 4, // File
        1 => 5, // Edit
        2 => 4, // Providers
        3 => 6, // Tools (3 utilities + 2 shell policy choices + 1 auto approve)
        4 => 4, // Search
        5 => 2, // Skills
        6 => 2, // Help
        _ => 0,
    }
}

pub(crate) fn execute_menu_action(app: &mut App, menu_idx: usize, item_idx: usize) -> bool {
    match menu_idx {
        0 => {
            // File
            if item_idx == 0 {
                app.popup = Some(PopupType::NewProjectFile {
                    name: String::new(),
                });
            } else if item_idx == 1 {
                // Import
                if app.is_dirty && app.chat_history.len() > 1 {
                    app.popup = Some(PopupType::ImportWarning { selected: 2 }); // Default cancel
                } else {
                    open_file_selector(app, false);
                }
            } else if item_idx == 2 {
                // Export
                open_file_selector(app, true);
            } else if item_idx == 3 {
                // Quit
                if app.project.has_unsaved_documents() {
                    app.popup = Some(PopupType::UnsavedEditorQuit);
                    app.active_menu_index = None;
                    return false;
                }
                return true;
            }
        }
        1 => {
            if let Some(document) = app.project.active_document_mut() {
                match item_idx {
                    0 => document.undo(),
                    1 => document.redo(),
                    _ => {}
                }
            }
            if let Some(document) = app.project.active_document() {
                app.language_service.sync_document(document);
            }
            if let Err(error) = crate::workspace_recovery::save(&app.project) {
                app.project.status = error;
            }
        }
        3 => {
            // Tools
            if item_idx == 1 {
                app.project.toggle_visibility();
            } else if item_idx == 2 {
                app.change_review.toggle(&app.project.root);
                app.project.focus = if app.change_review.is_visible {
                    crate::project::WorkspaceFocus::Review
                } else {
                    crate::project::WorkspaceFocus::Editor
                };
            }
            let chosen = match item_idx {
                3 => Some(ShellPolicy::Unrestricted),
                4 => Some(ShellPolicy::NoShell),
                _ => None,
            };
            if let Some(policy) = chosen {
                app.shell_policy = policy;
                // Say exactly what the mode does and does not do. Overstating it would
                // invite using real URLs and real secrets on a guarantee that isn't there.
                let note = match policy {
                    ShellPolicy::Unrestricted => {
                        "Shell: on. Commands run unfiltered, with the same filesystem and network access you have. \
                         Nothing inspects or restricts them, so treat every command you approve as one you are \
                         running yourself."
                    }
                    ShellPolicy::NoShell => {
                        "Shell: off. run_command is no longer offered, so no process can be spawned at all. The agent \
                         keeps read_file, list_files, search_files, write_file, edit_file, move_path and create_directory, \
                         which are plain filesystem calls inside foreman-cli with no network code. This is enforcement by absence \
                         of mechanism, not a filter — but note its limits: writes still change your files (each asks for \
                         approval), and the conversation itself still travels to the model provider. It stops the agent \
                         running things; it does not make the session airtight."
                    }
                };
                app.chat_history.push(sys_msg(note.to_string()));
                app.is_dirty = true;
            } else if item_idx == 5 {
                let current = app
                    .auto_approve_tools
                    .load(std::sync::atomic::Ordering::SeqCst);
                app.auto_approve_tools
                    .store(!current, std::sync::atomic::Ordering::SeqCst);
                let state = if !current { "ON" } else { "OFF" };
                let msg = format!(
                    "Bypass Permissions mode is now {}. {}",
                    state,
                    if !current {
                        "The agent will execute tools autonomously without prompting for approval."
                    } else {
                        "The agent will ask for approval before mutating the filesystem or running commands."
                    }
                );
                app.chat_history.push(sys_msg(msg));
                app.is_dirty = true;
            }
        }
        2 if item_idx == 0 => {
            // Providers -> DeepSeek
            match fetch_deepseek_key() {
                Ok(key) => {
                    let preview = format!("{}...", &key.chars().take(4).collect::<String>());
                    app.chat_history.push(sys_msg(format!(
                        "Successfully loaded DeepSeek API Key from OS Keychain! ({})",
                        preview
                    )));
                    app.deepseek_key = Some(key);
                }
                Err(e) => {
                    app.chat_history
                        .push(sys_msg(format!("Failed to load DeepSeek key: {}", e)));
                }
            }
        }
        4 => {
            app.popup = match item_idx {
                0 => Some(PopupType::SearchPrompt {
                    query: String::new(),
                }),
                1 => Some(PopupType::EditorFind {
                    query: String::new(),
                    reverse: false,
                }),
                2 => Some(PopupType::EditorFind {
                    query: String::new(),
                    reverse: true,
                }),
                3 => Some(PopupType::EditorReplace {
                    query: String::new(),
                    replacement: String::new(),
                    editing_replacement: false,
                }),
                _ => None,
            };
        }
        5 => {
            // Skills
            if item_idx == 0 {
                // View
                let mut ls = ListState::default();
                if !app.skills.is_empty() {
                    ls.select(Some(0));
                }
                app.popup = Some(PopupType::SkillViewer { list_state: ls });
            } else if item_idx == 1 {
                // Install
                app.popup = Some(PopupType::SkillInstallerPrompt { url: String::new() });
            }
        }
        _ => {}
    }

    app.active_menu_index = None;
    false
}

/// The foreman-cli history directory, created if missing. Used for both the file
/// selector and the default export location.
fn history_dir() -> std::path::PathBuf {
    crate::app_paths::migrate_legacy_subdirectory("history")
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
}

pub(crate) fn export_history(app: &mut App, path: Option<std::path::PathBuf>) {
    let final_path = path.unwrap_or_else(|| {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        history_dir().join(format!("chat_{}.json", secs))
    });

    if let Ok(json) = serde_json::to_string_pretty(&app.chat_history) {
        if std::fs::write(&final_path, json).is_ok() {
            app.is_dirty = false;
            app.popup = Some(PopupType::Message(format!(
                "Exported to {}!",
                final_path.display()
            )));
        } else {
            app.popup = Some(PopupType::Message("Failed to write JSON file!".to_string()));
        }
    } else {
        app.popup = Some(PopupType::Message("Failed to serialize JSON!".to_string()));
    }
}

pub(crate) fn import_history(app: &mut App, path: Option<std::path::PathBuf>) {
    let final_path = match path {
        Some(p) => p,
        None => return,
    };

    if let Ok(json) = std::fs::read_to_string(&final_path) {
        if let Ok(history) = serde_json::from_str::<Vec<ChatMessage>>(&json) {
            app.chat_history = history;
            app.is_dirty = false;
            app.popup = Some(PopupType::Message(format!(
                "Imported {}!",
                final_path.display()
            )));
        } else {
            app.popup = Some(PopupType::Message("Failed to parse JSON!".to_string()));
        }
    } else {
        app.popup = Some(PopupType::Message("Failed to read file!".to_string()));
    }
}

pub(crate) fn open_file_selector(app: &mut App, is_export: bool) {
    let dir = history_dir();

    let entries = get_dir_entries(&dir, is_export);
    let mut list_state = ListState::default();
    list_state.select(Some(0));

    app.popup = Some(PopupType::FileSelector {
        is_export,
        current_dir: dir,
        entries,
        list_state,
    });
}

pub(crate) fn get_dir_entries(dir: &std::path::Path, is_export: bool) -> Vec<FileEntry> {
    let mut entries = Vec::new();

    if is_export {
        entries.push(FileEntry {
            name: "[ Save Here As New Timestamped File ]".to_string(),
            path: dir.to_path_buf(),
            is_dir: false,
            is_special_save: true,
        });
    }

    if let Some(parent) = dir.parent() {
        entries.push(FileEntry {
            name: "../".to_string(),
            path: parent.to_path_buf(),
            is_dir: true,
            is_special_save: false,
        });
    }

    if let Ok(read_dir) = std::fs::read_dir(dir) {
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for entry in read_dir.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let is_dir = path.is_dir();
            let fe = FileEntry {
                name: if is_dir { format!("{}/", name) } else { name },
                path,
                is_dir,
                is_special_save: false,
            };
            if is_dir {
                dirs.push(fe);
            } else {
                files.push(fe);
            }
        }
        dirs.sort_by(|a, b| a.name.cmp(&b.name));
        files.sort_by(|a, b| a.name.cmp(&b.name));
        entries.extend(dirs);
        entries.extend(files);
    }
    entries
}
