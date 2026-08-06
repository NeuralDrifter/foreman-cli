use crate::api::*;
use crate::skills::*;
use crate::policy::*;
use crate::file_tools::*;
use crate::tools::get_tools;
use std::io;
use std::process::Command;
use tokio::sync::mpsc;

pub(crate) fn fetch_deepseek_key() -> io::Result<String> {
    let output = Command::new("powershell")
        .arg("-NoProfile")
        .arg("-Command")
        .arg("(Import-CliXml -Path \"$HOME\\.deepseek_key.xml\").GetNetworkCredential().Password")
        .output()?;
        
    let key = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if key.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "Key is empty or not found"));
    }
    Ok(key)
}

/// Sends the UI's `DONE` sentinel when dropped — that is, however the agent
/// turn ends: normal finish, early return, error path, or a new `break` someone
/// adds later.
///
/// The TUI clears `is_waiting_for_llm` only on `DONE`. A path that exits without
/// one leaves the input box locked while the title still reads "Thinking...",
/// so the app looks alive and busy while nothing is running and the user cannot
/// type. That is exactly what the turn-limit `break` did when it was first
/// added: it exited above both `DONE` sends and locked the session out.
///
/// Making it a drop guard means the sentinel is tied to the function returning
/// rather than to each author remembering, so the bug cannot come back.
struct DoneOnDrop(mpsc::UnboundedSender<ChatMessage>);

impl Drop for DoneOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(sys_msg("DONE".to_string()));
    }
}

