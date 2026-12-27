use std::path::Path;

use async_trait::async_trait;
use nirmaan_core::ToolSpec;
use nirmaan_permissions::{is_sensitive, Action};
use serde::Deserialize;
use serde_json::{json, Value};
use similar::TextDiff;

use crate::{parse, Change, Tool, ToolContext, ToolError, ToolOutput};

const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

fn spec(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: description.into(),
        schema: json!({"type": "object", "properties": properties, "required": required}),
    }
}

fn path_of(input: &Value) -> &str {
    input.get("path").and_then(Value::as_str).unwrap_or(".")
}

fn read_text(path: &Path) -> Result<String, ToolError> {
    let fail = |e: std::io::Error| ToolError::Failed(format!("{}: {e}", path.display()));
    let meta = std::fs::metadata(path).map_err(fail)?;
    if !meta.is_file() {
        return Err(ToolError::Failed(format!(
            "{} is not a file",
            path.display()
        )));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(ToolError::Failed(format!(
            "{} is too large",
            path.display()
        )));
    }
    let bytes = std::fs::read(path).map_err(fail)?;
    if bytes.contains(&0) {
        return Err(ToolError::Failed(format!("{} is binary", path.display())));
    }
    String::from_utf8(bytes)
        .map_err(|_| ToolError::Failed(format!("{} is not UTF-8", path.display())))
}

/// Write through a temporary file so a crash never leaves half a file.
fn write_atomic(path: &Path, content: &str) -> Result<(), ToolError> {
    let fail = |e: std::io::Error| ToolError::Failed(format!("{}: {e}", path.display()));
    let dir = path
        .parent()
        .ok_or_else(|| ToolError::Invalid("path has no parent".into()))?;
    std::fs::create_dir_all(dir).map_err(fail)?;
    let temp = dir.join(format!(".nirmaan-tmp-{}", std::process::id()));
    std::fs::write(&temp, content).map_err(fail)?;
    if let Ok(meta) = std::fs::metadata(path) {
        std::fs::set_permissions(&temp, meta.permissions()).map_err(fail)?;
    }
    std::fs::rename(&temp, path).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        fail(e)
    })
}

fn change(path: &str, kind: &'static str, before: &str, after: &str) -> Change {
    let diff = TextDiff::from_lines(before, after)
        .unified_diff()
        .header(path, path)
        .to_string();
    Change {
        path: path.into(),
        kind,
        diff,
    }
}

pub struct ReadFile;

#[async_trait]
impl Tool for ReadFile {
    fn spec(&self) -> ToolSpec {
        spec(
            "read_file",
            "Read a UTF-8 text file. Use offset and limit (in lines) for large files.",
            json!({"path": {"type": "string"}, "offset": {"type": "integer"}, "limit": {"type": "integer"}}),
            &["path"],
        )
    }
    fn title(&self, input: &Value) -> String {
        format!("Read {}", path_of(input))
    }
    fn actions(&self, input: &Value, ctx: &ToolContext) -> Result<Vec<Action>, ToolError> {
        let r = ctx.resolve(path_of(input))?;
        Ok(vec![Action::Read {
            path: r.path,
            inside: r.inside,
        }])
    }
    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        #[derive(Deserialize)]
        struct Input {
            path: String,
            offset: Option<usize>,
            limit: Option<usize>,
        }
        let i: Input = parse(&input)?;
        let text = read_text(&ctx.resolve(&i.path)?.path)?;
        if i.offset.is_none() && i.limit.is_none() {
            return Ok(ToolOutput::text(text));
        }
        let lines: Vec<&str> = text
            .split_inclusive('\n')
            .skip(i.offset.unwrap_or(1).saturating_sub(1))
            .take(i.limit.unwrap_or(usize::MAX))
            .collect();
        Ok(ToolOutput::text(lines.concat()))
    }
}

pub struct ListDir;

