use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

const MAX_GIT_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Default)]
pub(crate) struct ChangeReview {
    pub(crate) is_visible: bool,
    pub(crate) files: Vec<PathBuf>,
    pub(crate) selected: usize,
    pub(crate) lines: Vec<String>,
    pub(crate) scroll: usize,
    pub(crate) status: String,
    reviewed: HashSet<PathBuf>,
    first_changed_line: Option<usize>,
}

impl ChangeReview {
    pub(crate) fn toggle(&mut self, root: &Path) {
        self.is_visible = !self.is_visible;
        if self.is_visible {
            self.refresh(root);
        }
    }

    pub(crate) fn refresh(&mut self, root: &Path) {
        match changed_files(root) {
            Ok(files) => {
                self.files = files;
                self.selected = self.selected.min(self.files.len().saturating_sub(1));
                self.load_selected(root);
            }
            Err(error) => self.status = error,
        }
    }

    pub(crate) fn select_previous(&mut self, root: &Path) {
        self.selected = self.selected.saturating_sub(1);
        self.load_selected(root);
    }

    pub(crate) fn select_next(&mut self, root: &Path) {
        self.selected = (self.selected + 1).min(self.files.len().saturating_sub(1));
        self.load_selected(root);
    }

    pub(crate) fn scroll_up(&mut self) {
        self.scroll = self.scroll.saturating_sub(1);
    }

    pub(crate) fn scroll_down(&mut self) {
        self.scroll = (self.scroll + 1).min(self.lines.len().saturating_sub(1));
    }

    pub(crate) fn mark_reviewed(&mut self) {
        if let Some(path) = self.files.get(self.selected) {
            self.reviewed.insert(path.clone());
            self.status = format!("Accepted {} (working copy kept).", path.display());
        }
    }

    pub(crate) fn is_reviewed(&self, path: &Path) -> bool {
        self.reviewed.contains(path)
    }

    pub(crate) fn selected_path(&self) -> Option<&Path> {
        self.files.get(self.selected).map(PathBuf::as_path)
    }

    pub(crate) fn first_changed_line(&self) -> Option<usize> {
        self.first_changed_line
    }

    pub(crate) fn revert_selected(&mut self, root: &Path) -> Result<(), String> {
        let relative = self
            .selected_path()
            .ok_or_else(|| "No changed file is selected.".to_string())?
            .to_path_buf();
        validate_relative(&relative)?;
        let target = confined_existing_file(root, &relative)?;
        if !is_tracked(root, &relative)? {
            return Err("Untracked files are never deleted by the review panel.".to_string());
        }
        backup_file(root, &relative, &target)?;
        let spec = format!("HEAD:{}", relative.to_string_lossy().replace('\\', "/"));
        let output = run_git_bounded(root, ["show", &spec], MAX_GIT_OUTPUT_BYTES)?;
        if !output.status.success() {
            return Err("Git could not read the HEAD version of this file.".to_string());
        }
        replace_file(&target, &output.stdout)?;
        self.status = format!(
            "Reverted {} after saving a foreman-cli backup.",
            relative.display()
        );
        self.refresh(root);
        Ok(())
    }

    fn load_selected(&mut self, root: &Path) {
        self.scroll = 0;
        self.first_changed_line = None;
        let Some(relative) = self.files.get(self.selected) else {
            self.lines.clear();
            self.status = "No uncommitted changes.".to_string();
            return;
        };
        match file_diff(root, relative) {
            Ok(diff) => {
                self.first_changed_line = parse_first_changed_line(&diff);
                self.lines = diff.lines().map(str::to_string).collect();
                if self.lines.is_empty() {
                    self.lines
                        .push("No textual diff is available for this file.".to_string());
                }
                self.status =
                    "A: accept/keep | R: revert with backup | Enter: open hunk".to_string();
            }
            Err(error) => self.status = error,
        }
    }
}

fn changed_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    let output = run_git_bounded(
        root,
        ["status", "--porcelain=v1", "-z", "--untracked-files=all"],
        MAX_GIT_OUTPUT_BYTES,
    )?;
    if !output.status.success() {
        return Err("This project is not available for Git change review.".to_string());
    }
    let mut files = parse_status_paths(&output.stdout);
    files.sort();
    files.dedup();
    Ok(files)
}