// Background task to talk to DeepSeek
pub(crate) fn fetch_llm_response(
    history: Vec<ChatMessage>, 
    api_key: String, 
    tx: mpsc::UnboundedSender<ChatMessage>, 
    skills: Vec<Skill>, 
    mut action_rx: mpsc::UnboundedReceiver<bool>, 
    mut active_skills: Vec<String>, 
    shell_policy: ShellPolicy,
    file_tracker: std::sync::Arc<std::sync::Mutex<FileTracker>>,
    auto_approve_tools: std::sync::Arc<std::sync::atomic::AtomicBool>,
    // 0 for the interactive session, +1 for each dispatch hop.
    depth: u8
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    Box::pin(async move {
    // Named binding, not `let _ =`: this must live until the turn ends, because
    // dropping it is what unlocks the UI. See DoneOnDrop.
    let _done_guard = DoneOnDrop(tx.clone());

    let _ = tx.send(sys_msg("Sending request to DeepSeek...".to_string()));

    let client = reqwest::Client::new();
    
    let mut llm_history: Vec<ChatMessage> = history.into_iter().filter(|m| m.role != "system").collect();
    llm_history.insert(0, sys_msg(get_skills_system_prompt(&skills, &active_skills)));
    
    let mut current_history = llm_history;

    // Tool-call rounds taken so far. Without a ceiling a model that keeps asking
    // for tools bills forever; see the runaway-cost limits above.
    let mut turns_taken = 0usize;
    let turn_limit = max_turns(depth);

    loop {
        if turns_taken >= turn_limit {
            let _ = tx.send(sys_msg(format!(
                "STOPPED: reached the limit of {} tool-call rounds for this request. \
                 Nothing is running now and the input box is unlocked. Everything already \
                 written to disk or committed is kept — this stopped between rounds, not \
                 mid-write. To continue, just say so; if this was a planned campaign, its \
                 plan file records what is done and what is next.",
                turn_limit
            )));
            break;
        }
        turns_taken += 1;

        if let Some(sys) = current_history.first_mut() {
            if sys.role == "system" {
                *sys = sys_msg(get_skills_system_prompt(&skills, &active_skills));
            }
        }

        let req_body = ChatRequest {
            model: "deepseek-chat".to_string(),
            messages: current_history.clone(),
            tools: Some(get_tools(shell_policy, depth)),
        };

        let res = client
            .post("https://api.deepseek.com/chat/completions")
            .header("Authorization", format!("Bearer {}", api_key))
            .json(&req_body)
            .send()
            .await;

        match res {
            Ok(response) => {
                if response.status().is_success() {
                    if let Ok(json) = response.json::<ChatResponse>().await {
                        if let Some(choice) = json.choices.first() {
                            let msg = choice.message.clone();
                            let _ = tx.send(msg.clone());
                            current_history.push(msg.clone());
                            
                            // Check for Tool Calls
                            if let Some(tool_calls) = &msg.tool_calls {
                                for call in tool_calls {
                                    let mut tool_output = String::new();
                                    
                                    if call.function.name == "read_file" {
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
                                                match std::fs::read_to_string(path) {
                                                    Ok(content) => {
                                                        let start_line = args.get("start_line").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                                                        let end_line = args.get("end_line").and_then(|v| v.as_u64()).unwrap_or(usize::MAX as u64) as usize;
                                                        
                                                        let lines: Vec<&str> = content.lines().collect();
                                                        let total_lines = lines.len();
                                                        let start_idx = start_line.saturating_sub(1).min(total_lines);
                                                        let end_idx = end_line.min(total_lines);
                                                        
                                                        let mut chunk_output = String::new();
                                                        if start_idx < end_idx {
                                                            for (i, line) in lines[start_idx..end_idx].iter().enumerate() {
                                                                chunk_output.push_str(&format!("{}: {}\n", start_idx + i + 1, line));
                                                            }
                                                        }
                                                        
                                                        tool_output = format!("File: {} ({} lines total)\nShowing lines {} to {}:\n{}", path, total_lines, start_idx + 1, end_idx, chunk_output);

                                                        // Only count lines that actually reached the model. Output over
                                                        // the limit is truncated below, so claiming those lines were
                                                        // read would let a whole-file write proceed on a partial view.
                                                        if tool_output.len() <= TOOL_OUTPUT_LIMIT && start_idx < end_idx {
                                                            if let Ok(mut guard) = file_tracker.lock() {
                                                                guard.note_read(path, &content, start_idx + 1, end_idx);
                                                            }
                                                        } else if tool_output.len() > TOOL_OUTPUT_LIMIT {
                                                            tool_output.push_str(
                                                                "\n[NOTE: this output exceeds the size limit and was cut short, so these lines do NOT \
                                                                 count as read. Re-read in smaller ranges using start_line and end_line.]",
                                                            );
                                                        }
                                                    }
                                                    Err(e) => tool_output = format!("Error: {}", e)
                                                }
                                            }
                                        }
                                    } else if tool_mutates_filesystem(&call.function.name) {
                                        // Pure std::fs operations, but they change the user's files,
                                        // so they go through the same approval gate as the shell.
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            let summary = match call.function.name.as_str() {
                                                "write_file" => format!(
                                                    "write_file: {} ({} bytes, WHOLE FILE)",
                                                    args.get("path").and_then(|v| v.as_str()).unwrap_or("?"),
                                                    args.get("content").and_then(|v| v.as_str()).map(|c| c.len()).unwrap_or(0)
                                                ),
                                                // A batch must not be summarised as one edit: the user is
                                                // approving every change in it, so the count is the point.
                                                "edit_file" => {
                                                    let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("?");
                                                    match parse_edits(&args) {
                                                        Ok(edits) if edits.len() == 1 => format!(
                                                            "edit_file: {} (replace {} bytes with {} bytes)",
                                                            path, edits[0].0.len(), edits[0].1.len()
                                                        ),
                                                        Ok(edits) => {
                                                            let old: usize = edits.iter().map(|(o, _)| o.len()).sum();
                                                            let new: usize = edits.iter().map(|(_, n)| n.len()).sum();
                                                            format!(
                                                                "edit_file: {} ({} edits, replace {} bytes with {} bytes)",
                                                                path, edits.len(), old, new
                                                            )
                                                        }
                                                        Err(e) => format!("edit_file: {} (malformed: {})", path, e),
                                                    }
                                                }
                                                "copy_lines" => format!(
                                                    "copy_lines: {} lines {}-{} -> {}",
                                                    args.get("source").and_then(|v| v.as_str()).unwrap_or("?"),
                                                    args.get("start_line").and_then(|v| v.as_u64()).unwrap_or(0),
                                                    args.get("end_line").and_then(|v| v.as_u64()).unwrap_or(0),
                                                    args.get("dest").and_then(|v| v.as_str()).unwrap_or("?")
                                                ),
                                                "delete_lines" => format!(
                                                    "delete_lines: {} lines {}-{}",
                                                    args.get("path").and_then(|v| v.as_str()).unwrap_or("?"),
                                                    args.get("start_line").and_then(|v| v.as_u64()).unwrap_or(0),
                                                    args.get("end_line").and_then(|v| v.as_u64()).unwrap_or(0)
                                                ),
                                                "move_path" => format!(
                                                    "move_path: {} -> {}",
                                                    args.get("from").and_then(|v| v.as_str()).unwrap_or("?"),
                                                    args.get("to").and_then(|v| v.as_str()).unwrap_or("?")
                                                ),
                                                _ => format!(
                                                    "create_directory: {}",
                                                    args.get("path").and_then(|v| v.as_str()).unwrap_or("?")
                                                ),
                                            };
                                            // ACCEPTED RISK, deliberate — do not "fix" without asking.
                                            // A dispatched agent (auto_approve_tools = true) approves its
                                            // own writes, so it can change the working tree with no human
                                            // review. That is real, and it is the one escalation left after
                                            // the shell was withdrawn.
                                            //
                                            // It stands because the alternative does not work: dispatched
                                            // agents are handed a throwaway approval channel whose sender is
                                            // never used, so setting this false would make them await a
                                            // prompt that can never arrive and hang the session. Making it
                                            // work means routing approval requests from background agents to
                                            // the UI and back, and deciding what the UX is when several
                                            // agents block at once — a feature, not a flag flip.
                                            //
                                            // Mitigations already in place: the file tracker's read-before-
                                            // write and truncation guards still apply to agents, writes are
                                            // backed up, and git is the backstop. Prefer dispatching agents
                                            // for read-and-report work.
                                            if auto_approve_tools.load(std::sync::atomic::Ordering::SeqCst) {
                                                let _ = tx.send(sys_msg(format!("AUTO_APPROVED: {}", summary)));
                                                tool_output = match call.function.name.as_str() {
                                                    "write_file" => tool_write_file(&args, &file_tracker),
                                                    "edit_file" => tool_edit_file(&args, &file_tracker),
                                                    "copy_lines" => tool_copy_lines(&args, &file_tracker),
                                                    "delete_lines" => tool_delete_lines(&args, &file_tracker),
                                                    "move_path" => tool_move_path(&args),
                                                    _ => tool_create_directory(&args),
                                                };
                                            } else {
                                                let _ = tx.send(sys_msg(format!("PERMISSION_REQUEST: {}", summary)));

                                                if let Some(approved) = action_rx.recv().await {
                                                    if approved {
                                                        tool_output = match call.function.name.as_str() {
                                                            "write_file" => tool_write_file(&args, &file_tracker),
                                                            "edit_file" => tool_edit_file(&args, &file_tracker),
                                                            "copy_lines" => tool_copy_lines(&args, &file_tracker),
                                                            "delete_lines" => tool_delete_lines(&args, &file_tracker),
                                                            "move_path" => tool_move_path(&args),
                                                            _ => tool_create_directory(&args),
                                                        };
                                                    } else {
                                                        tool_output = "Denied by user.".to_string();
                                                    }
                                                } else {
                                                    tool_output = "Aborted.".to_string();
                                                }
                                            }
                                        }
                                    } else if call.function.name == "list_files" {
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            tool_output = tool_list_files(&args);
                                        }
                                    } else if call.function.name == "search_files" {
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            tool_output = tool_search_files(&args);
                                        }
                                    } else if call.function.name == "run_command" {
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
                                                // No-Shell does not offer this tool, but a model working
                                                // from history recorded before the switch may still call it.
                                                // Refuse here as well so the guarantee does not depend on the
                                                // model having noticed the tool list changed.
                                                let blocked_reason = if shell_policy == ShellPolicy::NoShell {
                                                    Some(
                                                        "BLOCKED: No-Shell mode is active. The run_command tool has been \
                                                         withdrawn, so no command can be run at all. \
                                                         Use read_file, list_files, search_files, write_file, move_path and create_directory, \
                                                         or ask the user to turn the shell back on if you genuinely need one."
                                                            .to_string(),
                                                    )
                                                } else {
                                                    None
                                                };

                                                if let Some(reason) = blocked_reason {
                                                    let _ = tx.send(sys_msg(format!("BLOCKED: {}", cmd)));
                                                    tool_output = reason;
                                                } else {
                                                    if auto_approve_tools.load(std::sync::atomic::Ordering::SeqCst) {
                                                        let _ = tx.send(sys_msg(format!("AUTO_APPROVED: {}", cmd)));
                                                        if let Ok(output) = Command::new("powershell").arg("-Command").arg(cmd).output() {
                                                            tool_output = String::from_utf8_lossy(&output.stdout).to_string();
                                                            tool_output.push_str(&String::from_utf8_lossy(&output.stderr));
                                                        } else {
                                                            tool_output = "Failed to run command".to_string();
                                                        }
                                                    } else {
                                                        let _ = tx.send(sys_msg(format!("PERMISSION_REQUEST: {}", cmd)));
                                                        
                                                        if let Some(approved) = action_rx.recv().await {
                                                            if approved {
                                                                if let Ok(output) = Command::new("powershell").arg("-Command").arg(cmd).output() {
                                                                    tool_output = String::from_utf8_lossy(&output.stdout).to_string();
                                                                    tool_output.push_str(&String::from_utf8_lossy(&output.stderr));
                                                                } else {
                                                                    tool_output = "Failed to run command".to_string();
                                                                }
                                                            } else {
                                                                tool_output = "Command execution denied by user.".to_string();
                                                            }
                                                        } else {
                                                            tool_output = "Command execution aborted.".to_string();
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    } else if call.function.name == "activate_skill" {
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            if let Some(name) = args.get("skill_name").and_then(|v| v.as_str()) {
                                                match resolve_skill_name(&skills, name) {
                                                    Some(resolved) => {
                                                        if !active_skills.contains(&resolved) {
                                                            active_skills.push(resolved.clone());
                                                        }
                                                        let _ = tx.send(sys_msg(format!("SKILL_ACTIVATE: {}", resolved)));
                                                        tool_output = format!("Skill '{}' is now ACTIVE and fully loaded in context. Your system prompt has been dynamically updated.", resolved);
                                                    }
                                                    None => {
                                                        tool_output = format!(
                                                            "ERROR: no skill named '{}' is installed. NOTHING was activated and you do NOT have its instructions. Installed skills: [{}]. Call activate_skill again using an exact name from that list.",
                                                            name,
                                                            installed_skill_names(&skills)
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    } else if call.function.name == "deactivate_skill" {
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            if let Some(name) = args.get("skill_name").and_then(|v| v.as_str()) {
                                                let resolved = resolve_skill_name(&skills, name)
                                                    .unwrap_or_else(|| name.to_string());
                                                active_skills.retain(|s| s != &resolved);
                                                let _ = tx.send(sys_msg(format!("SKILL_DEACTIVATE: {}", resolved)));
                                                tool_output = format!("Skill '{}' is now DEACTIVATED and removed from context.", resolved);
                                            }
                                        }
                                    } else if call.function.name == "dispatch_agents" {
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            if let Some(tasks) = args.get("tasks").and_then(|v| v.as_array()) {
                                                let mut futures = Vec::new();

                                                // Fan-out ceiling. Extra tasks are refused and reported
                                                // rather than queued, so the model can re-dispatch them
                                                // deliberately instead of the cost arriving silently.
                                                let requested = tasks.len();
                                                let accepted = requested.min(MAX_AGENTS_PER_DISPATCH);
                                                let refused_note = if requested > accepted {
                                                    format!(
                                                        "\nNOTE: {} tasks were requested but only the first {} were run \
                                                         ({} is the per-call limit). The remaining {} were NOT started — \
                                                         dispatch them in another call if they are still needed.\n\n",
                                                        requested, accepted, MAX_AGENTS_PER_DISPATCH, requested - accepted
                                                    )
                                                } else {
                                                    String::new()
                                                };
                                                let _ = tx.send(sys_msg(format!("Spawning {} background agents...", accepted)));

                                                for task in tasks.iter().take(accepted) {
                                                    if let Some(task_str) = task.as_str() {
                                                        let prompt = task_str.to_string();
                                                        let key = api_key.clone();
                                                        let skills_clone = skills.clone();
                                                        let active_skills_clone = active_skills.clone();
                                                        let shell = dispatched_agent_policy(shell_policy);
                                                        let ft = file_tracker.clone();
                                                        let child_depth = depth.saturating_add(1);

                                                        futures.push(tokio::spawn(async move {
                                                            let (dummy_tx, mut dummy_rx) = mpsc::unbounded_channel();
                                                            let (_dummy_action_tx, dummy_action_rx) = mpsc::unbounded_channel();
                                                            
                                                            let history = vec![ChatMessage {
                                                                role: "user".to_string(),
                                                                content: Some(prompt.clone()),
                                                                tool_calls: None,
                                                                tool_call_id: None,
                                                                name: None,
                                                            }];
                                                            
                                                            // auto_approve_tools = true: nothing here can
                                                            // prompt a human. That is exactly why `shell`
                                                            // above is NoShell — see dispatched_agent_policy.
                                                            let agent = tokio::spawn(async move {
                                                                fetch_llm_response(history, key, dummy_tx, skills_clone, dummy_action_rx, active_skills_clone, shell, ft, std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)), child_depth).await;
                                                            });

                                                            let collect = async {
                                                                let mut result = String::new();
                                                                while let Some(msg) = dummy_rx.recv().await {
                                                                    if msg.role == "system" && msg.content == Some("DONE".to_string()) {
                                                                        break;
                                                                    }
                                                                    if msg.role == "assistant" {
                                                                        if let Some(content) = msg.content {
                                                                            result = content;
                                                                        }
                                                                    }
                                                                }
                                                                result
                                                            };

                                                            // An agent that never finishes must not hold the
                                                            // session open forever. Abort it and report what
                                                            // it produced before the cut-off.
                                                            let result = match tokio::time::timeout(AGENT_TIMEOUT, collect).await {
                                                                Ok(r) => r,
                                                                Err(_) => {
                                                                    agent.abort();
                                                                    format!(
                                                                        "[TIMED OUT after {}s — this agent was stopped and its work may be incomplete]",
                                                                        AGENT_TIMEOUT.as_secs()
                                                                    )
                                                                }
                                                            };
                                                            (prompt, result)
                                                        }));
                                                    }
                                                }
                                                
                                                let results = futures::future::join_all(futures).await;
                                                let mut combined_output = refused_note;
                                                for (i, res) in results.into_iter().enumerate() {
                                                    match res {
                                                        Ok((task, out)) => combined_output.push_str(&format!("Agent {} (Task: '{}')\nOutput:\n{}\n\n", i + 1, task, out)),
                                                        Err(e) => combined_output.push_str(&format!("Agent {} failed to spawn: {}\n\n", i + 1, e)),
                                                    }
                                                }
                                                tool_output = combined_output;
                                            }
                                        }
                                    } else {
                                        tool_output = "Unknown tool".to_string();
                                    }
                                    
                                    // Truncate huge outputs to save context window. The note says how to
                                    // get less output rather than just that there was too much, because
                                    // the alternative a model reaches for on its own — piping through
                                    // `Select-Object -First N` — hides the tail of a compiler's error
                                    // list and turns one fix-up pass into many.
                                    if tool_output.len() > TOOL_OUTPUT_LIMIT {
                                        tool_output.truncate(TOOL_OUTPUT_LIMIT);
                                        tool_output.push_str(
                                            "\n...[TRUNCATED at the output limit. Do not re-run this piped through \
                                             Select-Object/head/tail — that hides whatever came last. Instead ask for \
                                             less: read_file with start_line/end_line, search_files with an array of \
                                             patterns, or a compact tool format such as `cargo build --message-format=short`.]",
                                        );
                                    }

                                    let tool_msg = ChatMessage {
                                        role: "tool".to_string(),
                                        content: Some(tool_output),
                                        tool_calls: None,
                                        tool_call_id: Some(call.id.clone()),
                                        name: Some(call.function.name.clone()),
                                    };
                                    
                                    let _ = tx.send(tool_msg.clone());
                                    current_history.push(tool_msg);
                                }
                                // Continue the loop to send the tool results back!
                                continue;
                            }
                            // Normal response finish. DONE is sent by the drop guard.
                            return;
                        }
                    }
                    let _ = tx.send(sys_msg("Error parsing JSON response".to_string()));
                } else {
                    let status = response.status();
                    let text = response.text().await.unwrap_or_default();
                    let _ = tx.send(sys_msg(format!("API Error: {} - {}", status, text)));
                }
            }
            Err(e) => {
                let _ = tx.send(sys_msg(format!("Network Request Failed: {}", e)));
            }
        }
        
        // If we hit an error or finish without tools, break the loop.
        // DONE is sent by the drop guard.
        break;
    }
    })
}
