use crate::api::*;
use crate::file_tools::*;
use crate::policy::*;
use crate::signals::*;
use crate::skills::*;
use crate::tools::get_tools;
use futures::StreamExt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;

const API_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const API_REQUEST_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_API_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) fn fetch_deepseek_key() -> io::Result<String> {
    let output = Command::new("powershell")
        .arg("-NoProfile")
        .arg("-Command")
        .arg("(Import-CliXml -Path \"$HOME\\.deepseek_key.xml\").GetNetworkCredential().Password")
        .output()?;

    let key = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if key.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Key is empty or not found",
        ));
    }
    Ok(key)
}

/// Sends the UI's `Finished` event when dropped — that is, however the agent
/// turn ends: normal finish, early return, error path, or a new `break` someone
/// adds later.
///
/// The TUI clears `is_waiting_for_llm` only on `Finished`. A path that exits without
/// one leaves the input box locked while the title still reads "Thinking...",
/// so the app looks alive and busy while nothing is running and the user cannot
/// type. That is exactly what the turn-limit `break` did when it was first
/// added: it exited above both completion sends and locked the session out.
///
/// Making it a drop guard means completion is tied to the function returning
/// rather than to each author remembering, so the bug cannot come back.
struct DoneOnDrop(mpsc::UnboundedSender<AgentEvent>);

impl Drop for DoneOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(AgentEvent::Finished);
    }
}

async fn read_process_output(mut stream: impl tokio::io::AsyncRead + Unpin) -> (Vec<u8>, bool) {
    let mut captured = Vec::new();
    let mut truncated = false;
    let mut buffer = [0u8; 8 * 1024];
    loop {
        let count = match stream.read(&mut buffer).await {
            Ok(0) => break,
            Ok(count) => count,
            Err(_) => break,
        };
        let remaining = TOOL_OUTPUT_LIMIT.saturating_sub(captured.len());
        let keep = count.min(remaining);
        captured.extend_from_slice(&buffer[..keep]);
        truncated |= keep < count;
    }
    (captured, truncated)
}