fn parse_status_paths(output: &[u8]) -> Vec<PathBuf> {
    let text = String::from_utf8_lossy(output);
    let mut records = text.split('\0').filter(|record| !record.is_empty());
    let mut paths = Vec::new();
    while let Some(record) = records.next() {
        let Some(path) = record.get(3..) else {
            continue;
        };
        let status = record.as_bytes().get(..2).unwrap_or_default();
        paths.push(PathBuf::from(path));
        if status.iter().any(|code| matches!(*code, b'R' | b'C')) {
            records.next();
        }
    }
    paths
}

fn file_diff(root: &Path, relative: &Path) -> Result<String, String> {
    validate_relative(relative)?;
    let relative_text = relative.to_string_lossy();
    let output = run_git_bounded(
        root,
        [
            "diff",
            "--no-ext-diff",
            "--unified=3",
            "HEAD",
            "--",
            relative_text.as_ref(),
        ],
        MAX_GIT_OUTPUT_BYTES,
    )?;
    if !output.status.success() {
        return Err(format!("Could not diff '{}'.", relative.display()));
    }
    if !output.stdout.is_empty() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let path = root.join(relative);
    if path.is_file() {
        let metadata = std::fs::metadata(&path)
            .map_err(|error| format!("Could not inspect '{}': {error}", relative.display()))?;
        if metadata.len() > MAX_GIT_OUTPUT_BYTES as u64 {
            return Err(format!("'{}' is too large to review.", relative.display()));
        }
        let content = std::fs::read_to_string(&path)
            .map_err(|_| format!("'{}' is not a UTF-8 text file.", relative.display()))?;
        Ok(format!(
            "--- /dev/null\n+++ b/{}\n@@ -0,0 +1,{} @@\n{}",
            relative.display(),
            content.lines().count(),
            content
        ))
    } else {
        Ok(String::new())
    }
}

fn is_tracked(root: &Path, relative: &Path) -> Result<bool, String> {
    let output = Command::new("git")
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(relative)
        .current_dir(root)
        .output()
        .map_err(|error| format!("Could not inspect Git state: {error}"))?;
    Ok(output.status.success())
}

struct GitOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
}

fn run_git_bounded<'a>(
    root: &Path,
    arguments: impl IntoIterator<Item = &'a str>,
    limit: usize,
) -> Result<GitOutput, String> {
    let mut child = Command::new("git")
        .args(arguments)
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("Could not run Git: {error}"))?;
    let mut stdout = Vec::new();
    child
        .stdout
        .take()
        .ok_or_else(|| "Git did not provide output.".to_string())?
        .take(limit as u64 + 1)
        .read_to_end(&mut stdout)
        .map_err(|error| format!("Could not read Git output: {error}"))?;
    if stdout.len() > limit {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!(
            "Git output exceeds the {} MiB review limit.",
            limit / 1024 / 1024
        ));
    }
    let status = child
        .wait()
        .map_err(|error| format!("Could not wait for Git: {error}"))?;
    Ok(GitOutput { status, stdout })
}

fn parse_first_changed_line(diff: &str) -> Option<usize> {
    diff.lines().find_map(|line| {
        let hunk = line.strip_prefix("@@ -")?;
        let added = hunk.split(" +").nth(1)?.split(' ').next()?;
        added.split(',').next()?.parse().ok()
    })
}

fn validate_relative(path: &Path) -> Result<(), String> {
    if path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err("Git returned a path outside the project root.".to_string());
    }
    Ok(())
}

fn confined_existing_file(root: &Path, relative: &Path) -> Result<PathBuf, String> {
    validate_relative(relative)?;
    let target = root.join(relative);
    let resolved = std::fs::canonicalize(&target)
        .map_err(|_| "Deleted files cannot be restored from this panel yet.".to_string())?;
    if !resolved.starts_with(root) || !resolved.is_file() {
        return Err("The selected change resolves outside the project root.".to_string());
    }
    Ok(resolved)
}

