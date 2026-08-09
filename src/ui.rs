use crate::agent::{AgentRequest, fetch_llm_response};
use crate::api::ChatMessage;
use crate::change_review::ChangeReview;
use crate::language_service::{CompletionMenu, LanguageEvent, local_completions};
use crate::menu::*;
use crate::policy::ShellPolicy;
use crate::project::{ProjectWorkspace, WorkspaceFocus};
use crate::signals::*;
use crate::skill_installer::*;
use crate::skills::{SkillOrigin, sys_msg};
use crate::state::*;
use crossterm::event::{self, Event, KeyCode, KeyModifiers, MouseEventKind};
use ratatui::{
    Frame, Terminal,
    backend::Backend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, Paragraph},
};
use std::io;
use syntect::easy::HighlightLines;
use syntect::highlighting::Style as SynStyle;
use tokio::sync::mpsc;

struct CodeTheme<'a> {
    syntax_set: &'a syntect::parsing::SyntaxSet,
    theme: &'a syntect::highlighting::Theme,
}

const CODE_TAB_WIDTH: usize = 4;

/// Render the chat history as a horizontal list of terminal lines, each wrapped
/// to `chat_inner_width`. Also returns a flag saying whether a search is active
/// and the index into the list of every line matching that search, so the caller
/// can drive scroll-selection and the "Match N of M" counter.
fn build_chat_messages(
    app: &App,
    chat_inner_width: u16,
) -> (bool, Vec<ListItem<'static>>, Vec<usize>) {
    let mut messages: Vec<ListItem<'static>> = Vec::new();
    let mut search_matches: Vec<usize> = Vec::new();
    let query = app
        .active_search_query
        .clone()
        .unwrap_or_default()
        .to_lowercase();
    let is_searching = !query.is_empty();
    let theme = &app.theme_set.themes["base16-ocean.dark"];

    for m in &app.chat_history {
        let (display_text, style) = message_display(m);
        let mut in_code_block = false;
        let mut code_highlighter = None;

        for line in display_text.lines() {
            if line.trim().starts_with("```") {
                if in_code_block {
                    in_code_block = false;
                    code_highlighter = None;
                } else {
                    in_code_block = true;
                    let language = line.trim().trim_start_matches("```").trim();
                    let syntax = app
                        .syntax_set
                        .find_syntax_by_token(language)
                        .unwrap_or_else(|| app.syntax_set.find_syntax_plain_text());
                    code_highlighter = Some(HighlightLines::new(syntax, theme));
                }
                push_code_fence_line(&mut messages, line, chat_inner_width);
                continue;
            }

            if is_searching && line.to_lowercase().contains(&query) {
                let wrapped = textwrap::wrap(line, chat_inner_width as usize);
                for w in wrapped {
                    messages.push(
                        ListItem::new(w.into_owned()).style(
                            Style::default()
                                .bg(Color::Yellow)
                                .fg(Color::Black)
                                .add_modifier(Modifier::BOLD),
                        ),
                    );
                    search_matches.push(messages.len() - 1);
                }
            } else if let Some(highlighter) = code_highlighter.as_mut() {
                push_highlighted_code_line(
                    &mut messages,
                    highlighter,
                    &app.syntax_set,
                    line,
                    chat_inner_width,
                );
            } else {
                let wrapped_lines = textwrap::wrap(line, chat_inner_width as usize);
                for w_line in wrapped_lines {
                    messages.push(ListItem::new(Line::from(vec![Span::styled(
                        w_line.into_owned(),
                        style,
                    )])));
                }
            }
        }
    }
    (is_searching, messages, search_matches)
}

/// The styled chat-line prefix + body for one history message.
fn message_display(m: &ChatMessage) -> (String, Style) {
    if m.role == "user" {
        (
            prefixed_content("User", m.content.as_deref().unwrap_or("")),
            Style::default().fg(Color::Yellow),
        )
    } else if m.role == "assistant" {
        if let Some(content) = &m.content {
            (
                prefixed_content("Agent", content),
                Style::default().fg(Color::Green),
            )
        } else if let Some(calls) = &m.tool_calls {
            let names: Vec<String> = calls.iter().map(|c| c.function.name.clone()).collect();
            (
                format!("Agent is executing tools: {}", names.join(", ")),
                Style::default().fg(Color::Green),
            )
        } else {
            (String::new(), Style::default().fg(Color::Green))
        }
    } else if m.role == "tool" {
        (
            format!(
                ">> Tool Output [{}]:\n{}",
                m.name.as_deref().unwrap_or("unknown"),
                m.content.as_deref().unwrap_or("")
            ),
            Style::default().fg(Color::DarkGray),
        )
    } else {
        (
            format!("System: {}", m.content.as_deref().unwrap_or("")),
            Style::default().fg(Color::DarkGray),
        )
    }
}

fn prefixed_content(label: &str, content: &str) -> String {
    if content.contains("```") {
        format!("{label}:\n{content}")
    } else {
        format!("{label}: {content}")
    }
}

/// Syntax-highlight one plain-text line (not a fence) inside a code block and
/// push it to `messages`, wrapped to `chat_inner_width`.
fn push_highlighted_code_line(
    messages: &mut Vec<ListItem<'static>>,
    highlighter: &mut HighlightLines<'_>,
    syntax_set: &syntect::parsing::SyntaxSet,
    line: &str,
    chat_inner_width: u16,
) {
    let id = chat_inner_width as usize;
    let expanded_line = expand_tabs(line, CODE_TAB_WIDTH);
    let ranges: Vec<(SynStyle, &str)> = highlighter
        .highlight_line(&expanded_line, syntax_set)
        .unwrap_or_default();
    let bg = Color::Rgb(30, 30, 40);

    let mut current_wrapped_line: Vec<Span> = Vec::new();
    let mut current_len = 0;

    for (s_style, text) in ranges {
        let syntax_style = terminal_syntax_style(s_style).bg(bg);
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
                current_wrapped_line.push(Span::styled(remaining_text.to_string(), syntax_style));
                current_len += chars_count;
                remaining_text = "";
            } else {
                let mut byte_idx = 0;
                for (i, (b, _)) in remaining_text.char_indices().enumerate() {
                    if i == space_left {
                        byte_idx = b;
                        break;
                    }
                }
                if byte_idx == 0 {
                    byte_idx = remaining_text.len();
                }
                let (chunk, rest) = remaining_text.split_at(byte_idx);
                current_wrapped_line.push(Span::styled(chunk.to_string(), syntax_style));
                messages.push(ListItem::new(Line::from(current_wrapped_line.clone())));
                current_wrapped_line.clear();
                current_len = 0;
                remaining_text = rest;
            }
        }
    }

    if current_len > 0 {
        if current_len < id {
            current_wrapped_line.push(Span::styled(
                " ".repeat(id - current_len),
                Style::default().bg(bg),
            ));
        }
        messages.push(ListItem::new(Line::from(current_wrapped_line)));
    } else if line.is_empty() {
        messages.push(ListItem::new(Line::from(vec![Span::styled(
            " ".repeat(id),
            Style::default().bg(bg),
        )])));
    }
}

