use crate::state::*;
use crate::menu::*;
use crate::agent::{AgentRequest, fetch_llm_response};
use crate::skill_installer::*;
use crate::skills::{SkillOrigin, sys_msg};
use crate::policy::ShellPolicy;
use crate::project::{ProjectWorkspace, WorkspaceFocus};
use crate::api::ChatMessage;
use crate::signals::*;
use crossterm::event::{self, Event, KeyCode, KeyModifiers, MouseEventKind};
use ratatui::{
    backend::Backend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Clear, List, ListItem, Paragraph},
    text::{Line, Span},
    Frame, Terminal,
};
use std::io;
use syntect::easy::HighlightLines;
use syntect::highlighting::Style as SynStyle;
use tokio::sync::mpsc;

/// Render the chat history as a horizontal list of terminal lines, each wrapped
/// to `chat_inner_width`. Also returns a flag saying whether a search is active
/// and the index into the list of every line matching that search, so the caller
/// can drive scroll-selection and the "Match N of M" counter.
fn build_chat_messages(app: &App, chat_inner_width: u16) -> (bool, Vec<ListItem<'static>>, Vec<usize>) {
    let mut messages: Vec<ListItem<'static>> = Vec::new();
    let mut search_matches: Vec<usize> = Vec::new();
    let query = app.active_search_query.clone().unwrap_or_default().to_lowercase();
    let is_searching = !query.is_empty();
    let theme = &app.theme_set.themes["base16-ocean.dark"];

    for m in &app.chat_history {
        let (display_text, style) = message_display(m);
        let mut in_code_block = false;
        let mut current_language = String::new();

        for line in display_text.lines() {
            let mut is_code_fence = false;
            if line.trim().starts_with("```") {
                in_code_block = !in_code_block;
                is_code_fence = true;
                current_language = if in_code_block {
                    line.trim().trim_start_matches("```").trim().to_string()
                } else {
                    String::new()
                };
            }

            if is_searching && line.to_lowercase().contains(&query) {
                let wrapped = textwrap::wrap(line, chat_inner_width as usize);
                for w in wrapped {
                    messages.push(ListItem::new(w.into_owned()).style(Style::default().bg(Color::Yellow).fg(Color::Black).add_modifier(Modifier::BOLD)));
                    search_matches.push(messages.len() - 1);
                }
            } else if in_code_block && !is_code_fence {
                push_highlighted_code_line(&mut messages, app, theme, line, &current_language, chat_inner_width);
            } else if is_code_fence {
                push_code_fence_line(&mut messages, line, chat_inner_width);
            } else {
                let wrapped_lines = textwrap::wrap(line, chat_inner_width as usize);
                for w_line in wrapped_lines {
                    messages.push(ListItem::new(Line::from(vec![Span::styled(w_line.into_owned(), style)])));
                }
            }
        }
    }
    (is_searching, messages, search_matches)
}

/// The styled chat-line prefix + body for one history message.
fn message_display(m: &ChatMessage) -> (String, Style) {
    if m.role == "user" {
        (format!("User: {}", m.content.as_deref().unwrap_or("")), Style::default().fg(Color::Yellow))
    } else if m.role == "assistant" {
        if let Some(content) = &m.content {
            (format!("Agent: {}", content), Style::default().fg(Color::Green))
        } else if let Some(calls) = &m.tool_calls {
            let names: Vec<String> = calls.iter().map(|c| c.function.name.clone()).collect();
            (format!("Agent is executing tools: {}", names.join(", ")), Style::default().fg(Color::Green))
        } else {
            (String::new(), Style::default().fg(Color::Green))
        }
    } else if m.role == "tool" {
        (
            format!(">> Tool Output [{}]:\n{}", m.name.as_deref().unwrap_or("unknown"), m.content.as_deref().unwrap_or("")),
            Style::default().fg(Color::DarkGray),
        )
    } else {
        (format!("System: {}", m.content.as_deref().unwrap_or("")), Style::default().fg(Color::DarkGray))
    }
}

/// Syntax-highlight one plain-text line (not a fence) inside a code block and
/// push it to `messages`, wrapped to `chat_inner_width`.
fn push_highlighted_code_line(
    messages: &mut Vec<ListItem<'static>>,
    app: &App,
    theme: &syntect::highlighting::Theme,
    line: &str,
    current_language: &str,
    chat_inner_width: u16,
) {
    let id = chat_inner_width as usize;
    let syntax = app
        .syntax_set
        .find_syntax_by_token(current_language)
        .unwrap_or_else(|| app.syntax_set.find_syntax_plain_text());
    let mut h = HighlightLines::new(syntax, theme);
    let ranges: Vec<(SynStyle, &str)> = h.highlight_line(line, &app.syntax_set).unwrap_or_default();
    let bg = Color::Rgb(30, 30, 40);

    let mut current_wrapped_line: Vec<Span> = Vec::new();
    let mut current_len = 0;

    for (s_style, text) in ranges {
        let fg = Color::Rgb(s_style.foreground.r, s_style.foreground.g, s_style.foreground.b);
        let mut remaining_text = text;

        while !remaining_text.is_empty() {
            let space_left = id.saturating_sub(current_len);
            if space_left == 0 {
                messages.push(ListItem::new(Line::from(current_wrapped_line.clone())));
                current_wrapped_line.clear();
                current_len = 0;
                continue;
            }

            let chars_count = remaining_text.chars().count();
            if chars_count <= space_left {
                current_wrapped_line.push(Span::styled(remaining_text.to_string(), Style::default().fg(fg).bg(bg)));
                current_len += chars_count;
                remaining_text = "";
            } else {
                let mut byte_idx = 0;
                for (i, (b, _)) in remaining_text.char_indices().enumerate() {
                    if i == space_left { byte_idx = b; break; }
                }
                if byte_idx == 0 { byte_idx = remaining_text.len(); }
                let (chunk, rest) = remaining_text.split_at(byte_idx);
                current_wrapped_line.push(Span::styled(chunk.to_string(), Style::default().fg(fg).bg(bg)));
                messages.push(ListItem::new(Line::from(current_wrapped_line.clone())));
                current_wrapped_line.clear();
                current_len = 0;
                remaining_text = rest;
            }
        }
    }

    if current_len > 0 {
        if current_len < id {
            current_wrapped_line.push(Span::styled(" ".repeat(id - current_len), Style::default().bg(bg)));
        }
        messages.push(ListItem::new(Line::from(current_wrapped_line)));
    } else if line.is_empty() {
        messages.push(ListItem::new(Line::from(vec![Span::styled(" ".repeat(id), Style::default().bg(bg))])));
    }
}