fn backup_file(root: &Path, relative: &Path, source: &Path) -> Result<(), String> {
    let backup_root = crate::app_paths::data_subdirectory("review-backups")
        .ok_or_else(|| "Home directory is unavailable.".to_string())?;
    let project = root.file_name().unwrap_or_default();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| format!("System clock error: {error}"))?
        .as_nanos();
    let backup = backup_root
        .join(project)
        .join(stamp.to_string())
        .join(relative);
    let parent = backup
        .parent()
        .ok_or_else(|| "Backup path has no parent.".to_string())?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("Could not create review backup: {error}"))?;
    let mut input = std::fs::File::open(source)
        .map_err(|error| format!("Could not read '{}': {error}", source.display()))?;
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&backup)
        .map_err(|error| format!("Could not create review backup: {error}"))?;
    std::io::copy(&mut input, &mut output)
        .and_then(|_| output.sync_all())
        .map_err(|error| format!("Could not back up '{}': {error}", source.display()))?;
    Ok(())
}

fn replace_file(target: &Path, content: &[u8]) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| "Reviewed file has no parent.".to_string())?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| format!("System clock error: {error}"))?
        .as_nanos();
    let temporary = parent.join(format!(
        ".foreman-cli-review-{}-{nonce}.tmp",
        std::process::id()
    ));
    let displaced = parent.join(format!(
        ".foreman-cli-review-{}-{nonce}.old",
        std::process::id()
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| format!("Could not create review restore file: {error}"))?;
    file.write_all(content)
        .and_then(|_| file.sync_all())
        .map_err(|error| format!("Could not write review restore file: {error}"))?;
    std::fs::rename(target, &displaced)
        .map_err(|error| format!("Could not prepare '{}': {error}", target.display()))?;
    if let Err(error) = std::fs::rename(&temporary, target) {
        let rollback = std::fs::rename(&displaced, target);
        return Err(match rollback {
            Ok(()) => format!(
                "Could not finalize restore of '{}': {error}",
                target.display()
            ),
            Err(rollback_error) => format!(
                "Could not finalize restore of '{}': {error}; rollback also failed: {rollback_error}",
                target.display()
            ),
        });
    }
    std::fs::remove_file(&displaced)
        .map_err(|error| format!("Restored file, but could not remove temporary original: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn hunk_parser_returns_first_new_line() {
        assert_eq!(
            parse_first_changed_line("@@ -8,2 +10,4 @@ context"),
            Some(10)
        );
    }

    #[test]
    fn review_paths_cannot_escape_project() {
        assert!(validate_relative(Path::new("../secret.txt")).is_err());
        assert!(validate_relative(Path::new("src/main.rs")).is_ok());
    }

    #[test]
    fn nul_status_parser_keeps_spaces_and_rename_destinations() {
        let output = b" M file with spaces.txt\0R  renamed.rs\0original.rs\0";
        assert_eq!(
            parse_status_paths(output),
            vec![
                PathBuf::from("file with spaces.txt"),
                PathBuf::from("renamed.rs")
            ]
        );
    }

    #[test]
    fn review_discovers_and_loads_a_working_tree_diff() {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "foreman_cli_change_review_{}_{}",
            std::process::id(),
            sequence
        ));
        std::fs::create_dir_all(&root).unwrap();
        run_git(&root, &["init"]);
        run_git(
            &root,
            &["config", "user.email", "foreman-cli-test@example.invalid"],
        );
        run_git(&root, &["config", "user.name", "foreman-cli Test"]);
        run_git(&root, &["config", "commit.gpgsign", "false"]);
        std::fs::write(root.join("sample.txt"), "before\n").unwrap();
        run_git(&root, &["add", "sample.txt"]);
        run_git(&root, &["commit", "-m", "baseline"]);
        std::fs::write(root.join("sample.txt"), "after\n").unwrap();

        let mut review = ChangeReview::default();
        review.refresh(&root);

        assert_eq!(review.selected_path(), Some(Path::new("sample.txt")));
        assert!(review.lines.iter().any(|line| line == "+after"));
        std::fs::remove_dir_all(root).unwrap();
    }

    fn run_git(root: &Path, arguments: &[&str]) {
        let output = Command::new("git")
            .args(arguments)
            .current_dir(root)
            .output()
            .expect("git should start");
        assert!(output.status.success(), "git {arguments:?} should succeed");
    }
}