/// Push one ``` … ``` fence line, padded to the full width so the block keeps
/// its background.
fn push_code_fence_line(messages: &mut Vec<ListItem<'static>>, line: &str, chat_inner_width: u16) {
    let bg = Color::Rgb(30, 30, 40);
    let id = chat_inner_width as usize;
    let mut fence_spans = vec![Span::styled(
        line.to_string(),
        Style::default().fg(Color::DarkGray).bg(bg),
    )];
    let chars = line.chars().count();
    if chars < id {
        fence_spans.push(Span::styled(
            " ".repeat(id - chars),
            Style::default().bg(bg),
        ));
    }
    messages.push(ListItem::new(Line::from(fence_spans)));
}

/// Draw the search-mode banner or the text input box into the bottom chat chunk.
/// Also positions the text cursor so the caret follows the (possibly scrolled)
/// tail of the line being typed.
fn render_input_box(
    f: &mut Frame<'_>,
    app: &App,
    chat_chunks: &[Rect],
    is_searching: bool,
    input_title: &str,
) {
    if is_searching {
        let match_text = if app.search_match_lines.is_empty() {
            "No matches found. [Esc] to cancel.".to_string()
        } else {
            format!(
                "Match {} of {} | [n] Next | [p] Prev | [Esc] Cancel",
                app.current_search_index + 1,
                app.search_match_lines.len()
            )
        };
        let input_box = Paragraph::new(match_text)
            .block(
                Block::default()
                    .title(" Search Mode ")
                    .borders(Borders::ALL)
                    .style(Style::default().fg(Color::Yellow)),
            )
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
    let input_border_color =
        if app.active_menu_index.is_none() && app.project.focus == WorkspaceFocus::Chat {
            Color::Blue
        } else {
            Color::DarkGray
        };
    let input_box = Paragraph::new(input_text)
        .block(
            Block::default()
                .title(input_title)
                .borders(Borders::ALL)
                .style(Style::default().fg(input_border_color)),
        )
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

fn render_project_workspace(
    f: &mut Frame<'_>,
    workspace: &mut ProjectWorkspace,
    change_review: &ChangeReview,
    area: Rect,
    code_theme: &CodeTheme<'_>,
) {
    let panes = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(38), Constraint::Percentage(62)])
        .split(area);
    render_project_explorer(f, workspace, panes[0]);
    if change_review.is_visible {
        render_change_review(
            f,
            change_review,
            panes[1],
            workspace.focus == WorkspaceFocus::Review,
        );
    } else {
        render_project_editor(f, workspace, panes[1], code_theme);
    }
}

fn render_change_review(f: &mut Frame<'_>, review: &ChangeReview, area: Rect, is_focused: bool) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(28),
            Constraint::Min(4),
            Constraint::Length(1),
        ])
        .split(area);
    let files = review
        .files
        .iter()
        .map(|path| {
            let marker = if review.is_reviewed(path) {
                "[A]"
            } else {
                "[ ]"
            };
            ListItem::new(format!("{marker} {}", path.display()))
        })
        .collect::<Vec<_>>();
    let mut state = ratatui::widgets::ListState::default();
    if !files.is_empty() {
        state.select(Some(review.selected));
    }
    let list = List::new(files)
        .block(
            Block::default()
                .title(" Agent Change Review ")
                .borders(Borders::ALL)
                .style(focused_border(is_focused)),
        )
        .highlight_style(Style::default().bg(Color::Blue).fg(Color::White));
    f.render_stateful_widget(list, chunks[0], &mut state);
    let visible = review
        .lines
        .iter()
        .skip(review.scroll)
        .map(|line| {
            let color = if line.starts_with('+') && !line.starts_with("+++") {
                Color::Green
            } else if line.starts_with('-') && !line.starts_with("---") {
                Color::Red
            } else if line.starts_with("@@") {
                Color::Cyan
            } else {
                Color::Gray
            };
            Line::styled(line.clone(), Style::default().fg(color))
        })
        .collect::<Vec<_>>();
    f.render_widget(
        Paragraph::new(visible).block(Block::default().title(" Diff ").borders(Borders::ALL)),
        chunks[1],
    );
    f.render_widget(Paragraph::new(review.status.clone()), chunks[2]);
}

