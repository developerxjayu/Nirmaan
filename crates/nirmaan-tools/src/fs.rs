use std::path::Path;

use async_trait::async_trait;
use nirmaan_core::ToolSpec;
use nirmaan_permissions::{is_sensitive, Action};
use serde::Deserialize;
use serde_json::{json, Value};
use similar::TextDiff;

use crate::{parse, Change, Tool, ToolContext, ToolError, ToolOutput, MAX_OUTPUT_CHARS};

const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// One page of `read_file`.
const PAGE_LINES: usize = 2_000;
const PAGE_CHARS: usize = MAX_OUTPUT_CHARS - 500;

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
    fn parallel(&self) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        spec(
            "read_file",
            "Read a UTF-8 text file. Long files come one page at a time; use offset and limit (in lines).",
            json!({"path": {"type": "string"}, "offset": {"type": "integer"}, "limit": {"type": "integer"}}),
            &["path"],
        )
    }
    fn title(&self, input: &Value) -> String {
        format!("Read {}", path_of(input))
    }
    fn actions(&self, input: &Value, ctx: &ToolContext) -> Result<Vec<Action>, ToolError> {
        let r = ctx.resolve_read(path_of(input))?;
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
        let path = ctx.resolve_read(&i.path)?.path;
        let text = read_text(&path)?;
        let total = text.split_inclusive('\n').count();
        let first = i.offset.unwrap_or(1).max(1);
        let (mut page, mut shown, mut chars, mut cut) = (String::new(), 0, 0, false);
        let lines = text.split_inclusive('\n').skip(first - 1);
        for line in lines.take(i.limit.unwrap_or(PAGE_LINES).min(PAGE_LINES)) {
            let length = line.chars().count();
            if chars + length > PAGE_CHARS {
                // A single enormous line is cut rather than returned as nothing.
                if shown == 0 {
                    page = line.chars().take(PAGE_CHARS).collect();
                    (shown, cut) = (1, true);
                }
                break;
            }
            page.push_str(line);
            chars += length;
            shown += 1;
        }
        let whole = first == 1 && shown == total && !cut;
        ctx.session.files.saw(&path, &text, whole);
        if whole {
            return Ok(ToolOutput::text(page));
        }
        let last = first + shown - 1;
        let note = match shown {
            0 => format!("[The file has {total} lines; nothing to show from line {first}.]"),
            _ if cut => format!("[Line {first} of {total}, cut short: it is very long.]\n"),
            _ if last < total => {
                let next = last + 1;
                format!("[Lines {first}-{last} of {total}. Use offset={next} to read on.]\n")
            }
            _ => format!("[Lines {first}-{last} of {total}.]\n"),
        };
        Ok(ToolOutput::text(note + &page))
    }
    fn spills(&self) -> bool {
        false
    }
}

pub struct ListDir;

#[async_trait]
impl Tool for ListDir {
    fn parallel(&self) -> bool {
        true
    }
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
        let dir = ctx.resolve_read(path_of(&input))?.path;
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
    fn parallel(&self) -> bool {
        true
    }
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
        let base = ctx.resolve_read(path_of(&input))?.path;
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

fn guard(
    ctx: &ToolContext,
    target: &Path,
    shown: &str,
    current: &str,
    replace: bool,
) -> Result<(), ToolError> {
    ctx.session
        .files
        .check(target, current, replace)
        .map_err(|why| ToolError::Failed(format!("{shown}: {why}")))
}

/// Say where the nearest match is, so the retry can be exact.
fn not_found(text: &str, old: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let wanted = old.lines().map(str::trim).find(|l| l.len() >= 4);
    let near = wanted.and_then(|w| lines.iter().position(|l| l.trim() == w));
    let Some(at) = near else {
        return "`old` was not found; read the file again and copy the text exactly".into();
    };
    let from = at.saturating_sub(1);
    let to = (at + old.lines().count() + 1)
        .min(lines.len())
        .min(from + 12);
    let shown: String = lines[from..to]
        .iter()
        .map(|l| format!("{}\n", l.chars().take(200).collect::<String>()))
        .collect();
    format!(
        "`old` was not found exactly (check spaces and indentation). The closest text starts at \
         line {}:\n{shown}",
        from + 1
    )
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
        if existed {
            guard(ctx, &target, &i.path, &before, true)?;
        }
        write_atomic(&target, &i.content)?;
        ctx.session.files.saw(&target, &i.content, true);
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
        guard(ctx, &target, &i.path, &before, false)?;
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
            return Err(ToolError::Failed(not_found(&before, &old)));
        }
        if matches > 1 && !i.replace_all {
            return Err(ToolError::Failed(format!(
                "`old` matches {matches} places; add surrounding lines or set replace_all"
            )));
        }
        let after = before.replace(&old, &new);
        write_atomic(&target, &after)?;
        ctx.session.files.edited(&target, &after);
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
        guard(ctx, &target, &shown, &before, false)?;
        std::fs::remove_file(&target).map_err(|e| ToolError::Failed(format!("{shown}: {e}")))?;
        ctx.session.files.forget(&target);
        Ok(ToolOutput {
            content: format!("deleted {shown}"),
            change: Some(change(&shown, "deleted", &before, "")),
            ..Default::default()
        })
    }
}