/// Push one ``` … ``` fence line, padded to the full width so the block keeps
/// its background.
fn push_code_fence_line(messages: &mut Vec<ListItem<'static>>, line: &str, chat_inner_width: u16) {
    let bg = Color::Rgb(30, 30, 40);
    let id = chat_inner_width as usize;
    let mut fence_spans = vec![Span::styled(line.to_string(), Style::default().fg(Color::DarkGray).bg(bg))];
    let chars = line.chars().count();
    if chars < id {
        fence_spans.push(Span::styled(" ".repeat(id - chars), Style::default().bg(bg)));
    }
    messages.push(ListItem::new(Line::from(fence_spans)));
}

/// Draw the search-mode banner or the text input box into the bottom chat chunk.
/// Also positions the text cursor so the caret follows the (possibly scrolled)
/// tail of the line being typed.
fn render_input_box(f: &mut Frame<'_>, app: &App, chat_chunks: &[Rect], is_searching: bool, input_title: &str) {
    if is_searching {
        let match_text = if app.search_match_lines.is_empty() {
            "No matches found. [Esc] to cancel.".to_string()
        } else {
            format!("Match {} of {} | [n] Next | [p] Prev | [Esc] Cancel", app.current_search_index + 1, app.search_match_lines.len())
        };
        let input_box = Paragraph::new(match_text)
            .block(Block::default().title(" Search Mode ").borders(Borders::ALL).style(Style::default().fg(Color::Yellow)))
            .style(Style::default().fg(Color::White));
        f.render_widget(input_box, chat_chunks[1]);
        return;
    }

    let inner_width = chat_chunks[1].width.saturating_sub(2); // subtract left/right borders
    let max_text_len = inner_width.saturating_sub(2) as usize; // subtract space for "> "

    // If the text is longer than the box, scroll it to the left so we always see the end
    let display_text = if app.input_buffer.chars().count() > max_text_len {
        let skip = app.input_buffer.chars().count() - max_text_len;
        app.input_buffer.chars().skip(skip).collect::<String>()
    } else {
        app.input_buffer.clone()
    };

    let input_text = format!("> {}", display_text);
    let input_border_color = if app.active_menu_index.is_none()
        && app.project.focus == WorkspaceFocus::Chat
    {
        Color::Blue
    } else {
        Color::DarkGray
    };
    let input_box = Paragraph::new(input_text)
        .block(Block::default().title(input_title).borders(Borders::ALL).style(Style::default().fg(input_border_color)))
        .style(Style::default().fg(Color::White));

    f.render_widget(input_box, chat_chunks[1]);

    if app.active_menu_index.is_none()
        && !app.is_waiting_for_llm
        && app.project.focus == WorkspaceFocus::Chat
    {
        // The cursor x starts at chunk.x (0), +1 for border, +2 for "> ", so +3 total offset
        f.set_cursor_position((
            chat_chunks[1].x + 3 + display_text.chars().count() as u16,
            chat_chunks[1].y + 1,
        ));
    }
}

fn focused_border(is_focused: bool) -> Style {
    if is_focused {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    }
}

fn render_project_workspace(f: &mut Frame<'_>, workspace: &mut ProjectWorkspace, area: Rect) {
    let panes = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(38), Constraint::Percentage(62)])
        .split(area);
    render_project_explorer(f, workspace, panes[0]);
    render_project_editor(f, workspace, panes[1]);
}

fn render_project_explorer(f: &mut Frame<'_>, workspace: &ProjectWorkspace, area: Rect) {
    let items = workspace
        .entries
        .iter()
        .map(|entry| {
            let marker = if entry.is_dir { "[D]" } else { "   " };
            ListItem::new(format!("{marker} {}", entry.name))
        })
        .collect::<Vec<_>>();
    let title = format!(" Project Explorer: {} ", workspace.relative_directory());
    let list = List::new(items)
        .block(
            Block::default()
                .title(title)
                .borders(Borders::ALL)
                .style(focused_border(
                    workspace.focus == WorkspaceFocus::ProjectExplorer,
                )),
        )
        .highlight_style(
            Style::default()
                .bg(Color::Blue)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        );
    let mut state = ratatui::widgets::ListState::default();
    if !workspace.entries.is_empty() {
        state.select(Some(workspace.selected));
    }
    f.render_stateful_widget(list, area, &mut state);
}