fn render_completion_menu(f: &mut Frame<'_>, menu: &CompletionMenu, area: Rect) {
    if menu.items.is_empty() {
        return;
    }
    let width = area.width.min(44);
    let height = (menu.items.len() as u16 + 2).min(10).min(area.height);
    let popup = Rect {
        x: area.right().saturating_sub(width),
        y: area.bottom().saturating_sub(height),
        width,
        height,
    };
    let items = menu
        .items
        .iter()
        .map(|item| ListItem::new(format!("{}  {}", item.label, item.detail)))
        .collect::<Vec<_>>();
    let mut state = ratatui::widgets::ListState::default();
    state.select(Some(menu.selected));
    f.render_widget(Clear, popup);
    f.render_stateful_widget(
        List::new(items)
            .block(Block::default().title(" Completion ").borders(Borders::ALL))
            .highlight_style(Style::default().bg(Color::Blue).fg(Color::White)),
        popup,
        &mut state,
    );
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

fn render_project_editor(
    f: &mut Frame<'_>,
    workspace: &mut ProjectWorkspace,
    area: Rect,
    code_theme: &CodeTheme<'_>,
) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(area);
    let is_focused = workspace.focus == WorkspaceFocus::Editor;
    let tabs = workspace
        .documents
        .iter()
        .enumerate()
        .map(|(index, document)| {
            let dirty = if document.is_dirty { "*" } else { "" };
            let style = if Some(index) == workspace.active_document {
                Style::default().fg(Color::Black).bg(Color::Cyan)
            } else {
                Style::default().fg(Color::Gray).bg(Color::DarkGray)
            };
            Span::styled(format!(" {}{dirty} ", document.file_name()), style)
        })
        .collect::<Vec<_>>();
    f.render_widget(Paragraph::new(Line::from(tabs)), chunks[0]);

    let status = workspace.status.clone();
    let Some(document) = workspace.active_document_mut() else {
        let empty = Paragraph::new("Select a text file in Project Explorer and press Enter.")
            .block(
                Block::default()
                    .title(" Editor ")
                    .borders(Borders::ALL)
                    .style(focused_border(is_focused)),
            );
        f.render_widget(empty, chunks[1]);
        f.render_widget(Paragraph::new(status), chunks[2]);
        return;
    };

    let visible_height = chunks[1].height.saturating_sub(2) as usize;
    if document.cursor_line < document.scroll_line {
        document.scroll_line = document.cursor_line;
    } else if visible_height > 0 && document.cursor_line >= document.scroll_line + visible_height {
        document.scroll_line = document.cursor_line + 1 - visible_height;
    }
    let number_width = document.lines.len().max(1).to_string().len();
    let content_width = chunks[1].width.saturating_sub(number_width as u16 + 3) as usize;
    let visual_cursor_column = visual_column(
        &document.lines[document.cursor_line],
        document.cursor_column,
        CODE_TAB_WIDTH,
    );
    let horizontal_scroll = visual_cursor_column.saturating_sub(content_width.saturating_sub(1));
    let syntax = document
        .path
        .extension()
        .and_then(|extension| extension.to_str())
        .and_then(|extension| code_theme.syntax_set.find_syntax_by_extension(extension))
        .unwrap_or_else(|| code_theme.syntax_set.find_syntax_plain_text());
    let mut highlighter = HighlightLines::new(syntax, code_theme.theme);
    let mut lines = Vec::with_capacity(visible_height);
    for (index, line) in document.lines.iter().enumerate() {
        let expanded_line = expand_tabs(line, CODE_TAB_WIDTH);
        let ranges = highlighter
            .highlight_line(&expanded_line, code_theme.syntax_set)
            .unwrap_or_default();
        if index < document.scroll_line {
            continue;
        }
        if index >= document.scroll_line + visible_height {
            break;
        }
        let mut spans = vec![Span::styled(
            format!("{:>number_width$} ", index + 1),
            Style::default().fg(Color::DarkGray),
        )];
        spans.extend(clipped_syntax_spans(
            ranges,
            horizontal_scroll,
            content_width,
        ));
        lines.push(Line::from(spans));
    }
    let dirty_marker = if document.is_dirty { " *" } else { "" };
    let editor = Paragraph::new(lines).block(
        Block::default()
            .title(format!(
                " Editor: {}{} ",
                document.file_name(),
                dirty_marker
            ))
            .borders(Borders::ALL)
            .style(focused_border(is_focused)),
    );
    f.render_widget(editor, chunks[1]);
    f.render_widget(Paragraph::new(status), chunks[2]);

    if is_focused && chunks[1].width > number_width as u16 + 3 && chunks[1].height > 2 {
        let cursor_x = chunks[1].x
            + number_width as u16
            + 2
            + visual_cursor_column.saturating_sub(horizontal_scroll) as u16;
        let cursor_y =
            chunks[1].y + 1 + document.cursor_line.saturating_sub(document.scroll_line) as u16;
        f.set_cursor_position((
            cursor_x.min(chunks[1].right().saturating_sub(2)),
            cursor_y.min(chunks[1].bottom().saturating_sub(2)),
        ));
    }
}

fn clipped_syntax_spans(
    ranges: Vec<(SynStyle, &str)>,
    skip: usize,
    width: usize,
) -> Vec<Span<'static>> {
    let visible_end = skip.saturating_add(width);
    let mut offset = 0usize;
    let mut spans = Vec::new();
    for (syntax_style, text) in ranges {
        let text_length = text.chars().count();
        let range_start = offset.max(skip);
        let range_end = offset.saturating_add(text_length).min(visible_end);
        if range_start < range_end {
            let visible = text
                .chars()
                .skip(range_start - offset)
                .take(range_end - range_start)
                .collect::<String>();
            spans.push(Span::styled(visible, terminal_syntax_style(syntax_style)));
        }
        offset += text_length;
        if offset >= visible_end {
            break;
        }
    }
    spans
}

fn terminal_syntax_style(syntax_style: SynStyle) -> Style {
    let mut style = Style::default().fg(Color::Rgb(
        syntax_style.foreground.r,
        syntax_style.foreground.g,
        syntax_style.foreground.b,
    ));
    let font = syntax_style.font_style;
    if font.contains(syntect::highlighting::FontStyle::BOLD) {
        style = style.add_modifier(Modifier::BOLD);
    }
    if font.contains(syntect::highlighting::FontStyle::ITALIC) {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if font.contains(syntect::highlighting::FontStyle::UNDERLINE) {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    style
}

fn expand_tabs(line: &str, tab_width: usize) -> String {
    let mut expanded = String::with_capacity(line.len());
    let mut column = 0usize;
    for character in line.chars() {
        if character == '\t' {
            let spaces = tab_width - column % tab_width;
            expanded.push_str(&" ".repeat(spaces));
            column += spaces;
        } else {
            expanded.push(character);
            column += 1;
        }
    }
    expanded
}

fn visual_column(line: &str, character_column: usize, tab_width: usize) -> usize {
    expand_tabs(
        &line.chars().take(character_column).collect::<String>(),
        tab_width,
    )
    .chars()
    .count()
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
        if app.change_review.is_visible {
            "[*] Agent Change Review"
        } else {
            "[ ] Agent Change Review"
        }
        .to_string(),
        if app.shell_policy == ShellPolicy::Unrestricted {
            "[*] Shell: On (unrestricted)"
        } else {
            "[ ] Shell: On (unrestricted)"
        }
        .to_string(),
        if app.shell_policy == ShellPolicy::NoShell {
            "[*] Shell: Off (no commands)"
        } else {
            "[ ] Shell: Off (no commands)"
        }
        .to_string(),
        if app
            .auto_approve_tools
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            "[*] Bypass Permissions (Autonomous)"
        } else {
            "[ ] Bypass Permissions"
        }
        .to_string(),
    ]
}