async fn read_response_bounded(
    response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(format!("response exceeded the {limit}-byte limit"));
    }

    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| format!("failed while reading response: {error}"))?;
        let new_len = body
            .len()
            .checked_add(chunk.len())
            .ok_or_else(|| "response size overflowed".to_string())?;
        if new_len > limit {
            return Err(format!("response exceeded the {limit}-byte limit"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Run a command in a fresh, non-interactive PowerShell process rooted at the
/// opened project. Output and runtime are bounded, and dropping this future
/// kills the PowerShell child.
async fn execute_command(cmd: &str, workspace_root: &Path) -> String {
    let mut child = match tokio::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", cmd])
        .current_dir(workspace_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return format!("Failed to start PowerShell: {error}"),
    };
    let stdout = child.stdout.take().expect("piped stdout must be available");
    let stderr = child.stderr.take().expect("piped stderr must be available");
    let completion = async {
        let (stdout, stderr, status) = tokio::join!(
            read_process_output(stdout),
            read_process_output(stderr),
            child.wait()
        );
        (stdout, stderr, status)
    };
    match tokio::time::timeout(COMMAND_TIMEOUT, completion).await {
        Ok(((stdout, out_cut), (stderr, err_cut), Ok(status))) => {
            let mut output = String::from_utf8_lossy(&stdout).into_owned();
            output.push_str(&String::from_utf8_lossy(&stderr));
            if out_cut || err_cut {
                output.push_str("\n...[command output was truncated while the process continued draining safely]");
            }
            if !status.success() {
                output.push_str(&format!("\n[PowerShell exited with {status}]"));
            }
            output
        }
        Ok((_, _, Err(error))) => format!("Failed to wait for PowerShell: {error}"),
        Err(_) => format!(
            "Command stopped after the {}-second runtime limit.",
            COMMAND_TIMEOUT.as_secs()
        ),
    }
}

/// Run a `run_command` tool call through the approval gate and return its output.
///
/// The No-Shell branch is a backstop, not the primary defence: No-Shell does not
/// offer this tool at all, but a model working from history recorded before the
/// switch may still call it, so we refuse here too rather than depend on the
/// model noticing the tool list changed.
async fn run_command_tool(
    cmd: &str,
    workspace_root: &Path,
    shell_policy: ShellPolicy,
    auto_approve_tools: &std::sync::atomic::AtomicBool,
    action_rx: &mut mpsc::UnboundedReceiver<bool>,
    tx: &mpsc::UnboundedSender<AgentEvent>,
) -> String {
    if shell_policy == ShellPolicy::NoShell {
        let _ = tx.send(AgentEvent::message(sys_msg(format!(
            "BLOCKED: run_command: {cmd}"
        ))));
        return "BLOCKED: No-Shell mode is active. The run_command tool has been \
                withdrawn, so no command can be run at all. \
                Use read_file, list_files, search_files, write_file, move_path and create_directory, \
                or ask the user to turn the shell back on if you genuinely need one."
            .to_string();
    }
    if auto_approve_tools.load(std::sync::atomic::Ordering::SeqCst) {
        let _ = tx.send(AgentEvent::message(sys_msg(format!(
            "AUTO-APPROVED: run_command: {cmd}"
        ))));
        execute_command(cmd, workspace_root).await
    } else {
        let _ = tx.send(AgentEvent::PermissionRequested(cmd.to_string()));
        if let Some(approved) = action_rx.recv().await {
            if approved {
                execute_command(cmd, workspace_root).await
            } else {
                "Command execution denied by user.".to_string()
            }
        } else {
            "Command execution aborted.".to_string()
        }
    }
}

/// Activate a skill by (near-)name, mutating `active_skills` and notifying the
/// UI through `tx`. Returns the tool output.
fn activate_skill_tool(
    name: &str,
    skills: &[Skill],
    active_skills: &mut Vec<String>,
    tx: &mpsc::UnboundedSender<AgentEvent>,
) -> String {
    match resolve_skill_name(skills, name) {
        Some(resolved) => {
            if !active_skills.contains(&resolved) {
                active_skills.push(resolved.clone());
            }
            let _ = tx.send(AgentEvent::SkillActivated(resolved.clone()));
            format!(
                "Skill '{}' is now ACTIVE and fully loaded in context. Your system prompt has been dynamically updated.",
                resolved
            )
        }
        None => format!(
            "ERROR: no skill named '{}' is installed. NOTHING was activated and you do NOT have its instructions. Installed skills: [{}]. Call activate_skill again using an exact name from that list.",
            name,
            installed_skill_names(skills)
        ),
    }
}

/// Deactivate a skill, mutating `active_skills` and notifying the UI. Returns
/// the tool output.
fn deactivate_skill_tool(
    name: &str,
    skills: &[Skill],
    active_skills: &mut Vec<String>,
    tx: &mpsc::UnboundedSender<AgentEvent>,
) -> String {
    let resolved = resolve_skill_name(skills, name).unwrap_or_else(|| name.to_string());
    active_skills.retain(|s| s != &resolved);
    let _ = tx.send(AgentEvent::SkillDeactivated(resolved.clone()));
    format!(
        "Skill '{}' is now DEACTIVATED and removed from context.",
        resolved
    )
}

pub(crate) struct AgentRequest {
    pub(crate) history: Vec<ChatMessage>,
    pub(crate) api_key: String,
    pub(crate) tx: mpsc::UnboundedSender<AgentEvent>,
    pub(crate) skills: Vec<Skill>,
    pub(crate) action_rx: mpsc::UnboundedReceiver<bool>,
    pub(crate) active_skills: Vec<String>,
    pub(crate) shell_policy: ShellPolicy,
    pub(crate) file_tracker: std::sync::Arc<std::sync::Mutex<FileTracker>>,
    pub(crate) auto_approve_tools: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(crate) workspace_root: PathBuf,
    /// Zero for the interactive session, incremented for each dispatch hop.
    pub(crate) depth: u8,
}

fn prepare_tool_arguments(
    call: &ToolCall,
    workspace_root: &Path,
) -> Result<serde_json::Value, String> {
    let arguments: serde_json::Value = serde_json::from_str(&call.function.arguments)
        .map_err(|error| format!("Invalid tool arguments: {error}"))?;
    if tool_uses_filesystem(&call.function.name) {
        confine_tool_args(&call.function.name, &arguments, workspace_root)
    } else {
        Ok(arguments)
    }
}

// Background task to talk to DeepSeek
pub(crate) fn fetch_llm_response(
    request: AgentRequest,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    Box::pin(async move {
        let AgentRequest {
            history,
            api_key,
            tx,
            skills,
            mut action_rx,
            mut active_skills,
            shell_policy,
            file_tracker,
            auto_approve_tools,
            workspace_root,
            depth,
        } = request;
        // Named binding, not `let _ =`: this must live until the turn ends, because
        // dropping it is what unlocks the UI. See DoneOnDrop.
        let _done_guard = DoneOnDrop(tx.clone());

        let _ = tx.send(AgentEvent::message(sys_msg(
            "Sending request to DeepSeek...".to_string(),
        )));

        let client = match reqwest::Client::builder()
            .connect_timeout(API_CONNECT_TIMEOUT)
            .timeout(API_REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                let _ = tx.send(AgentEvent::message(sys_msg(format!(
                    "Failed to configure the API client: {error}"
                ))));
                return;
            }
        };

        let mut llm_history: Vec<ChatMessage> =
            history.into_iter().filter(|m| m.role != "system").collect();
        llm_history.insert(
            0,
            sys_msg(get_skills_system_prompt(&skills, &active_skills)),
        );

        let mut current_history = llm_history;

        // Tool-call rounds taken so far. Without a ceiling a model that keeps asking
        // for tools bills forever; see the runaway-cost limits above.
        let mut turns_taken = 0usize;
        let turn_limit = max_turns(depth);

        loop {
            if turns_taken >= turn_limit {
                let _ = tx.send(AgentEvent::message(sys_msg(format!(
                    "STOPPED: reached the limit of {} tool-call rounds for this request. \
                 Nothing is running now and the input box is unlocked. Everything already \
                 written to disk or committed is kept — this stopped between rounds, not \
                 mid-write. To continue, just say so; if this was a planned campaign, its \
                 plan file records what is done and what is next.",
                    turn_limit
                ))));
                break;
            }
            turns_taken += 1;

            if let Some(sys) = current_history.first_mut()
                && sys.role == "system"
            {
                *sys = sys_msg(get_skills_system_prompt(&skills, &active_skills));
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
                    let status = response.status();
                    match read_response_bounded(response, MAX_API_RESPONSE_BYTES).await {
                        Ok(body) if status.is_success() => {
                            if let Ok(json) = serde_json::from_slice::<ChatResponse>(&body)
                                && let Some(choice) = json.choices.first()
                            {
                                let msg = choice.message.clone();
                                if msg.role != "assistant" {
                                    let _ = tx.send(AgentEvent::message(sys_msg(format!(
                                        "API returned an unexpected message role: {}",
                                        msg.role
                                    ))));
                                    break;
                                }
                                let _ = tx.send(AgentEvent::message(msg.clone()));
                                current_history.push(msg.clone());

                                // Check for Tool Calls
                                if let Some(tool_calls) = &msg.tool_calls {
                                    for call in tool_calls {
                                        let mut tool_output = String::new();

                                        if tool_uses_filesystem(&call.function.name)
                                            && let Err(error) =
                                                prepare_tool_arguments(call, &workspace_root)
                                        {
                                            tool_output = error;
                                        } else if call.function.name == "read_file" {
                                            if let Ok(args) =
                                                prepare_tool_arguments(call, &workspace_root)
                                            {
                                                tool_output = tool_read_file(&args, &file_tracker);
                                            }
                                        } else if tool_mutates_filesystem(&call.function.name) {
                                            // Pure std::fs operations, but they change the user's files,
                                            // so they go through the same approval gate as the shell.
                                            if depth > 0 {
                                                tool_output = "BLOCKED: dispatched agents are read-only. Return a proposed change to the interactive agent instead."
                                                .to_string();
                                            } else if let Ok(args) =
                                                prepare_tool_arguments(call, &workspace_root)
                                            {
                                                let summary = tool_summarize_mutation(
                                                    &call.function.name,
                                                    &args,
                                                );
                                                if auto_approve_tools
                                                    .load(std::sync::atomic::Ordering::SeqCst)
                                                {
                                                    let _ = tx.send(AgentEvent::message(sys_msg(
                                                        format!("AUTO-APPROVED: {summary}"),
                                                    )));
                                                    tool_output = tool_dispatch_mutating(
                                                        &call.function.name,
                                                        &args,
                                                        &file_tracker,
                                                    );
                                                } else {
                                                    let _ = tx.send(
                                                        AgentEvent::PermissionRequested(summary),
                                                    );
                                                    if let Some(approved) = action_rx.recv().await {
                                                        tool_output = if approved {
                                                            tool_dispatch_mutating(
                                                                &call.function.name,
                                                                &args,
                                                                &file_tracker,
                                                            )
                                                        } else {
                                                            "Denied by user.".to_string()
                                                        };
                                                    } else {
                                                        tool_output = "Aborted.".to_string();
                                                    }
                                                }
                                            }
                                        } else if call.function.name == "list_files" {
                                            if let Ok(args) =
                                                prepare_tool_arguments(call, &workspace_root)
                                            {
                                                tool_output = tool_list_files(&args);
                                            }
                                        } else if call.function.name == "search_files" {
                                            if let Ok(args) =
                                                prepare_tool_arguments(call, &workspace_root)
                                            {
                                                tool_output = tool_search_files(&args);
                                            }
                                        } else if call.function.name == "run_command" {
                                            if let Ok(args) =
                                                prepare_tool_arguments(call, &workspace_root)
                                                && let Some(cmd) =
                                                    args.get("command").and_then(|v| v.as_str())
                                            {
                                                tool_output = run_command_tool(
                                                    cmd,
                                                    &workspace_root,
                                                    shell_policy,
                                                    &auto_approve_tools,
                                                    &mut action_rx,
                                                    &tx,
                                                )
                                                .await;
                                            }
                                        } else if call.function.name == "activate_skill" {
                                            if let Ok(args) =
                                                prepare_tool_arguments(call, &workspace_root)
                                                && let Some(name) =
                                                    args.get("skill_name").and_then(|v| v.as_str())
                                            {
                                                tool_output = activate_skill_tool(
                                                    name,
                                                    &skills,
                                                    &mut active_skills,
                                                    &tx,
                                                );
                                            }
                                        } else if call.function.name == "deactivate_skill" {
                                            if let Ok(args) =
                                                prepare_tool_arguments(call, &workspace_root)
                                                && let Some(name) =
                                                    args.get("skill_name").and_then(|v| v.as_str())
                                            {
                                                tool_output = deactivate_skill_tool(
                                                    name,
                                                    &skills,
                                                    &mut active_skills,
                                                    &tx,
                                                );
                                            }
                                        } else if call.function.name == "dispatch_agents" {
                                            if let Ok(args) =
                                                prepare_tool_arguments(call, &workspace_root)
                                                && let Some(tasks) =
                                                    args.get("tasks").and_then(|v| v.as_array())
                                            {
                                                let mut futures = Vec::new();

                                                // Fan-out ceiling. Extra tasks are refused and reported
                                                // rather than queued, so the model can re-dispatch them
                                                // deliberately instead of the cost arriving silently.
                                                let requested = tasks.len();
                                                let accepted =
                                                    requested.min(MAX_AGENTS_PER_DISPATCH);
                                                let refused_note = if requested > accepted {
                                                    format!(
                                                        "\nNOTE: {} tasks were requested but only the first {} were run \
                                                         ({} is the per-call limit). The remaining {} were NOT started — \
                                                         dispatch them in another call if they are still needed.\n\n",
                                                        requested,
                                                        accepted,
                                                        MAX_AGENTS_PER_DISPATCH,
                                                        requested - accepted
                                                    )
                                                } else {
                                                    String::new()
                                                };
                                                let _ =
                                                    tx.send(AgentEvent::message(sys_msg(format!(
                                                        "Spawning {} background agents...",
                                                        accepted
                                                    ))));

                                                for task in tasks.iter().take(accepted) {
                                                    if let Some(task_str) = task.as_str() {
                                                        let prompt = task_str.to_string();
                                                        let key = api_key.clone();
                                                        let skills_clone = skills.clone();
                                                        let active_skills_clone =
                                                            active_skills.clone();
                                                        let shell =
                                                            dispatched_agent_policy(shell_policy);
                                                        let ft = file_tracker.clone();
                                                        let child_workspace_root =
                                                            workspace_root.clone();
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
                                                                fetch_llm_response(AgentRequest {
                                                                    history,
                                                                    api_key: key,
                                                                    tx: dummy_tx,
                                                                    skills: skills_clone,
                                                                    action_rx: dummy_action_rx,
                                                                    active_skills: active_skills_clone,
                                                                    shell_policy: shell,
                                                                    file_tracker: ft,
                                                                    auto_approve_tools: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
                                                                    workspace_root: child_workspace_root,
                                                                    depth: child_depth,
                                                                }).await;
                                                            });

                                                            let collect = async {
                                                                let mut result = String::new();
                                                                while let Some(event) = dummy_rx.recv().await {
                                                                    match event {
                                                                        AgentEvent::Finished => break,
                                                                        AgentEvent::Message(msg)
                                                                            if msg.role == "assistant" =>
                                                                        {
                                                                            if let Some(content) = msg.content {
                                                                                result = content;
                                                                            }
                                                                        }
                                                                        _ => {}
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

                                                let results =
                                                    futures::future::join_all(futures).await;
                                                let mut combined_output = refused_note;
                                                for (i, res) in results.into_iter().enumerate() {
                                                    match res {
                                                        Ok((task, out)) => combined_output.push_str(&format!("Agent {} (Task: '{}')\nOutput:\n{}\n\n", i + 1, task, out)),
                                                        Err(e) => combined_output.push_str(&format!("Agent {} failed to spawn: {}\n\n", i + 1, e)),
                                                    }
                                                }
                                                tool_output = combined_output;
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

                                        let _ = tx.send(AgentEvent::message(tool_msg.clone()));
                                        current_history.push(tool_msg);
                                    }
                                    // Continue the loop to send the tool results back!
                                    continue;
                                }
                                // Normal response finish. Finished is sent by the drop guard.
                                return;
                            }
                            let _ = tx.send(AgentEvent::message(sys_msg(
                                "Error parsing JSON response".to_string(),
                            )));
                        }
                        Ok(body) => {
                            let text = String::from_utf8_lossy(&body);
                            let _ = tx.send(AgentEvent::message(sys_msg(format!(
                                "API Error: {} - {}",
                                status, text
                            ))));
                        }
                        Err(error) => {
                            let _ = tx.send(AgentEvent::message(sys_msg(format!(
                                "API response rejected: {error}"
                            ))));
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(AgentEvent::message(sys_msg(format!(
                        "Network Request Failed: {}",
                        e
                    ))));
                }
            }

            // If we hit an error or finish without tools, break the loop.
            // Finished is sent by the drop guard.
            break;
        }
    })
}

#[cfg(test)]
mod agent_event_tests {
    use super::*;

    #[test]
    fn provider_message_content_cannot_become_a_control_event() {
        let event = AgentEvent::message(sys_msg("PERMISSION_REQUEST: write_file".to_string()));
        assert!(matches!(event, AgentEvent::Message(_)));
    }

    #[tokio::test]
    async fn process_output_is_capped_but_fully_drained() {
        use tokio::io::AsyncWriteExt;

        let (mut writer, reader) = tokio::io::duplex(TOOL_OUTPUT_LIMIT * 2);
        let payload = vec![b'x'; TOOL_OUTPUT_LIMIT + 17];
        let write = tokio::spawn(async move {
            writer.write_all(&payload).await.unwrap();
        });
        let (captured, truncated) = read_process_output(reader).await;
        write.await.unwrap();

        assert_eq!(captured.len(), TOOL_OUTPUT_LIMIT);
        assert!(truncated);
    }
}