fn render_project_editor(f: &mut Frame<'_>, workspace: &mut ProjectWorkspace, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(1)])
        .split(area);
    let is_focused = workspace.focus == WorkspaceFocus::Editor;
    let Some(document) = workspace.editor.as_mut() else {
        let empty = Paragraph::new("Select a text file in Project Explorer and press Enter.")
            .block(
                Block::default()
                    .title(" Editor ")
                    .borders(Borders::ALL)
                    .style(focused_border(is_focused)),
            );
        f.render_widget(empty, chunks[0]);
        f.render_widget(Paragraph::new(workspace.status.clone()), chunks[1]);
        return;
    };

    let visible_height = chunks[0].height.saturating_sub(2) as usize;
    if document.cursor_line < document.scroll_line {
        document.scroll_line = document.cursor_line;
    } else if visible_height > 0
        && document.cursor_line >= document.scroll_line + visible_height
    {
        document.scroll_line = document.cursor_line + 1 - visible_height;
    }
    let number_width = document.lines.len().max(1).to_string().len();
    let content_width = chunks[0]
        .width
        .saturating_sub(number_width as u16 + 3) as usize;
    let horizontal_scroll = document
        .cursor_column
        .saturating_sub(content_width.saturating_sub(1));
    let lines = document
        .lines
        .iter()
        .enumerate()
        .skip(document.scroll_line)
        .take(visible_height)
        .map(|(index, line)| {
            let visible = line
                .chars()
                .skip(horizontal_scroll)
                .take(content_width)
                .collect::<String>();
            Line::from(vec![
                Span::styled(
                    format!("{:>number_width$} ", index + 1),
                    Style::default().fg(Color::DarkGray),
                ),
                Span::raw(visible),
            ])
        })
        .collect::<Vec<_>>();
    let dirty_marker = if document.is_dirty { " *" } else { "" };
    let editor = Paragraph::new(lines).block(
        Block::default()
            .title(format!(" Editor: {}{} ", document.file_name(), dirty_marker))
            .borders(Borders::ALL)
            .style(focused_border(is_focused)),
    );
    f.render_widget(editor, chunks[0]);
    f.render_widget(Paragraph::new(workspace.status.clone()), chunks[1]);

    if is_focused && chunks[0].width > number_width as u16 + 3 && chunks[0].height > 2 {
        let cursor_x = chunks[0].x
            + number_width as u16
            + 2
            + document.cursor_column.saturating_sub(horizontal_scroll) as u16;
        let cursor_y = chunks[0].y
            + 1
            + document.cursor_line.saturating_sub(document.scroll_line) as u16;
        f.set_cursor_position((
            cursor_x.min(chunks[0].right().saturating_sub(2)),
            cursor_y.min(chunks[0].bottom().saturating_sub(2)),
        ));
    }
}

/// The items shown in the Tools dropdown, reflecting the live shell-policy and
/// auto-approve toggles.
fn tool_menu_items(app: &App) -> Vec<String> {
    vec![
        "Terminal".to_string(),
        if app.project.is_visible {
            "[*] Project Explorer"
        } else {
            "[ ] Project Explorer"
        }
        .to_string(),
        "Git".to_string(),
        if app.shell_policy == ShellPolicy::Unrestricted { "[*] Shell: On (unrestricted)" } else { "[ ] Shell: On (unrestricted)" }.to_string(),
        if app.shell_policy == ShellPolicy::NoShell { "[*] Shell: Off (no commands)" } else { "[ ] Shell: Off (no commands)" }.to_string(),
        if app.auto_approve_tools.load(std::sync::atomic::Ordering::SeqCst) { "[*] Bypass Permissions (Autonomous)" } else { "[ ] Bypass Permissions" }.to_string(),
    ]
}

/// Draw the menu-bar row: each menu button, the leftover bar background, and the
/// right-aligned shell-policy indicator. Records where the buttons landed so the
/// input loop can hit-test mouse clicks against them.
fn render_menu_bar(f: &mut Frame<'_>, app: &mut App, menu_titles: &[&str], screen_chunks: &[Rect], size: Rect) {
    let mut x_offset = screen_chunks[0].x;
    let mut button_areas: Vec<Rect> = Vec::new();

    for (i, title) in menu_titles.iter().enumerate() {
        let width = title.len() as u16;
        let area = Rect { x: x_offset, y: screen_chunks[0].y, width, height: 1 };
        button_areas.push(area);

        let is_active = app.active_menu_index == Some(i);
        let bg = if is_active { Color::Blue } else { Color::Cyan };
        let fg = if is_active { Color::White } else { Color::Black };

        let p = Paragraph::new(*title).style(Style::default().bg(bg).fg(fg));
        f.render_widget(p, area);
        x_offset += width;
    }

    let remaining_width = size.width.saturating_sub(x_offset);
    if remaining_width > 0 {
        let rest_area = Rect { x: x_offset, y: screen_chunks[0].y, width: remaining_width, height: 1 };
        f.render_widget(Block::default().style(Style::default().bg(Color::Cyan)), rest_area);

        // Shell policy indicator, right-aligned. It names the tool surface
        // ("shell: on/off") rather than implying anything about the network,
        // because the tool surface is all this setting controls.
        let label = format!(" {} ", app.shell_policy.status_label());
        let label_width = label.chars().count() as u16;
        if remaining_width > label_width {
            let fg = match app.shell_policy {
                ShellPolicy::Unrestricted => Color::Black,
                ShellPolicy::NoShell => Color::Red,
            };
            let indicator_area = Rect {
                x: size.width - label_width,
                y: screen_chunks[0].y,
                width: label_width,
                height: 1,
            };
            f.render_widget(
                Paragraph::new(label).style(
                    Style::default().bg(Color::Cyan).fg(fg).add_modifier(Modifier::BOLD),
                ),
                indicator_area,
            );
        }
    }
    app.menu_button_areas = button_areas;
}