/// Draw the menu-bar row: each menu button, the leftover bar background, and the
/// right-aligned shell-policy indicator. Records where the buttons landed so the
/// input loop can hit-test mouse clicks against them.
fn render_menu_bar(
    f: &mut Frame<'_>,
    app: &mut App,
    menu_titles: &[&str],
    screen_chunks: &[Rect],
    size: Rect,
) {
    let mut x_offset = screen_chunks[0].x;
    let mut button_areas: Vec<Rect> = Vec::new();

    for (i, title) in menu_titles.iter().enumerate() {
        let width = title.len() as u16;
        let area = Rect {
            x: x_offset,
            y: screen_chunks[0].y,
            width,
            height: 1,
        };
        button_areas.push(area);

        let is_active = app.active_menu_index == Some(i);
        let bg = if is_active { Color::Blue } else { Color::Cyan };
        let fg = if is_active {
            Color::White
        } else {
            Color::Black
        };

        let p = Paragraph::new(*title).style(Style::default().bg(bg).fg(fg));
        f.render_widget(p, area);
        x_offset += width;
    }

    let remaining_width = size.width.saturating_sub(x_offset);
    if remaining_width > 0 {
        let rest_area = Rect {
            x: x_offset,
            y: screen_chunks[0].y,
            width: remaining_width,
            height: 1,
        };
        f.render_widget(
            Block::default().style(Style::default().bg(Color::Cyan)),
            rest_area,
        );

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
                    Style::default()
                        .bg(Color::Cyan)
                        .fg(fg)
                        .add_modifier(Modifier::BOLD),
                ),
                indicator_area,
            );
        }
    }
    app.menu_button_areas = button_areas;
}

