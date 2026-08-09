use clap::Parser;
use crossterm::{
    event::{DisableMouseCapture, EnableMouseCapture},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend, layout::Rect, widgets::ListState};
use std::io;
use syntect::highlighting::ThemeSet;
use syntect::parsing::SyntaxSet;
use tokio::sync::mpsc;

mod api;
use api::*;

mod skills;
use skills::*;

mod skill_installer;

mod policy;
use policy::*;

mod file_tools;
use file_tools::*;

mod project;
use project::*;

mod workspace_recovery;

mod change_review;

mod language_service;

mod app_paths;

mod tools;

mod agent;

mod state;
use state::*;

mod menu;

mod signals;

mod ui;
use ui::*;

#[derive(Parser, Debug)]
#[command(name = "foreman-cli")]
#[command(about = "An agentic CLI for coding and work", long_about = None)]
struct Args {
    #[arg(short, long)]
    task: Option<String>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut dropdown_state = ListState::default();
    dropdown_state.select(Some(0));

    let mut chat_history = vec![sys_msg(
        "Welcome to foreman-cli! Use Providers -> DeepSeek to load your key, then type a message!"
            .to_string(),
    )];
    if let Some(task) = args.task {
        chat_history.push(ChatMessage {
            role: "user".to_string(),
            content: Some(task),
            tool_calls: None,
            tool_call_id: None,
            name: None,
        });
    }

    let skills = load_skills();
    let (skill_tx, skill_rx) = mpsc::unbounded_channel();
    let mut project = ProjectWorkspace::open(std::env::current_dir()?).map_err(io::Error::other)?;
    if let Err(error) = workspace_recovery::load(&mut project) {
        project.status = error;
    }
    let language_service = language_service::LanguageService::start(&project.root);

    let mut app = App {
        chat_history,
        chat_scroll_state: ListState::default(),
        chat_line_count: 0,
        auto_scroll: true,
        is_dirty: false,
        popup: None,
        input_buffer: String::new(),
        project,
        change_review: change_review::ChangeReview::default(),
        language_service,
        completions: language_service::CompletionMenu::default(),
        diagnostics: std::collections::HashMap::new(),
        editor_search_query: String::new(),
        is_waiting_for_llm: false,
        active_menu_index: None,
        dropdown_state,
        menu_button_areas: Vec::new(),
        dropdown_area: Rect::default(),
        deepseek_key: None, // Will be loaded from menu
        active_search_query: None,
        search_match_lines: Vec::new(),
        current_search_index: 0,
        syntax_set: SyntaxSet::load_defaults_newlines(),
        theme_set: ThemeSet::load_defaults(),
        skills,
        skill_tx,
        skill_rx,
        pending_skill_install: None,
        llm_action_tx: None,
        active_skills: Vec::new(),
        shell_policy: ShellPolicy::Unrestricted,
        auto_approve_tools: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        file_tracker: std::sync::Arc::new(std::sync::Mutex::new(FileTracker::default())),
        llm_task_handle: None,
        last_escape_time: None,
        exit_requested: false,
    };

    let res = run_app(&mut terminal, &mut app).await;

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    if let Err(err) = res {
        println!("{:?}", err)
    }

    Ok(())
}