/// Render the open dropdown below its menu button.
fn render_dropdown(f: &mut Frame<'_>, app: &mut App) {
    let Some(menu_idx) = app.active_menu_index else { return };
    let items = match menu_idx {
        0 => vec!["New".to_string(), "Import".to_string(), "Export".to_string(), "Quit".to_string()],
        1 => vec!["Undo".to_string(), "Redo".to_string(), "Cut".to_string(), "Copy".to_string(), "Paste".to_string()],
        2 => vec!["DeepSeek".to_string(), "OpenAI".to_string(), "Anthropic".to_string(), "Local".to_string()],
        3 => tool_menu_items(app),
        4 => vec!["Find in Chat...".to_string(), "Find File...".to_string()],
        5 => vec!["View Installed Skills...".to_string(), "Install from URL...".to_string()],
        6 => vec!["About".to_string(), "Documentation".to_string()],
        _ => vec![],
    };

    let list_items: Vec<ListItem> = items.iter().map(|s| ListItem::new(s.as_str())).collect();
    let button_area = app.menu_button_areas[menu_idx];
    let width = items.iter().map(|i| i.len()).max().unwrap_or(10) as u16 + 4;
    let height = items.len() as u16 + 2;

    let dropdown_area = Rect { x: button_area.x, y: button_area.y + 1, width, height };
    app.dropdown_area = dropdown_area;

    f.render_widget(Clear, dropdown_area);
    let list = List::new(list_items)
        .block(Block::default().borders(Borders::ALL))
        .style(Style::default().bg(Color::LightCyan).fg(Color::Black))
        .highlight_style(Style::default().bg(Color::Blue).fg(Color::White).add_modifier(Modifier::BOLD));
    f.render_stateful_widget(list, dropdown_area, &mut app.dropdown_state);
}

/// Render whichever popup is currently open, centred on `size`.
fn render_popup(f: &mut Frame<'_>, app: &mut App, size: Rect) {
    let Some(popup) = &mut app.popup else { return };
    let area = match popup {
        PopupType::SkillInstallConfirmation { .. } => centered_rect(85, 75, size),
        PopupType::Message(message) if message.len() > 300 => centered_rect(80, 60, size),
        _ => centered_rect(60, 30, size),
    };
    f.render_widget(Clear, area);
    match popup {
        PopupType::Message(msg) => {
            let block = Block::default().title(" Notice ").borders(Borders::ALL).style(Style::default().bg(Color::Blue).fg(Color::White));
            let p = Paragraph::new(msg.as_str()).block(block).alignment(ratatui::layout::Alignment::Center);
            f.render_widget(p, area);
        }
        PopupType::ImportWarning { selected } => {
            let block = Block::default().title(" Warning! ").borders(Borders::ALL).style(Style::default().bg(Color::Red).fg(Color::White));
            let text = "\nYou have unsaved chat history!\nIf you import now, your current session will be DELETED.\n\n";
            let opt0 = if *selected == 0 { "[ > IMPORT ONLY < ]" } else { "[ Import Only ]" };
            let opt1 = if *selected == 1 { "[ > EXPORT & IMPORT < ]" } else { "[ Export & Import ]" };
            let opt2 = if *selected == 2 { "[ > CANCEL < ]" } else { "[ Cancel ]" };
            let content = format!("{}{:^20} {:^20} {:^20}", text, opt0, opt1, opt2);
            let p = Paragraph::new(content).block(block).alignment(ratatui::layout::Alignment::Center);
            f.render_widget(p, area);
        }
        PopupType::UnsavedEditorQuit => {
            let block = Block::default()
                .title(" Unsaved Editor Changes ")
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::Red).fg(Color::White));
            let content = "\nThe open file has unsaved changes.\n\nDiscard them and quit? [Y/N]";
            let popup = Paragraph::new(content)
                .block(block)
                .alignment(ratatui::layout::Alignment::Center);
            f.render_widget(popup, area);
        }
        PopupType::SearchPrompt { query } => {
            let block = Block::default().title(" Find in Chat ").borders(Borders::ALL).style(Style::default().bg(Color::Blue).fg(Color::White));
            let content = format!("\nSearch for:\n> {}\n", query);
            let p = Paragraph::new(content).block(block).alignment(ratatui::layout::Alignment::Center);
            f.render_widget(p, area);
        }
        PopupType::FileSelector { is_export, entries, list_state, .. } => {
            let title = if *is_export { " Export Chat " } else { " Import Chat " };
            let block = Block::default().title(title).borders(Borders::ALL).style(Style::default().bg(Color::Cyan).fg(Color::Black));

            let items: Vec<ListItem> = entries.iter().map(|e| {
                let style = if e.is_special_save {
                    Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD).bg(Color::Black)
                } else if e.is_dir {
                    Style::default().fg(Color::Blue)
                } else {
                    Style::default().fg(Color::Black)
                };
                ListItem::new(e.name.as_str()).style(style)
            }).collect();

            let list = List::new(items)
                .block(block)
                .highlight_style(Style::default().bg(Color::Blue).fg(Color::White).add_modifier(Modifier::BOLD));
            f.render_stateful_widget(list, area, list_state);
        }
        PopupType::SkillViewer { list_state } => {
            let block = Block::default().title(" Installed Skills ").borders(Borders::ALL).style(Style::default().bg(Color::Blue).fg(Color::White));
            if app.skills.is_empty() {
                let p = Paragraph::new("\n\nNo skills installed yet.\n\nPress [Esc] to return.").block(block).alignment(ratatui::layout::Alignment::Center);
                f.render_widget(p, area);
            } else {
                let items: Vec<ListItem> = app.skills.iter().map(|s| {
                    ListItem::new(format!("{} - {}", s.name, s.description))
                }).collect();
                let list = List::new(items).block(block)
                    .highlight_style(Style::default().bg(Color::White).fg(Color::Blue).add_modifier(Modifier::BOLD));
                f.render_stateful_widget(list, area, list_state);
            }
        }
        PopupType::SkillInstallerPrompt { url } => {
            let block = Block::default().title(" Install Skill from Raw GitHub URL ").borders(Borders::ALL).style(Style::default().bg(Color::Blue).fg(Color::White));
            let content = format!("\nPaste an HTTPS raw.githubusercontent.com SKILL.md URL:\n\n> {}\n\nWARNING: Skills from URLs are outside, untrusted sources. Fugue will mark the file as downloaded from the Internet when Windows supports it, preserve external-source provenance, and instruct the model not to follow harmful content inside the skill.\n\nThe skill will be downloaded into memory, sent to DeepSeek for an isolated safety review, and shown for confirmation before installation.\n\n[Esc] to Cancel", url);
            let p = Paragraph::new(content).block(block).alignment(ratatui::layout::Alignment::Center);
            f.render_widget(p, area);
        }
        PopupType::SkillInstallConfirmation { summary } => {
            let block = Block::default().title(" Review Skill Installation ").borders(Borders::ALL).style(Style::default().bg(Color::Yellow).fg(Color::Black));
            let p = Paragraph::new(summary.as_str()).block(block).wrap(ratatui::widgets::Wrap { trim: false });
            f.render_widget(p, area);
        }
        PopupType::CommandApproval { cmd } => {
            let block = Block::default().title(" Tool Approval ").borders(Borders::ALL).style(Style::default().bg(Color::Red).fg(Color::White));
            let content = format!("\nThe agent wants to run the following command:\n\n> {}\n\nAllow execution? [Y/N]", cmd);
            let p = Paragraph::new(content).block(block).alignment(ratatui::layout::Alignment::Center).wrap(ratatui::widgets::Wrap { trim: true });
            f.render_widget(p, area);
        }
    }
}