/// Render the open dropdown below its menu button.
fn render_dropdown(f: &mut Frame<'_>, app: &mut App) {
    let Some(menu_idx) = app.active_menu_index else {
        return;
    };
    let items = match menu_idx {
        0 => vec![
            "New".to_string(),
            "Import".to_string(),
            "Export".to_string(),
            "Quit".to_string(),
        ],
        1 => vec![
            "Undo".to_string(),
            "Redo".to_string(),
            "Cut".to_string(),
            "Copy".to_string(),
            "Paste".to_string(),
        ],
        2 => vec![
            "DeepSeek".to_string(),
            "OpenAI".to_string(),
            "Anthropic".to_string(),
            "Local".to_string(),
        ],
        3 => tool_menu_items(app),
        4 => vec![
            "Find in Chat...".to_string(),
            "Find Next in File...".to_string(),
            "Find Previous in File...".to_string(),
            "Replace in File...".to_string(),
        ],
        5 => vec![
            "View Installed Skills...".to_string(),
            "Install from URL...".to_string(),
        ],
        6 => vec!["About".to_string(), "Documentation".to_string()],
        _ => vec![],
    };

    let list_items: Vec<ListItem> = items.iter().map(|s| ListItem::new(s.as_str())).collect();
    let button_area = app.menu_button_areas[menu_idx];
    let width = items.iter().map(|i| i.len()).max().unwrap_or(10) as u16 + 4;
    let height = items.len() as u16 + 2;

    let dropdown_area = Rect {
        x: button_area.x,
        y: button_area.y + 1,
        width,
        height,
    };
    app.dropdown_area = dropdown_area;

    f.render_widget(Clear, dropdown_area);
    let list = List::new(list_items)
        .block(Block::default().borders(Borders::ALL))
        .style(Style::default().bg(Color::LightCyan).fg(Color::Black))
        .highlight_style(
            Style::default()
                .bg(Color::Blue)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        );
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
            let block = Block::default()
                .title(" Notice ")
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::Blue).fg(Color::White));
            let p = Paragraph::new(msg.as_str())
                .block(block)
                .alignment(ratatui::layout::Alignment::Center);
            f.render_widget(p, area);
        }
        PopupType::ImportWarning { selected } => {
            let block = Block::default()
                .title(" Warning! ")
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::Red).fg(Color::White));
            let text = "\nYou have unsaved chat history!\nIf you import now, your current session will be DELETED.\n\n";
            let opt0 = if *selected == 0 {
                "[ > IMPORT ONLY < ]"
            } else {
                "[ Import Only ]"
            };
            let opt1 = if *selected == 1 {
                "[ > EXPORT & IMPORT < ]"
            } else {
                "[ Export & Import ]"
            };
            let opt2 = if *selected == 2 {
                "[ > CANCEL < ]"
            } else {
                "[ Cancel ]"
            };
            let content = format!("{}{:^20} {:^20} {:^20}", text, opt0, opt1, opt2);
            let p = Paragraph::new(content)
                .block(block)
                .alignment(ratatui::layout::Alignment::Center);
            f.render_widget(p, area);
        }
        PopupType::UnsavedEditorQuit => {
            let block = Block::default()
                .title(" Unsaved Editor Changes ")
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::Red).fg(Color::White));
            let content = "\nEditor tabs have unsaved changes.\nThey will remain in session recovery.\n\nQuit now? [Y/N]";
            let popup = Paragraph::new(content)
                .block(block)
                .alignment(ratatui::layout::Alignment::Center);
            f.render_widget(popup, area);
        }
        PopupType::UnsavedTabClose => {
            let block = Block::default()
                .title(" Close Unsaved Tab ")
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::Red).fg(Color::White));
            let popup = Paragraph::new("\nDiscard this tab's unsaved changes? [Y/N]")
                .block(block)
                .alignment(ratatui::layout::Alignment::Center);
            f.render_widget(popup, area);
        }
        PopupType::EditorFind { query, reverse } => {
            let direction = if *reverse { "previous" } else { "next" };
            let text = format!("\nFind {direction}:\n> {query}\n\nEnter: find | Esc: cancel");
            f.render_widget(
                Paragraph::new(text).block(
                    Block::default()
                        .title(" Find in File ")
                        .borders(Borders::ALL),
                ),
                area,
            );
        }
        PopupType::EditorReplace {
            query,
            replacement,
            editing_replacement,
        } => {
            let query_marker = if *editing_replacement { " " } else { ">" };
            let replacement_marker = if *editing_replacement { ">" } else { " " };
            let text = format!(
                "\n{query_marker} Find: {query}\n{replacement_marker} Replace: {replacement}\n\nTab: switch field | Enter: replace all | Esc: cancel"
            );
            f.render_widget(
                Paragraph::new(text).block(
                    Block::default()
                        .title(" Replace in File ")
                        .borders(Borders::ALL),
                ),
                area,
            );
        }
        PopupType::NewProjectFile { name } => {
            let text = format!("\nNew file name:\n> {name}\n\nEnter: create | Esc: cancel");
            f.render_widget(
                Paragraph::new(text).block(
                    Block::default()
                        .title(" New Project File ")
                        .borders(Borders::ALL),
                ),
                area,
            );
        }
        PopupType::RenameProjectEntry { name } => {
            let text = format!("\nNew name:\n> {name}\n\nEnter: rename | Esc: cancel");
            f.render_widget(
                Paragraph::new(text).block(
                    Block::default()
                        .title(" Rename Project Entry ")
                        .borders(Borders::ALL),
                ),
                area,
            );
        }
        PopupType::RevertProjectChange => {
            let text = "\nRevert the selected tracked file to HEAD?\nA backup will be saved under ~/.foreman-cli/review-backups.\n\nContinue? [Y/N]";
            f.render_widget(
                Paragraph::new(text)
                    .block(
                        Block::default()
                            .title(" Revert Reviewed Change ")
                            .borders(Borders::ALL),
                    )
                    .alignment(ratatui::layout::Alignment::Center),
                area,
            );
        }
        PopupType::SearchPrompt { query } => {
            let block = Block::default()
                .title(" Find in Chat ")
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::Blue).fg(Color::White));
            let content = format!("\nSearch for:\n> {}\n", query);
            let p = Paragraph::new(content)
                .block(block)
                .alignment(ratatui::layout::Alignment::Center);
            f.render_widget(p, area);
        }
        PopupType::FileSelector {
            is_export,
            entries,
            list_state,
            ..
        } => {
            let title = if *is_export {
                " Export Chat "
            } else {
                " Import Chat "
            };
            let block = Block::default()
                .title(title)
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::Cyan).fg(Color::Black));

            let items: Vec<ListItem> = entries
                .iter()
                .map(|e| {
                    let style = if e.is_special_save {
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD)
                            .bg(Color::Black)
                    } else if e.is_dir {
                        Style::default().fg(Color::Blue)
                    } else {
                        Style::default().fg(Color::Black)
                    };
                    ListItem::new(e.name.as_str()).style(style)
                })
                .collect();

            let list = List::new(items).block(block).highlight_style(
                Style::default()
                    .bg(Color::Blue)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            );
            f.render_stateful_widget(list, area, list_state);
        }
        PopupType::SkillViewer { list_state } => {
            let block = Block::default()
                .title(" Installed Skills ")
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::Blue).fg(Color::White));
            if app.skills.is_empty() {
                let p = Paragraph::new("\n\nNo skills installed yet.\n\nPress [Esc] to return.")
                    .block(block)
                    .alignment(ratatui::layout::Alignment::Center);
                f.render_widget(p, area);
            } else {
                let items: Vec<ListItem> = app
                    .skills
                    .iter()
                    .map(|s| ListItem::new(format!("{} - {}", s.name, s.description)))
                    .collect();
                let list = List::new(items).block(block).highlight_style(
                    Style::default()
                        .bg(Color::White)
                        .fg(Color::Blue)
                        .add_modifier(Modifier::BOLD),
                );
                f.render_stateful_widget(list, area, list_state);
            }
        }
        PopupType::SkillInstallerPrompt { url } => {
            let block = Block::default()
                .title(" Install Skill from Raw GitHub URL ")
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::Blue).fg(Color::White));
            let content = format!(
                "\nPaste an HTTPS raw.githubusercontent.com SKILL.md URL:\n\n> {}\n\nWARNING: Skills from URLs are outside, untrusted sources. foreman-cli will mark the file as downloaded from the Internet when Windows supports it, preserve external-source provenance, and instruct the model not to follow harmful content inside the skill.\n\nThe skill will be downloaded into memory, sent to DeepSeek for an isolated safety review, and shown for confirmation before installation.\n\n[Esc] to Cancel",
                url
            );
            let p = Paragraph::new(content)
                .block(block)
                .alignment(ratatui::layout::Alignment::Center);
            f.render_widget(p, area);
        }
        PopupType::SkillInstallConfirmation { summary } => {
            let block = Block::default()
                .title(" Review Skill Installation ")
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::Yellow).fg(Color::Black));
            let p = Paragraph::new(summary.as_str())
                .block(block)
                .wrap(ratatui::widgets::Wrap { trim: false });
            f.render_widget(p, area);
        }
        PopupType::CommandApproval { cmd } => {
            let block = Block::default()
                .title(" Tool Approval ")
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::Red).fg(Color::White));
            let content = format!(
                "\nThe agent wants to run the following command:\n\n> {}\n\nAllow execution? [Y/N]",
                cmd
            );
            let p = Paragraph::new(content)
                .block(block)
                .alignment(ratatui::layout::Alignment::Center)
                .wrap(ratatui::widgets::Wrap { trim: true });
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

    let Some(popup) = &mut app.popup else {
        return false;
    };
    match popup {
        PopupType::SearchPrompt { query } => match key.code {
            KeyCode::Char(c) => query.push(c),
            KeyCode::Backspace => {
                query.pop();
            }
            KeyCode::Enter => {
                if !query.is_empty() {
                    app.active_search_query = Some(query.clone());
                    app.current_search_index = 0;
                }
                app.popup = None;
            }
            KeyCode::Esc => app.popup = None,
            _ => {}
        },
        PopupType::Message(_) => {
            if key.code == KeyCode::Enter || key.code == KeyCode::Esc {
                app.popup = None;
            }
        }
        PopupType::ImportWarning { selected } => match key.code {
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
        },
        PopupType::UnsavedEditorQuit => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                app.exit_requested = true;
                app.popup = None;
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => app.popup = None,
            _ => {}
        },
        PopupType::UnsavedTabClose => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                app.project.force_close_active_document();
                persist_project_workspace(app);
                app.popup = None;
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => app.popup = None,
            _ => {}
        },
        PopupType::EditorFind { query, reverse } => match key.code {
            KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                query.push(character)
            }
            KeyCode::Backspace => {
                query.pop();
            }
            KeyCode::Enter => {
                app.editor_search_query = query.clone();
                let found = app
                    .project
                    .active_document_mut()
                    .is_some_and(|document| document.find_next(query, *reverse));
                app.project.status = if found {
                    format!("Found '{query}'.")
                } else {
                    format!("No match for '{query}'.")
                };
                app.popup = None;
            }
            KeyCode::Esc => app.popup = None,
            _ => {}
        },
        PopupType::EditorReplace {
            query,
            replacement,
            editing_replacement,
        } => match key.code {
            KeyCode::Tab => *editing_replacement = !*editing_replacement,
            KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if *editing_replacement {
                    replacement.push(character);
                } else {
                    query.push(character);
                }
            }
            KeyCode::Backspace => {
                if *editing_replacement {
                    replacement.pop();
                } else {
                    query.pop();
                }
            }
            KeyCode::Enter => {
                let count = app
                    .project
                    .active_document_mut()
                    .map(|document| document.replace_all(query, replacement))
                    .unwrap_or(0);
                app.project.status = format!("Replaced {count} occurrence(s).");
                sync_language_document(app);
                persist_project_workspace(app);
                app.popup = None;
            }
            KeyCode::Esc => app.popup = None,
            _ => {}
        },
        PopupType::NewProjectFile { name } => match key.code {
            KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                name.push(character)
            }
            KeyCode::Backspace => {
                name.pop();
            }
            KeyCode::Enter => {
                let name = name.clone();
                app.popup = None;
                if let Err(error) = app.project.create_file(&name) {
                    app.project.status = error;
                } else {
                    app.change_review.is_visible = false;
                }
                persist_project_workspace(app);
            }
            KeyCode::Esc => app.popup = None,
            _ => {}
        },
        PopupType::RenameProjectEntry { name } => match key.code {
            KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                name.push(character)
            }
            KeyCode::Backspace => {
                name.pop();
            }
            KeyCode::Enter => {
                let name = name.clone();
                app.popup = None;
                if let Err(error) = app.project.rename_selected(&name) {
                    app.project.status = error;
                }
                persist_project_workspace(app);
            }
            KeyCode::Esc => app.popup = None,
            _ => {}
        },
        PopupType::RevertProjectChange => match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                app.popup = None;
                if let Err(error) = app.change_review.revert_selected(&app.project.root) {
                    app.change_review.status = error;
                }
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => app.popup = None,
            _ => {}
        },
        PopupType::FileSelector {
            is_export,
            current_dir,
            entries,
            list_state,
        } => match key.code {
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
                            let secs = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap()
                                .as_secs();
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
        },
        PopupType::SkillViewer { list_state } => match key.code {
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
        },
        PopupType::SkillInstallerPrompt { url } => match key.code {
            KeyCode::Char(c) => url.push(c),
            KeyCode::Backspace => {
                url.pop();
            }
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
                                "Load your DeepSeek key first. foreman-cli will not install a remote skill without completing its safety review."
                                    .to_string(),
                            ));
                    }
                } else {
                    app.popup = None;
                }
            }
            _ => {}
        },
        PopupType::CommandApproval { cmd: _ } => match key.code {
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
        },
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
                        SkillOrigin::Remote(origin) if !origin.mark_of_web => {
                            " Windows Mark of the Web could not be recorded; foreman-cli's external-source warning remains active."
                        }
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
    let Some(document) = app.project.active_document() else {
        return;
    };
    let content = document.content();
    let last_line = content.lines().count().max(1);
    if let Ok(mut tracker) = app.file_tracker.lock() {
        tracker.note_read(&document.path.to_string_lossy(), &content, 1, last_line);
    }
}