#[async_trait]
impl Tool for ListDir {
    fn spec(&self) -> ToolSpec {
        spec(
            "list_dir",
            "List a directory. Directories end with '/'.",
            json!({"path": {"type": "string", "description": "Defaults to the workspace root"}}),
            &[],
        )
    }
    fn title(&self, input: &Value) -> String {
        format!("List {}", path_of(input))
    }
    fn actions(&self, input: &Value, ctx: &ToolContext) -> Result<Vec<Action>, ToolError> {
        ReadFile.actions(&json!({"path": path_of(input)}), ctx)
    }
    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let dir = ctx.resolve(path_of(&input))?.path;
        let entries = std::fs::read_dir(&dir)
            .map_err(|e| ToolError::Failed(format!("{}: {e}", dir.display())))?;
        let mut names: Vec<String> = entries
            .flatten()
            .map(|e| {
                let slash = if e.file_type().is_ok_and(|t| t.is_dir()) {
                    "/"
                } else {
                    ""
                };
                format!("{}{slash}", e.file_name().to_string_lossy())
            })
            .collect();
        names.sort();
        if names.is_empty() {
            return Ok(ToolOutput::text("(empty directory)"));
        }
        let extra = names.len().saturating_sub(500);
        names.truncate(500);
        if extra > 0 {
            names.push(format!("… and {extra} more"));
        }
        Ok(ToolOutput::text(names.join("\n")))
    }
}

pub struct SearchFiles;

#[async_trait]
impl Tool for SearchFiles {
    fn spec(&self) -> ToolSpec {
        spec(
            "search_files",
            "Search file contents with a regular expression. Respects .gitignore and skips credential files.",
            json!({"pattern": {"type": "string"}, "path": {"type": "string"}}),
            &["pattern"],
        )
    }
    fn title(&self, input: &Value) -> String {
        let pattern = input.get("pattern").and_then(Value::as_str).unwrap_or("");
        format!("Search for {pattern}")
    }
    fn actions(&self, input: &Value, ctx: &ToolContext) -> Result<Vec<Action>, ToolError> {
        ReadFile.actions(&json!({"path": path_of(input)}), ctx)
    }
    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let pattern = input
            .get("pattern")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::Invalid("missing pattern".into()))?;
        let regex = regex::Regex::new(pattern).map_err(|e| ToolError::Invalid(e.to_string()))?;
        let base = ctx.resolve(path_of(&input))?.path;
        let root = ctx.workspace()?.root().to_path_buf();
        let cancel = ctx.cancel.clone();
        let found = tokio::task::spawn_blocking(move || {
            let mut found = Vec::new();
            let walk = ignore::WalkBuilder::new(&base)
                .hidden(false)
                .require_git(false)
                .filter_entry(|e| e.file_name() != ".git")
                .build();
            for entry in walk.flatten() {
                if cancel.is_cancelled() || found.len() >= 200 {
                    break;
                }
                // Links are not regular files, so they are never followed.
                if !entry.file_type().is_some_and(|t| t.is_file()) || is_sensitive(entry.path()) {
                    continue;
                }
                let Ok(text) = read_text(entry.path()) else {
                    continue;
                };
                let shown = entry.path().strip_prefix(&root).unwrap_or(entry.path());
                for (number, line) in text.lines().enumerate() {
                    if regex.is_match(line) {
                        let line: String = line.chars().take(240).collect();
                        found.push(format!("{}:{}: {line}", shown.display(), number + 1));
                        if found.len() >= 200 {
                            break;
                        }
                    }
                }
            }
            found
        })
        .await
        .map_err(|e| ToolError::Failed(e.to_string()))?;
        Ok(ToolOutput::text(if found.is_empty() {
            "No matches".into()
        } else {
            found.join("\n")
        }))
    }
}

fn write_actions(input: &Value, ctx: &ToolContext) -> Result<Vec<Action>, ToolError> {
    let r = ctx.resolve(path_of(input))?;
    Ok(vec![Action::Write {
        path: r.path,
        inside: r.inside,
    }])
}

pub struct WriteFile;