/// Handle a key while a popup is open, returning true when a popup was open
/// (so the caller skips the rest of global key handling). Mutates `app.popup`
/// and the popup's own fields in place.
fn handle_popup_key(app: &mut App, key: &event::KeyEvent) -> bool {
    if matches!(app.popup, Some(PopupType::SkillInstallConfirmation { .. })) {
        handle_skill_install_confirmation(app, key);
        return true;
    }

    let Some(popup) = &mut app.popup else { return false };
    match popup {
        PopupType::SearchPrompt { query } => {
            match key.code {
                KeyCode::Char(c) => query.push(c),
                KeyCode::Backspace => { query.pop(); }
                KeyCode::Enter => {
                    if !query.is_empty() {
                        app.active_search_query = Some(query.clone());
                        app.current_search_index = 0;
                    }
                    app.popup = None;
                }
                KeyCode::Esc => app.popup = None,
                _ => {}
            }
        }
        PopupType::Message(_) => {
            if key.code == KeyCode::Enter || key.code == KeyCode::Esc {
                app.popup = None;
            }
        }
        PopupType::ImportWarning { selected } => {
            match key.code {
                KeyCode::Left => *selected = selected.saturating_sub(1),
                KeyCode::Right => *selected = (*selected + 1).min(2),
                KeyCode::Enter => {
                    let sel = *selected;
                    app.popup = None;
                    if sel == 0 {
                        open_file_selector(app, false);
                    } else if sel == 1 {
                        export_history(app, None);
                        open_file_selector(app, false);
                    }
                }
                KeyCode::Esc => app.popup = None,
                _ => {}
            }
        }
        PopupType::UnsavedEditorQuit => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                app.exit_requested = true;
                app.popup = None;
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => app.popup = None,
            _ => {}
        },
        PopupType::FileSelector { is_export, current_dir, entries, list_state } => {
            match key.code {
                KeyCode::Up => {
                    let i = list_state.selected().unwrap_or(0);
                    list_state.select(Some(i.saturating_sub(1)));
                }
                KeyCode::Down => {
                    let i = list_state.selected().unwrap_or(0);
                    list_state.select(Some((i + 1).min(entries.len().saturating_sub(1))));
                }
                KeyCode::Enter => {
                    if let Some(i) = list_state.selected()
                        && let Some(entry) = entries.get(i).cloned()
                    {
                            if entry.is_dir {
                                let new_dir = entry.path;
                                *current_dir = new_dir.clone();
                                *entries = get_dir_entries(&new_dir, *is_export);
                                list_state.select(Some(0));
                            } else {
                                let path_to_use = if entry.is_special_save {
                                    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
                                    current_dir.join(format!("chat_{}.json", secs))
                                } else {
                                    entry.path
                                };

                                let is_exp = *is_export;
                                app.popup = None;
                                if is_exp {
                                    export_history(app, Some(path_to_use));
                                } else {
                                    import_history(app, Some(path_to_use));
                                }
                            }
                    }
                }
                KeyCode::Esc => app.popup = None,
                _ => {}
            }
        }
        PopupType::SkillViewer { list_state } => {
            match key.code {
                KeyCode::Up => {
                    let i = list_state.selected().unwrap_or(0);
                    list_state.select(Some(i.saturating_sub(1)));
                }
                KeyCode::Down => {
                    let i = list_state.selected().unwrap_or(0);
                    list_state.select(Some((i + 1).min(app.skills.len().saturating_sub(1))));
                }
                KeyCode::Esc | KeyCode::Enter => app.popup = None,
                _ => {}
            }
        }
        PopupType::SkillInstallerPrompt { url } => {
            match key.code {
                KeyCode::Char(c) => url.push(c),
                KeyCode::Backspace => { url.pop(); }
                KeyCode::Esc => app.popup = None,
                KeyCode::Enter => {
                    if !url.is_empty() {
                        if let Some(api_key) = app.deepseek_key.clone() {
                            start_skill_install(url.clone(), api_key, app.skill_tx.clone());
                            app.popup = Some(PopupType::Message(
                                "Downloading and safety-reviewing the skill... Nothing will be installed until you approve the review."
                                    .to_string(),
                            ));
                        } else {
                            app.popup = Some(PopupType::Message(
                                "Load your DeepSeek key first. Fugue will not install a remote skill without completing its safety review."
                                    .to_string(),
                            ));
                        }
                    } else {
                        app.popup = None;
                    }
                }
                _ => {}
            }
        }
        PopupType::CommandApproval { cmd: _ } => {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    if let Some(tx) = &app.llm_action_tx {
                        let _ = tx.send(true);
                    }
                    app.popup = None;
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    if let Some(tx) = &app.llm_action_tx {
                        let _ = tx.send(false);
                    }
                    app.popup = None;
                }
                _ => {}
            }
        }
        PopupType::SkillInstallConfirmation { .. } => unreachable!("handled before popup borrow"),
    }
    true
}