fn poll_language_events(app: &mut App) {
    let mut became_ready = false;
    while let Some(event) = app.language_service.try_event() {
        match event {
            LanguageEvent::Status(status) => {
                app.language_service.status = status.clone();
                if status.starts_with("rust-analyzer ready") {
                    app.language_service.finish_initialize();
                    became_ready = true;
                }
                app.project.status = status;
            }
            LanguageEvent::Completions(items) => {
                if !items.is_empty() {
                    app.completions.set_items(items);
                }
            }
            LanguageEvent::Diagnostics { path, items } => {
                if app
                    .project
                    .active_document()
                    .is_some_and(|document| document.path == path)
                    && let Some(diagnostic) = items.first()
                {
                    app.project.status = format!(
                        "L{} [{}]: {}",
                        diagnostic.line, diagnostic.severity, diagnostic.message
                    );
                }
                app.diagnostics.insert(path, items);
            }
        }
    }
    if became_ready {
        sync_language_document(app);
    }
}

fn request_editor_completion(app: &mut App) {
    let Some(document) = app.project.active_document() else {
        return;
    };
    app.completions.set_items(local_completions(document));
    if let Err(error) = app.language_service.request_completion(document) {
        app.project.status = error;
    } else {
        app.project.status = "Requesting rust-analyzer completions...".to_string();
    }
}

fn persist_project_workspace(app: &mut App) {
    if let Err(error) = crate::workspace_recovery::save(&app.project) {
        app.project.status = error;
    }
}

fn sync_language_document(app: &mut App) {
    if let Some(document) = app.project.active_document() {
        app.language_service.sync_document(document);
    }
}