#[async_trait]
impl Tool for WriteFile {
    fn spec(&self) -> ToolSpec {
        spec(
            "write_file",
            "Create a file or replace its whole content. Prefer edit_file for changes to existing files.",
            json!({"path": {"type": "string"}, "content": {"type": "string"}}),
            &["path", "content"],
        )
    }
    fn mutates(&self) -> bool {
        true
    }
    fn title(&self, input: &Value) -> String {
        format!("Write {}", path_of(input))
    }
    fn actions(&self, input: &Value, ctx: &ToolContext) -> Result<Vec<Action>, ToolError> {
        write_actions(input, ctx)
    }
    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        #[derive(Deserialize)]
        struct Input {
            path: String,
            content: String,
        }
        let i: Input = parse(&input)?;
        let target = ctx.resolve(&i.path)?.path;
        let existed = target.exists();
        // An unreadable (binary) original simply diffs as empty.
        let before = read_text(&target).unwrap_or_default();
        write_atomic(&target, &i.content)?;
        let kind = if existed { "modified" } else { "created" };
        Ok(ToolOutput {
            content: format!("{kind} {} ({} bytes)", i.path, i.content.len()),
            change: Some(change(&i.path, kind, &before, &i.content)),
            ..Default::default()
        })
    }
}

pub struct EditFile;

#[async_trait]
impl Tool for EditFile {
    fn spec(&self) -> ToolSpec {
        spec(
            "edit_file",
            "Replace exact text in a file. `old` must match exactly once unless replace_all is true.",
            json!({"path": {"type": "string"}, "old": {"type": "string"}, "new": {"type": "string"}, "replace_all": {"type": "boolean"}}),
            &["path", "old", "new"],
        )
    }
    fn mutates(&self) -> bool {
        true
    }
    fn title(&self, input: &Value) -> String {
        format!("Edit {}", path_of(input))
    }
    fn actions(&self, input: &Value, ctx: &ToolContext) -> Result<Vec<Action>, ToolError> {
        write_actions(input, ctx)
    }
    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        #[derive(Deserialize)]
        struct Input {
            path: String,
            old: String,
            new: String,
            #[serde(default)]
            replace_all: bool,
        }
        let i: Input = parse(&input)?;
        let target = ctx.resolve(&i.path)?.path;
        let before = read_text(&target)?;
        let (mut old, mut new) = (i.old, i.new);
        if before.contains("\r\n") && !old.contains("\r\n") {
            old = old.replace('\n', "\r\n");
            new = new.replace('\n', "\r\n");
        }
        if old.is_empty() {
            return Err(ToolError::Invalid("`old` must not be empty".into()));
        }
        let matches = before.matches(&old).count();
        if matches == 0 {
            return Err(ToolError::Failed(
                "`old` was not found; read the file again".into(),
            ));
        }
        if matches > 1 && !i.replace_all {
            return Err(ToolError::Failed(format!(
                "`old` matches {matches} places; add surrounding lines or set replace_all"
            )));
        }
        let after = before.replace(&old, &new);
        write_atomic(&target, &after)?;
        Ok(ToolOutput {
            content: format!("edited {} ({matches} replacement(s))", i.path),
            change: Some(change(&i.path, "modified", &before, &after)),
            ..Default::default()
        })
    }
}

pub struct DeleteFile;

#[async_trait]
impl Tool for DeleteFile {
    fn spec(&self) -> ToolSpec {
        spec(
            "delete_file",
            "Delete one file. Directories are not deleted.",
            json!({"path": {"type": "string"}}),
            &["path"],
        )
    }
    fn mutates(&self) -> bool {
        true
    }
    fn title(&self, input: &Value) -> String {
        format!("Delete {}", path_of(input))
    }
    fn actions(&self, input: &Value, ctx: &ToolContext) -> Result<Vec<Action>, ToolError> {
        let r = ctx.resolve(path_of(input))?;
        Ok(vec![Action::Delete {
            path: r.path,
            inside: r.inside,
        }])
    }
    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let shown = path_of(&input).to_string();
        let target = ctx.resolve(&shown)?.path;
        let before = read_text(&target).unwrap_or_default();
        std::fs::remove_file(&target).map_err(|e| ToolError::Failed(format!("{shown}: {e}")))?;
        Ok(ToolOutput {
            content: format!("deleted {shown}"),
            change: Some(change(&shown, "deleted", &before, "")),
            ..Default::default()
        })
    }
}