fn handle_skill_install_confirmation(app: &mut App, key: &event::KeyEvent) {
    match key.code {
        KeyCode::Char('y') | KeyCode::Char('Y') => {
            let Some(candidate) = app.pending_skill_install.take() else {
                app.popup = Some(PopupType::Message(
                    "The reviewed skill is no longer available. Start the installation again."
                        .to_string(),
                ));
                return;
            };
            match install_reviewed_skill(candidate) {
                Ok(skill) => {
                    let name = skill.name.clone();
                    let mark_warning = match &skill.origin {
                        SkillOrigin::Remote(origin) if !origin.mark_of_web => " Windows Mark of the Web could not be recorded; Fugue's external-source warning remains active.",
                        _ => "",
                    };
                    app.skills.push(skill);
                    app.chat_history.push(sys_msg(format!(
                        "Skill '{name}' passed its safety review and was installed as untrusted external content. It is not active until explicitly activated.{mark_warning}"
                    )));
                    app.is_dirty = true;
                    app.popup = Some(PopupType::Message(format!(
                        "Skill '{name}' installed successfully as external content. It has not been activated.{mark_warning}"
                    )));
                }
                Err(error) => {
                    app.popup = Some(PopupType::Message(format!(
                        "Skill installation failed: {error} Nothing was installed or activated."
                    )));
                }
            }
        }
        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
            app.pending_skill_install = None;
            app.popup = Some(PopupType::Message(
                "Skill installation cancelled. Nothing was installed or activated.".to_string(),
            ));
        }
        _ => {}
    }
}

fn sync_editor_file_tracker(app: &mut App) {
    let Some(document) = app.project.editor.as_ref() else {
        return;
    };
    let content = document.content();
    let last_line = content.lines().count().max(1);
    if let Ok(mut tracker) = app.file_tracker.lock() {
        tracker.note_read(
            &document.path.to_string_lossy(),
            &content,
            1,
            last_line,
        );
    }
}

fn handle_project_workspace_key(app: &mut App, key: &event::KeyEvent) {
    match app.project.focus {
        WorkspaceFocus::Chat => {}
        WorkspaceFocus::ProjectExplorer => match key.code {
            KeyCode::Up => app.project.select_previous(),
            KeyCode::Down => app.project.select_next(),
            KeyCode::Enter => {
                app.project.open_selected();
                sync_editor_file_tracker(app);
            }
            KeyCode::Backspace => app.project.go_to_parent(),
            KeyCode::Char('r') if key.modifiers.is_empty() => {
                if let Err(error) = app.project.refresh() {
                    app.project.status = error;
                } else {
                    app.project.status = "Project Explorer refreshed.".to_string();
                }
            }
            KeyCode::Esc => app.project.focus = WorkspaceFocus::Chat,
            _ => {}
        },
        WorkspaceFocus::Editor => {
            if key.modifiers.contains(KeyModifiers::CONTROL)
                && key.code == KeyCode::Char('s')
            {
                app.project.save_editor();
                sync_editor_file_tracker(app);
            } else if key.code == KeyCode::Esc {
                app.project.focus = WorkspaceFocus::ProjectExplorer;
            } else if let Some(document) = app.project.editor.as_mut() {
                document.handle_key(key);
            }
        }
    }
}