fn next_workspace_focus(current: WorkspaceFocus, review_visible: bool) -> WorkspaceFocus {
    if !review_visible {
        return current.next();
    }
    match current {
        WorkspaceFocus::Chat => WorkspaceFocus::ProjectExplorer,
        WorkspaceFocus::ProjectExplorer | WorkspaceFocus::Editor => WorkspaceFocus::Review,
        WorkspaceFocus::Review => WorkspaceFocus::Chat,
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
                if app.project.focus == WorkspaceFocus::Editor {
                    app.change_review.is_visible = false;
                }
                sync_editor_file_tracker(app);
            }
            KeyCode::Backspace => app.project.go_to_parent(),
            KeyCode::Char('n') if key.modifiers.is_empty() => {
                app.popup = Some(PopupType::NewProjectFile {
                    name: String::new(),
                });
            }
            KeyCode::F(2) => {
                if let Some(name) = app.project.selected_name() {
                    app.popup = Some(PopupType::RenameProjectEntry {
                        name: name.to_string(),
                    });
                }
            }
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
            if key.modifiers.contains(KeyModifiers::CONTROL) {
                match key.code {
                    KeyCode::Char('s') => {
                        app.project.save_editor();
                        sync_editor_file_tracker(app);
                    }
                    KeyCode::Tab => app
                        .project
                        .select_next_document(key.modifiers.contains(KeyModifiers::SHIFT)),
                    KeyCode::Char('w') => match app.project.close_active_document() {
                        Ok(()) => app.project.status = "Closed editor tab.".to_string(),
                        Err(_) => app.popup = Some(PopupType::UnsavedTabClose),
                    },
                    KeyCode::Char('f') => {
                        app.popup = Some(PopupType::EditorFind {
                            query: String::new(),
                            reverse: false,
                        });
                    }
                    KeyCode::Char('h') => {
                        app.popup = Some(PopupType::EditorReplace {
                            query: String::new(),
                            replacement: String::new(),
                            editing_replacement: false,
                        });
                    }
                    KeyCode::Char(' ') => request_editor_completion(app),
                    _ => {
                        if let Some(document) = app.project.active_document_mut() {
                            document.handle_key(key);
                        }
                    }
                }
            } else if key.code == KeyCode::Esc {
                app.project.focus = WorkspaceFocus::ProjectExplorer;
            } else if key.code == KeyCode::F(3) {
                if let Some(document) = app.project.active_document_mut() {
                    let found = document.find_next(
                        &app.editor_search_query,
                        key.modifiers.contains(KeyModifiers::SHIFT),
                    );
                    app.project.status = if found {
                        format!("Found '{}'.", app.editor_search_query)
                    } else {
                        "No active file search. Use Ctrl+F first.".to_string()
                    };
                }
            } else if let Some(document) = app.project.active_document_mut() {
                document.handle_key(key);
            }
        }
        WorkspaceFocus::Review => match key.code {
            KeyCode::Up => app.change_review.select_previous(&app.project.root),
            KeyCode::Down => app.change_review.select_next(&app.project.root),
            KeyCode::PageUp => app.change_review.scroll_up(),
            KeyCode::PageDown => app.change_review.scroll_down(),
            KeyCode::Char('a') | KeyCode::Char('A') => app.change_review.mark_reviewed(),
            KeyCode::Char('r') | KeyCode::Char('R') => {
                app.popup = Some(PopupType::RevertProjectChange);
            }
            KeyCode::Enter => {
                let path = app.change_review.selected_path().map(ToOwned::to_owned);
                let line = app.change_review.first_changed_line();
                if let Some(path) = path {
                    app.project.open_file_path(app.project.root.join(path));
                    if let (Some(document), Some(line)) = (app.project.active_document_mut(), line)
                    {
                        document.jump_to_line(line);
                    }
                    app.change_review.is_visible = false;
                }
            }
            KeyCode::Esc => {
                app.change_review.is_visible = false;
                app.project.focus = WorkspaceFocus::Editor;
            }
            _ => {}
        },
    }
    sync_language_document(app);
    persist_project_workspace(app);
}

