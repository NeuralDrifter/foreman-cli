use crate::api::ChatMessage;

#[derive(Clone)]
pub(crate) struct Skill {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) body: String,
    pub(crate) dir_path: std::path::PathBuf,
}

pub(crate) fn parse_skill(content: &str, file_path: &std::path::Path) -> Skill {
    let mut name = String::from("Unknown Skill");
    let mut description = String::from("No description provided");
    let mut body = String::new();
    
    let mut in_frontmatter = false;
    let mut frontmatter_ended = false;
    
    for line in content.lines() {
        if !frontmatter_ended && line.trim() == "---" {
            if !in_frontmatter {
                in_frontmatter = true;
            } else {
                in_frontmatter = false;
                frontmatter_ended = true;
            }
            continue;
        }
        
        if in_frontmatter {
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim();
                let val = v.trim().trim_matches('"');
                if key == "name" { name = val.to_string(); }
                if key == "description" { description = val.to_string(); }
            }
        } else {
            body.push_str(line);
            body.push('\n');
        }
    }
    
    Skill {
        name,
        description,
        body: body.trim().to_string(),
        dir_path: file_path.parent().unwrap_or(file_path).to_path_buf(),
    }
}

pub(crate) fn load_skills() -> Vec<Skill> {
    let mut skills = Vec::new();
    if let Some(home) = dirs::home_dir() {
        let skills_dir = home.join(".fugue").join("skills");
        let _ = std::fs::create_dir_all(&skills_dir);
        
        if let Ok(entries) = std::fs::read_dir(skills_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let skill_file = if path.is_file() && path.extension().is_some_and(|e| e == "md") {
                    path.clone()
                } else if path.is_dir() {
                    path.join("SKILL.md")
                } else {
                    continue;
                };

                if skill_file.exists() {
                    if let Ok(content) = std::fs::read_to_string(&skill_file) {
                        skills.push(parse_skill(&content, &skill_file));
                    }
                }
            }
        }
    }
    skills
}

/// Resolve a model-supplied skill name to an installed skill's exact name.
/// Tolerates case and separator differences ("Clean Code" -> "clean-code") so a
/// near-miss activates instead of silently loading nothing.
pub(crate) fn resolve_skill_name(skills: &[Skill], requested: &str) -> Option<String> {
    let normalize = |s: &str| s.to_lowercase().replace([' ', '_'], "-");
    let target = normalize(requested);
    skills
        .iter()
        .find(|s| normalize(&s.name) == target)
        .map(|s| s.name.clone())
}

pub(crate) fn installed_skill_names(skills: &[Skill]) -> String {
    skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")
}

pub(crate) fn get_skills_system_prompt(skills: &[Skill], active_skills: &[String]) -> String {
    let mut prompt = String::from("You are an agentic CLI for coding and work named Fugue.\n\n");
    if !skills.is_empty() {
        prompt.push_str("## Skills\n\nA skill holds required instructions for a kind of work. You see only each skill's name and description below; the full instructions arrive when you activate it.\n\nInstalled skills:\n");
        for skill in skills {
            prompt.push_str(&format!("- {} : {}\n", skill.name, skill.description));
        }

        prompt.push_str("\nActivation rules:\n");
        prompt.push_str("- Before doing work a skill's description covers, call `activate_skill` with that skill's exact name. Activate first, then work.\n");
        prompt.push_str("- Judge by what the work touches, not by what the user names. Reviewing, adding, or changing code that handles authentication, permissions, input, files, secrets, or money is security work even if the user never says \"security\". Writing, fixing, or tidying code is code-quality work even if the user never says \"clean\".\n");
        prompt.push_str("- A vague request (\"is this any good?\", \"take a look\") still gets the skills its subject matter falls under.\n");
        prompt.push_str("- If a task plausibly touches two skills, activate both.\n");
        prompt.push_str("- Use exact names from the list. If activation returns an error you do NOT have the instructions — retry with a listed name.\n");
        prompt.push_str("- Follow an active skill's instructions strictly; they override your default approach.\n");

        prompt.push_str("\n## Active Skills (fully loaded)\n");
        let active_count = active_skills.len();
        if active_count == 0 {
            prompt.push_str("(None — activate a skill before doing work it covers.)\n");
        } else {
            for skill in skills.iter().filter(|s| active_skills.contains(&s.name)) {
                prompt.push_str(&format!("### Skill: {}\n", skill.name));
                prompt.push_str(&format!("Skill Absolute Path: {}\n", skill.dir_path.display()));
                prompt.push_str(&format!("Instructions:\n{}\n\n", skill.body));
            }
        }
    }
    prompt
}

pub(crate) fn sys_msg(text: String) -> ChatMessage {
    ChatMessage {
        role: "system".to_string(),
        content: Some(text),
        tool_calls: None,
        tool_call_id: None,
        name: None,
    }
}