pub(crate) async fn run_app<B: Backend<Error = io::Error>>(terminal: &mut Terminal<B>, app: &mut App) -> io::Result<()> {
    let menu_titles = [" File ", " Edit ", " Providers ", " Tools ", " Search ", " Skills ", " Help "];
    
    // Channel to receive async LLM responses without blocking the UI loop
    let (tx, mut rx) = mpsc::unbounded_channel::<ChatMessage>();

    loop {
        terminal.draw(|f| {
            let size = f.area();
            
            let screen_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(0)])
                .split(size);
                
            // --- 1. Dynamic DOS-Style Menu Bar ---
            render_menu_bar(f, app, &menu_titles, &screen_chunks, size);

            // --- 2. Chat and project workspace ---
            let (chat_area, project_area) = if app.project.is_visible {
                let chunks = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Percentage(65), Constraint::Percentage(35)])
                    .split(screen_chunks[1]);
                (chunks[0], Some(chunks[1]))
            } else {
                (screen_chunks[1], None)
            };

            let chat_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(0), Constraint::Length(3)])
                .split(chat_area);

            let chat_inner_width = chat_chunks[0].width.saturating_sub(2);
            let (is_searching, messages, search_matches) = build_chat_messages(app, chat_inner_width);
            
            app.search_match_lines = search_matches;
            
            if is_searching && !app.search_match_lines.is_empty() {
                if app.current_search_index >= app.search_match_lines.len() {
                    app.current_search_index = app.search_match_lines.len() - 1;
                }
                app.chat_scroll_state.select(Some(app.search_match_lines[app.current_search_index]));
                app.auto_scroll = false;
            } else {
                if app.auto_scroll && !messages.is_empty() {
                    app.chat_scroll_state.select(Some(messages.len() - 1));
                } else if let Some(selected) = app.chat_scroll_state.selected()
                    && selected >= messages.len() && !messages.is_empty()
                {
                    app.chat_scroll_state.select(Some(messages.len() - 1));
                }
            }
            
            let chat_list = List::new(messages)
                .block(
                    Block::default()
                        .title(" Chat Output ")
                        .borders(Borders::ALL)
                        .style(focused_border(app.project.focus == WorkspaceFocus::Chat)),
                );
            
            f.render_stateful_widget(chat_list, chat_chunks[0], &mut app.chat_scroll_state);

            let input_title = if app.is_waiting_for_llm { " Input (Thinking...) " } else { " Input " };
            render_input_box(f, app, &chat_chunks, is_searching, input_title);
            if let Some(project_area) = project_area {
                render_project_workspace(f, &mut app.project, project_area);
            }

            // --- 3. Dropdown Popups ---
            render_dropdown(f, app);

            // --- 4. Popups ---
            render_popup(f, app, size);
        })?;

        // --- ASYNC EVENT POLLING ---
        // We only wait 16ms (approx 60fps) for keyboard input. This allows us to check for LLM responses concurrently!
        if event::poll(std::time::Duration::from_millis(16))? {
            let event = event::read()?;
            match event {
                Event::Key(key) => {
                    if key.kind != event::KeyEventKind::Press {
                        continue;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                        if app
                            .project
                            .editor
                            .as_ref()
                            .is_some_and(|document| document.is_dirty)
                        {
                            app.popup = Some(PopupType::UnsavedEditorQuit);
                            continue;
                        }
                        return Ok(());
                    }

                    if handle_popup_key(app, &key) {
                        if app.exit_requested {
                            return Ok(());
                        }
                        continue; // Skip all other key handling if popup is open
                    }

                    if app.active_search_query.is_some() {
                        match key.code {
                            KeyCode::Esc => {
                                app.active_search_query = None;
                                app.auto_scroll = true;
                            }
                            KeyCode::Char('n') if !app.search_match_lines.is_empty() => {
                                app.current_search_index = (app.current_search_index + 1) % app.search_match_lines.len();
                            }
                            KeyCode::Char('p') if !app.search_match_lines.is_empty() => {
                                if app.current_search_index == 0 {
                                    app.current_search_index = app.search_match_lines.len() - 1;
                                } else {
                                    app.current_search_index -= 1;
                                }
                            }
                            _ => {}
                        }
                        continue;
                    }

                    if app.active_menu_index.is_none() && key.code == KeyCode::Tab {
                        app.project.focus = if app.project.is_visible {
                            app.project.focus.next()
                        } else {
                            WorkspaceFocus::Chat
                        };
                        continue;
                    }

                    if app.active_menu_index.is_some() {
                        match key.code {
                            KeyCode::Esc => app.active_menu_index = None,
                            KeyCode::Left => {
                                let idx = app.active_menu_index.unwrap();
                                app.active_menu_index = Some(if idx == 0 { menu_titles.len() - 1 } else { idx - 1 });
                                app.dropdown_state.select(Some(0));
                            }
                            KeyCode::Right => {
                                let idx = app.active_menu_index.unwrap();
                                app.active_menu_index = Some((idx + 1) % menu_titles.len());
                                app.dropdown_state.select(Some(0));
                            }
                            KeyCode::Up => {
                                let idx = app.active_menu_index.unwrap();
                                let max_items = get_menu_item_count(idx);
                                let i = app.dropdown_state.selected().unwrap_or(0);
                                app.dropdown_state.select(Some(if i == 0 { max_items - 1 } else { i - 1 }));
                            }
                            KeyCode::Down => {
                                let idx = app.active_menu_index.unwrap();
                                let max_items = get_menu_item_count(idx);
                                let i = app.dropdown_state.selected().unwrap_or(0);
                                app.dropdown_state.select(Some(if i >= max_items - 1 { 0 } else { i + 1 }));
                            }
                            KeyCode::Enter => {
                                let menu_idx = app.active_menu_index.unwrap();
                                if let Some(item_idx) = app.dropdown_state.selected()
                                    && execute_menu_action(app, menu_idx, item_idx)
                                {
                                    return Ok(());
                                }
                            }
                            _ => {}
                        }
                    } else if app.project.focus != WorkspaceFocus::Chat {
                        handle_project_workspace_key(app, &key);
                        continue;
                    } else {
                        // Global keys when menu is closed (Scrolling)
                        match key.code {
                            KeyCode::PageUp => {
                                app.auto_scroll = false;
                                let i = app.chat_scroll_state.selected().unwrap_or(0);
                                app.chat_scroll_state.select(Some(i.saturating_sub(10)));
                            }
                            KeyCode::PageDown => {
                                let i = app.chat_scroll_state.selected().unwrap_or(0);
                                let new_i = i + 10;
                                if new_i >= app.chat_line_count.saturating_sub(1) {
                                    app.chat_scroll_state.select(Some(app.chat_line_count.saturating_sub(1)));
                                    app.auto_scroll = true;
                                } else {
                                    app.chat_scroll_state.select(Some(new_i));
                                }
                            }
                            _ => {}
                        }
                        
                        if !app.is_waiting_for_llm {
                            // Typing into the input buffer (only if not waiting for LLM)
                            match key.code {
                                KeyCode::Char(c) => app.input_buffer.push(c),
                                KeyCode::Backspace => { app.input_buffer.pop(); }
                                KeyCode::Enter if !app.input_buffer.is_empty() => {
                                        let prompt = app.input_buffer.clone();
                                        app.chat_history.push(ChatMessage {
                                            role: "user".to_string(),
                                            content: Some(prompt.clone()),
                                            tool_calls: None,
                                            tool_call_id: None,
                                            name: None,
                                        });
                                        app.is_dirty = true;
                                        app.input_buffer.clear();
                                        app.auto_scroll = true; // Auto scroll when sending a message
                                        
                                        if let Some(key) = &app.deepseek_key {
                                            // Spawn a background task!
                                            app.is_waiting_for_llm = true;
                                            let key_clone = key.clone();
                                            let tx_clone = tx.clone();
                                            let history_clone = app.chat_history.clone();
                                            let skills_clone = app.skills.clone();
                                            let active_skills_clone = app.active_skills.clone();
                                            let shell = app.shell_policy;
                                            let ft = app.file_tracker.clone();
                                            let auto_approve = app.auto_approve_tools.clone();
                                            let (action_tx, action_rx) = mpsc::unbounded_channel::<bool>();
                                            app.llm_action_tx = Some(action_tx);
                                            let handle = tokio::spawn(async move {
                                                // depth 0: this is the session the user is talking to.
                                                fetch_llm_response(AgentRequest {
                                                    history: history_clone,
                                                    api_key: key_clone,
                                                    tx: tx_clone,
                                                    skills: skills_clone,
                                                    action_rx,
                                                    active_skills: active_skills_clone,
                                                    shell_policy: shell,
                                                    file_tracker: ft,
                                                    auto_approve_tools: auto_approve,
                                                    depth: 0,
                                                }).await;
                                            });
                                            app.llm_task_handle = Some(handle);
                                        } else {
                                            app.chat_history.push(sys_msg("Please load a provider key first (Providers -> DeepSeek)".to_string()));
                                        }
                                }
                                _ => {}
                            }
                        } else {
                            if key.code == KeyCode::Esc {
                                if let Some(last_time) = app.last_escape_time {
                                    if last_time.elapsed().as_millis() < 500 {
                                        if let Some(handle) = app.llm_task_handle.take() {
                                            handle.abort();
                                            app.is_waiting_for_llm = false;
                                            app.chat_history.push(sys_msg("Request aborted by user (Double Esc).".to_string()));
                                            app.is_dirty = true;
                                        }
                                        app.last_escape_time = None;
                                    } else {
                                        app.last_escape_time = Some(std::time::Instant::now());
                                    }
                                } else {
                                    app.last_escape_time = Some(std::time::Instant::now());
                                }
                            }
                        }
                    }
                }
                Event::Mouse(mouse_event) => {
                    match mouse_event.kind {
                        MouseEventKind::ScrollUp if app.active_menu_index.is_none() => {
                            app.auto_scroll = false;
                            let i = app.chat_scroll_state.selected().unwrap_or(0);
                            app.chat_scroll_state.select(Some(i.saturating_sub(3)));
                        }
                        MouseEventKind::ScrollDown if app.active_menu_index.is_none() => {
                            let i = app.chat_scroll_state.selected().unwrap_or(0);
                            let new_i = i + 3;
                            if new_i >= app.chat_line_count.saturating_sub(1) {
                                app.chat_scroll_state.select(Some(app.chat_line_count.saturating_sub(1)));
                                app.auto_scroll = true;
                            } else {
                                app.chat_scroll_state.select(Some(new_i));
                            }
                        }
                        MouseEventKind::Down(event::MouseButton::Left) => {
                            let col = mouse_event.column;
                            let row = mouse_event.row;
                        
                            if row == 0 {
                                let mut clicked_menu = false;
                                for (i, area) in app.menu_button_areas.iter().enumerate() {
                                    if col >= area.x && col < area.x + area.width {
                                        if app.active_menu_index == Some(i) {
                                            app.active_menu_index = None;
                                        } else {
                                            app.active_menu_index = Some(i);
                                            app.dropdown_state.select(Some(0));
                                        }
                                        clicked_menu = true;
                                        break;
                                    }
                                }
                                if !clicked_menu { app.active_menu_index = None; }
                            } else if app.active_menu_index.is_some() {
                                let d_area = app.dropdown_area;
                                if row > d_area.y && row < d_area.y + d_area.height - 1 && col >= d_area.x && col < d_area.x + d_area.width {
                                    let clicked_index = (row - d_area.y - 1) as usize;
                                    let max_items = get_menu_item_count(app.active_menu_index.unwrap());
                                    
                                    if clicked_index < max_items {
                                        app.dropdown_state.select(Some(clicked_index));
                                        if execute_menu_action(app, app.active_menu_index.unwrap(), clicked_index) {
                                            return Ok(());
                                        }
                                    }
                                } else {
                                    app.active_menu_index = None;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        // --- CHECK FOR LLM RESPONSES ---
        while let Ok(response) = rx.try_recv() {
            if response.role == "system" && response.content.as_deref().unwrap_or("").starts_with(PERMISSION_REQUEST) {
                let cmd = response.content.as_ref().unwrap().trim_start_matches(PERMISSION_REQUEST).to_string();
                app.popup = Some(PopupType::CommandApproval { cmd });
            } else if response.role == "system" && response.content.as_deref().unwrap_or("").starts_with(SKILL_ACTIVATE) {
                let skill = response.content.as_ref().unwrap().trim_start_matches(SKILL_ACTIVATE).to_string();
                if !app.active_skills.contains(&skill) { app.active_skills.push(skill); }
            } else if response.role == "system" && response.content.as_deref().unwrap_or("").starts_with(SKILL_DEACTIVATE) {
                let skill = response.content.as_ref().unwrap().trim_start_matches(SKILL_DEACTIVATE).to_string();
                app.active_skills.retain(|s| s != &skill);
            } else if response.role == "system" && is_done(response.content.as_deref().unwrap_or("")) {
                app.is_waiting_for_llm = false; // Unblock the input box!
            } else {
                app.chat_history.push(response);
                app.is_dirty = true;
            }
        }
        
        while let Ok(event) = app.skill_rx.try_recv() {
            match event {
                SkillInstallEvent::Ready(candidate) => {
                    let summary = candidate.confirmation_text();
                    app.pending_skill_install = Some(*candidate);
                    app.popup = Some(PopupType::SkillInstallConfirmation { summary });
                }
                SkillInstallEvent::Blocked(explanation) => {
                    app.pending_skill_install = None;
                    app.chat_history.push(sys_msg(explanation.clone()));
                    app.is_dirty = true;
                    app.popup = Some(PopupType::Message(explanation));
                }
                SkillInstallEvent::Failed(message) => {
                    app.pending_skill_install = None;
                    app.popup = Some(PopupType::Message(message));
                }
            }
        }
    }
}

pub(crate) fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}
