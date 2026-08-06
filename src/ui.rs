use crate::state::*;
use crate::menu::*;
use crate::agent::fetch_llm_response;
use crate::skills::{parse_skill, sys_msg};
use crate::policy::ShellPolicy;
use crate::api::ChatMessage;
use crossterm::event::{self, Event, KeyCode, KeyModifiers, MouseEventKind};
use ratatui::{
    backend::Backend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph},
    text::{Line, Span},
    Terminal,
};
use std::io;
use syntect::easy::HighlightLines;
use syntect::highlighting::{ThemeSet, Style as SynStyle};
use syntect::parsing::SyntaxSet;
use tokio::sync::mpsc;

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
            let mut x_offset = screen_chunks[0].x;
            let mut button_areas = Vec::new();
            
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

            // --- 2. Main Chat Area & Input Box ---
            let chat_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(0), Constraint::Length(3)])
                .split(screen_chunks[1]);

            let chat_inner_width = chat_chunks[0].width.saturating_sub(2);
            let mut messages: Vec<ListItem> = Vec::new();
            
            let mut search_matches = Vec::new();
            let query = app.active_search_query.clone().unwrap_or_default().to_lowercase();
            let is_searching = !query.is_empty();
            
            for m in &app.chat_history {
                let mut display_text = String::new();
                let style;
                
                if m.role == "user" {
                    style = Style::default().fg(Color::Yellow);
                    display_text = format!("User: {}", m.content.as_deref().unwrap_or(""));
                } else if m.role == "assistant" {
                    style = Style::default().fg(Color::Green);
                    if let Some(content) = &m.content {
                        display_text = format!("Agent: {}", content);
                    } else if let Some(calls) = &m.tool_calls {
                        let names: Vec<String> = calls.iter().map(|c| c.function.name.clone()).collect();
                        display_text = format!("Agent is executing tools: {}", names.join(", "));
                    }
                } else if m.role == "tool" {
                    style = Style::default().fg(Color::DarkGray);
                    display_text = format!(">> Tool Output [{}]:\n{}", m.name.as_deref().unwrap_or("unknown"), m.content.as_deref().unwrap_or(""));
                } else {
                    style = Style::default().fg(Color::DarkGray);
                    display_text = format!("System: {}", m.content.as_deref().unwrap_or(""));
                }
                
                let theme = &app.theme_set.themes["base16-ocean.dark"];
                let mut in_code_block = false;
                let mut current_language = "".to_string();
                
                // Wrap text lines
                for line in display_text.lines() {
                    let mut is_code_fence = false;
                    if line.trim().starts_with("```") {
                        in_code_block = !in_code_block;
                        is_code_fence = true;
                        if in_code_block {
                            current_language = line.trim().trim_start_matches("```").trim().to_string();
                        } else {
                            current_language = "".to_string();
                        }
                    }

                    if is_searching && line.to_lowercase().contains(&query) {
                        let wrapped = textwrap::wrap(line, chat_inner_width as usize);
                        for w in wrapped {
                            messages.push(ListItem::new(w.into_owned()).style(Style::default().bg(Color::Yellow).fg(Color::Black).add_modifier(Modifier::BOLD)));
                            search_matches.push(messages.len() - 1);
                        }
                    } else if in_code_block && !is_code_fence {
                        let syntax = app.syntax_set.find_syntax_by_token(&current_language)
                            .unwrap_or_else(|| app.syntax_set.find_syntax_plain_text());
                        
                        let mut h = HighlightLines::new(syntax, theme);
                        let ranges: Vec<(SynStyle, &str)> = h.highlight_line(line, &app.syntax_set).unwrap_or_default();
                        
                        let mut current_wrapped_line: Vec<Span> = Vec::new();
                        let mut current_len = 0;
                        let bg = Color::Rgb(30, 30, 40); 
                        
                        for (s_style, text) in ranges {
                            let fg = Color::Rgb(s_style.foreground.r, s_style.foreground.g, s_style.foreground.b);
                            let mut remaining_text = text;
                            
                            while !remaining_text.is_empty() {
                                let space_left = (chat_inner_width as usize).saturating_sub(current_len);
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
                            if current_len < chat_inner_width as usize {
                                current_wrapped_line.push(Span::styled(" ".repeat(chat_inner_width as usize - current_len), Style::default().bg(bg)));
                            }
                            messages.push(ListItem::new(Line::from(current_wrapped_line)));
                        } else if line.is_empty() {
                            messages.push(ListItem::new(Line::from(vec![Span::styled(" ".repeat(chat_inner_width as usize), Style::default().bg(bg))])));
                        }
                    } else if is_code_fence {
                        let bg = Color::Rgb(30, 30, 40);
                        let mut fence_spans = vec![Span::styled(line.to_string(), Style::default().fg(Color::DarkGray).bg(bg))];
                        let chars = line.chars().count();
                        if chars < chat_inner_width as usize {
                            fence_spans.push(Span::styled(" ".repeat(chat_inner_width as usize - chars), Style::default().bg(bg)));
                        }
                        messages.push(ListItem::new(Line::from(fence_spans)));
                    } else {
                        let wrapped_lines = textwrap::wrap(line, chat_inner_width as usize);
                        for w_line in wrapped_lines {
                            messages.push(ListItem::new(Line::from(vec![Span::styled(w_line.into_owned(), style)])));
                        }
                    }
                }
            }
            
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
                } else if let Some(selected) = app.chat_scroll_state.selected() {
                    if selected >= messages.len() && !messages.is_empty() {
                        app.chat_scroll_state.select(Some(messages.len() - 1));
                    }
                }
            }
            
            let chat_list = List::new(messages)
                .block(Block::default().title(" Chat Output ").borders(Borders::ALL));
            
            f.render_stateful_widget(chat_list, chat_chunks[0], &mut app.chat_scroll_state);

            let input_title = if app.is_waiting_for_llm { " Input (Thinking...) " } else { " Input " };
            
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
            } else {
                // Calculate how much horizontal space we have for text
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
                let input_border_color = if app.active_menu_index.is_none() { Color::Blue } else { Color::DarkGray };
                let input_box = Paragraph::new(input_text)
                    .block(Block::default().title(input_title).borders(Borders::ALL).style(Style::default().fg(input_border_color)))
                    .style(Style::default().fg(Color::White));
                
                f.render_widget(input_box, chat_chunks[1]);
                
                if app.active_menu_index.is_none() && !app.is_waiting_for_llm {
                    // The cursor x starts at chunk.x (0), +1 for border, +2 for "> ", so +3 total offset
                    f.set_cursor_position((
                        chat_chunks[1].x + 3 + display_text.chars().count() as u16,
                        chat_chunks[1].y + 1,
                    ));
                }
            }

            // --- 3. Dropdown Popups ---
            if let Some(menu_idx) = app.active_menu_index {
                let items = match menu_idx {
                    0 => vec!["New", "Import", "Export", "Quit"],
                    1 => vec!["Undo", "Redo", "Cut", "Copy", "Paste"],
                    2 => vec!["DeepSeek", "OpenAI", "Anthropic", "Local"],
                    3 => vec![
                        "Terminal",
                        "File Explorer",
                        "Git",
                        if app.shell_policy == ShellPolicy::Unrestricted { "[*] Shell: On (unrestricted)" } else { "[ ] Shell: On (unrestricted)" },
                        if app.shell_policy == ShellPolicy::NoShell { "[*] Shell: Off (no commands)" } else { "[ ] Shell: Off (no commands)" },
                        if app.auto_approve_tools.load(std::sync::atomic::Ordering::SeqCst) { "[*] Bypass Permissions (Autonomous)" } else { "[ ] Bypass Permissions" },
                    ],
                    4 => vec!["Find in Chat...", "Find File..."],
                    5 => vec!["View Installed Skills...", "Install from URL..."],
                    6 => vec!["About", "Documentation"],
                    _ => vec![],
                };

                let list_items: Vec<ListItem> = items.iter().map(|s| ListItem::new(*s)).collect();
                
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

            // --- 4. Popups ---
            if let Some(popup) = &mut app.popup {
                let area = centered_rect(60, 30, size);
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
                        let content = format!("\nPaste Raw URL below and hit [Enter]:\n\n> {}\n\n[Esc] to Cancel", url);
                        let p = Paragraph::new(content).block(block).alignment(ratatui::layout::Alignment::Center);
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
                        return Ok(());
                    }

                    if let Some(popup) = &mut app.popup {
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
                                        if let Some(i) = list_state.selected() {
                                            if let Some(entry) = entries.get(i).cloned() {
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
                                                    app.popup = None; // Close popup first
                                                    
                                                    if is_exp {
                                                        export_history(app, Some(path_to_use));
                                                    } else {
                                                        import_history(app, Some(path_to_use));
                                                    }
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
                                            let fetch_url = url.clone();
                                            let tx = app.skill_tx.clone();
                                            tokio::spawn(async move {
                                                if let Ok(res) = reqwest::get(&fetch_url).await {
                                                    if let Ok(text) = res.text().await {
                                                        let skill = parse_skill(&text, &std::path::PathBuf::new());
                                                        let safe_name = skill.name.replace(" ", "-").to_lowercase();
                                                        let dir = dirs::home_dir().unwrap().join(".fugue").join("skills").join(&safe_name);
                                                        let _ = std::fs::create_dir_all(&dir);
                                                        let path = dir.join("SKILL.md");
                                                        let _ = std::fs::write(&path, &text);
                                                        
                                                        let mut final_skill = skill.clone();
                                                        final_skill.dir_path = dir;
                                                        let _ = tx.send(final_skill);
                                                    }
                                                }
                                            });
                                            app.popup = Some(PopupType::Message("Downloading skill...".to_string()));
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
                        }
                        continue; // Skip all other key handling if popup is open
                    }

                    if app.active_search_query.is_some() {
                        match key.code {
                            KeyCode::Esc => {
                                app.active_search_query = None;
                                app.auto_scroll = true;
                            }
                            KeyCode::Char('n') => {
                                if !app.search_match_lines.is_empty() {
                                    app.current_search_index = (app.current_search_index + 1) % app.search_match_lines.len();
                                }
                            }
                            KeyCode::Char('p') => {
                                if !app.search_match_lines.is_empty() {
                                    if app.current_search_index == 0 {
                                        app.current_search_index = app.search_match_lines.len() - 1;
                                    } else {
                                        app.current_search_index -= 1;
                                    }
                                }
                            }
                            _ => {}
                        }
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
                                if let Some(item_idx) = app.dropdown_state.selected() {
                                    if execute_menu_action(app, menu_idx, item_idx) {
                                        return Ok(());
                                    }
                                }
                            }
                            _ => {}
                        }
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
                                KeyCode::Enter => {
                                    if !app.input_buffer.is_empty() {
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
                                                fetch_llm_response(history_clone, key_clone, tx_clone, skills_clone, action_rx, active_skills_clone, shell, ft, auto_approve, 0).await;
                                            });
                                            app.llm_task_handle = Some(handle);
                                        } else {
                                            app.chat_history.push(sys_msg("Please load a provider key first (Providers -> DeepSeek)".to_string()));
                                        }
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
                        MouseEventKind::ScrollUp => {
                            if app.active_menu_index.is_none() {
                                app.auto_scroll = false;
                                let i = app.chat_scroll_state.selected().unwrap_or(0);
                                app.chat_scroll_state.select(Some(i.saturating_sub(3)));
                            }
                        }
                        MouseEventKind::ScrollDown => {
                            if app.active_menu_index.is_none() {
                                let i = app.chat_scroll_state.selected().unwrap_or(0);
                                let new_i = i + 3;
                                if new_i >= app.chat_line_count.saturating_sub(1) {
                                    app.chat_scroll_state.select(Some(app.chat_line_count.saturating_sub(1)));
                                    app.auto_scroll = true;
                                } else {
                                    app.chat_scroll_state.select(Some(new_i));
                                }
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
            if response.role == "system" && response.content.as_deref().unwrap_or("").starts_with("PERMISSION_REQUEST: ") {
                let cmd = response.content.as_ref().unwrap().trim_start_matches("PERMISSION_REQUEST: ").to_string();
                app.popup = Some(PopupType::CommandApproval { cmd });
            } else if response.role == "system" && response.content.as_deref().unwrap_or("").starts_with("SKILL_ACTIVATE: ") {
                let skill = response.content.as_ref().unwrap().trim_start_matches("SKILL_ACTIVATE: ").to_string();
                if !app.active_skills.contains(&skill) { app.active_skills.push(skill); }
            } else if response.role == "system" && response.content.as_deref().unwrap_or("").starts_with("SKILL_DEACTIVATE: ") {
                let skill = response.content.as_ref().unwrap().trim_start_matches("SKILL_DEACTIVATE: ").to_string();
                app.active_skills.retain(|s| s != &skill);
            } else if response.role == "system" && response.content == Some("DONE".to_string()) {
                app.is_waiting_for_llm = false; // Unblock the input box!
            } else {
                app.chat_history.push(response);
                app.is_dirty = true;
            }
        }
        
        while let Ok(new_skill) = app.skill_rx.try_recv() {
            app.chat_history.push(sys_msg(format!("Skill '{}' installed successfully!", new_skill.name)));
            app.skills.push(new_skill);
            app.is_dirty = true;
            
            if let Some(PopupType::Message(msg)) = &app.popup {
                if msg == "Downloading skill..." {
                    app.popup = None;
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