pub(crate) async fn run_app<B: Backend<Error = io::Error>>(
    terminal: &mut Terminal<B>,
    app: &mut App,
) -> io::Result<()> {
    let menu_titles = [
        " File ",
        " Edit ",
        " Providers ",
        " Tools ",
        " Search ",
        " Skills ",
        " Help ",
    ];

    // Channel to receive async LLM responses without blocking the UI loop
    let (tx, mut rx) = mpsc::unbounded_channel::<ChatMessage>();

    loop {
        poll_language_events(app);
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
            let (is_searching, messages, search_matches) =
                build_chat_messages(app, chat_inner_width);

            app.search_match_lines = search_matches;

            if is_searching && !app.search_match_lines.is_empty() {
                if app.current_search_index >= app.search_match_lines.len() {
                    app.current_search_index = app.search_match_lines.len() - 1;
                }
                app.chat_scroll_state
                    .select(Some(app.search_match_lines[app.current_search_index]));
                app.auto_scroll = false;
            } else {
                if app.auto_scroll && !messages.is_empty() {
                    app.chat_scroll_state.select(Some(messages.len() - 1));
                } else if let Some(selected) = app.chat_scroll_state.selected()
                    && selected >= messages.len()
                    && !messages.is_empty()
                {
                    app.chat_scroll_state.select(Some(messages.len() - 1));
                }
            }

            let chat_list = List::new(messages).block(
                Block::default()
                    .title(" Chat Output ")
                    .borders(Borders::ALL)
                    .style(focused_border(app.project.focus == WorkspaceFocus::Chat)),
            );

            f.render_stateful_widget(chat_list, chat_chunks[0], &mut app.chat_scroll_state);

            let input_title = if app.is_waiting_for_llm {
                " Input (Thinking...) "
            } else {
                " Input "
            };
            render_input_box(f, app, &chat_chunks, is_searching, input_title);
            if let Some(project_area) = project_area {
                let code_theme = CodeTheme {
                    syntax_set: &app.syntax_set,
                    theme: &app.theme_set.themes["base16-ocean.dark"],
                };
                render_project_workspace(
                    f,
                    &mut app.project,
                    &app.change_review,
                    project_area,
                    &code_theme,
                );
                render_completion_menu(f, &app.completions, project_area);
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
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('c')
                    {
                        if app.project.has_unsaved_documents() {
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

                    if !app.completions.items.is_empty() {
                        match key.code {
                            KeyCode::Up => app.completions.select_previous(),
                            KeyCode::Down => app.completions.select_next(),
                            KeyCode::Enter | KeyCode::Tab => {
                                let completion = app.completions.selected_item();
                                app.completions.close();
                                if let (Some(document), Some(completion)) =
                                    (app.project.active_document_mut(), completion)
                                {
                                    if completion.replaces_prefix {
                                        document.replace_word_prefix(&completion.insert_text);
                                    } else {
                                        document.insert_text(&completion.insert_text);
                                    }
                                }
                                sync_language_document(app);
                                persist_project_workspace(app);
                            }
                            KeyCode::Esc => app.completions.close(),
                            _ => app.completions.close(),
                        }
                        continue;
                    }

                    if app.active_search_query.is_some() {
                        match key.code {
                            KeyCode::Esc => {
                                app.active_search_query = None;
                                app.auto_scroll = true;
                            }
                            KeyCode::Char('n') if !app.search_match_lines.is_empty() => {
                                app.current_search_index =
                                    (app.current_search_index + 1) % app.search_match_lines.len();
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

                    if app.active_menu_index.is_none()
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.code == KeyCode::Char('d')
                        && app.project.is_visible
                    {
                        app.change_review.toggle(&app.project.root);
                        app.project.focus = if app.change_review.is_visible {
                            WorkspaceFocus::Review
                        } else {
                            WorkspaceFocus::Editor
                        };
                        continue;
                    }

                    if app.active_menu_index.is_none()
                        && key.code == KeyCode::Tab
                        && key.modifiers.is_empty()
                    {
                        app.project.focus = if app.project.is_visible {
                            next_workspace_focus(app.project.focus, app.change_review.is_visible)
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
                                app.active_menu_index = Some(if idx == 0 {
                                    menu_titles.len() - 1
                                } else {
                                    idx - 1
                                });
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
                                app.dropdown_state.select(Some(if i == 0 {
                                    max_items - 1
                                } else {
                                    i - 1
                                }));
                            }
                            KeyCode::Down => {
                                let idx = app.active_menu_index.unwrap();
                                let max_items = get_menu_item_count(idx);
                                let i = app.dropdown_state.selected().unwrap_or(0);
                                app.dropdown_state.select(Some(if i >= max_items - 1 {
                                    0
                                } else {
                                    i + 1
                                }));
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
                                    app.chat_scroll_state
                                        .select(Some(app.chat_line_count.saturating_sub(1)));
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
                                KeyCode::Backspace => {
                                    app.input_buffer.pop();
                                }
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
                                        let (action_tx, action_rx) =
                                            mpsc::unbounded_channel::<bool>();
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
                                            })
                                            .await;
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
                                            app.chat_history.push(sys_msg(
                                                "Request aborted by user (Double Esc).".to_string(),
                                            ));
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
                Event::Mouse(mouse_event) => match mouse_event.kind {
                    MouseEventKind::ScrollUp if app.active_menu_index.is_none() => {
                        app.auto_scroll = false;
                        let i = app.chat_scroll_state.selected().unwrap_or(0);
                        app.chat_scroll_state.select(Some(i.saturating_sub(3)));
                    }
                    MouseEventKind::ScrollDown if app.active_menu_index.is_none() => {
                        let i = app.chat_scroll_state.selected().unwrap_or(0);
                        let new_i = i + 3;
                        if new_i >= app.chat_line_count.saturating_sub(1) {
                            app.chat_scroll_state
                                .select(Some(app.chat_line_count.saturating_sub(1)));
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
                            if !clicked_menu {
                                app.active_menu_index = None;
                            }
                        } else if app.active_menu_index.is_some() {
                            let d_area = app.dropdown_area;
                            if row > d_area.y
                                && row < d_area.y + d_area.height - 1
                                && col >= d_area.x
                                && col < d_area.x + d_area.width
                            {
                                let clicked_index = (row - d_area.y - 1) as usize;
                                let max_items = get_menu_item_count(app.active_menu_index.unwrap());

                                if clicked_index < max_items {
                                    app.dropdown_state.select(Some(clicked_index));
                                    if execute_menu_action(
                                        app,
                                        app.active_menu_index.unwrap(),
                                        clicked_index,
                                    ) {
                                        return Ok(());
                                    }
                                }
                            } else {
                                app.active_menu_index = None;
                            }
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }

        // --- CHECK FOR LLM RESPONSES ---
        while let Ok(response) = rx.try_recv() {
            if response.role == "system"
                && response
                    .content
                    .as_deref()
                    .unwrap_or("")
                    .starts_with(PERMISSION_REQUEST)
            {
                let cmd = response
                    .content
                    .as_ref()
                    .unwrap()
                    .trim_start_matches(PERMISSION_REQUEST)
                    .to_string();
                app.popup = Some(PopupType::CommandApproval { cmd });
            } else if response.role == "system"
                && response
                    .content
                    .as_deref()
                    .unwrap_or("")
                    .starts_with(SKILL_ACTIVATE)
            {
                let skill = response
                    .content
                    .as_ref()
                    .unwrap()
                    .trim_start_matches(SKILL_ACTIVATE)
                    .to_string();
                if !app.active_skills.contains(&skill) {
                    app.active_skills.push(skill);
                }
            } else if response.role == "system"
                && response
                    .content
                    .as_deref()
                    .unwrap_or("")
                    .starts_with(SKILL_DEACTIVATE)
            {
                let skill = response
                    .content
                    .as_ref()
                    .unwrap()
                    .trim_start_matches(SKILL_DEACTIVATE)
                    .to_string();
                app.active_skills.retain(|s| s != &skill);
            } else if response.role == "system"
                && is_done(response.content.as_deref().unwrap_or(""))
            {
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

#[cfg(test)]
mod rendering_tests {
    use super::*;

    fn syntax_style(red: u8) -> SynStyle {
        SynStyle {
            foreground: syntect::highlighting::Color {
                r: red,
                g: 20,
                b: 30,
                a: 255,
            },
            background: syntect::highlighting::Color {
                r: 0,
                g: 0,
                b: 0,
                a: 255,
            },
            font_style: syntect::highlighting::FontStyle::empty(),
        }
    }

    #[test]
    fn fenced_content_starts_on_a_clean_line_after_its_role() {
        assert_eq!(
            prefixed_content("Agent", "```rust\nfn main() {}\n```"),
            "Agent:\n```rust\nfn main() {}\n```"
        );
        assert_eq!(prefixed_content("Agent", "hello"), "Agent: hello");
    }

    #[test]
    fn highlighted_editor_spans_clip_without_losing_style_boundaries() {
        let spans = clipped_syntax_spans(
            vec![(syntax_style(10), "abcdef"), (syntax_style(200), "ghij")],
            4,
            4,
        );

        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].content.as_ref(), "ef");
        assert_eq!(spans[1].content.as_ref(), "gh");
        assert_eq!(spans[0].style.fg, Some(Color::Rgb(10, 20, 30)));
        assert_eq!(spans[1].style.fg, Some(Color::Rgb(200, 20, 30)));
    }

    #[test]
    fn tabs_expand_to_stable_code_columns_without_changing_editor_text() {
        assert_eq!(expand_tabs("\tlet\tx", 4), "    let x");
        assert_eq!(visual_column("\tlet", 2, 4), 5);
    }

    #[test]
    fn focus_cycle_uses_the_visible_review_instead_of_hidden_editor() {
        assert_eq!(
            next_workspace_focus(WorkspaceFocus::ProjectExplorer, true),
            WorkspaceFocus::Review
        );
        assert_eq!(
            next_workspace_focus(WorkspaceFocus::ProjectExplorer, false),
            WorkspaceFocus::Editor
        );
    }
}
