use std::ops::Range;
use std::path::Path;

use async_trait::async_trait;
use nirmaan_core::ToolSpec;
use nirmaan_permissions::{is_sensitive, Action};
use serde::Deserialize;
use serde_json::{json, Value};
use similar::TextDiff;

use crate::matching::{plain_text, replace, Miss};
use crate::{parse, Change, Tool, ToolContext, ToolError, ToolOutput, MAX_OUTPUT_CHARS};

pub(crate) const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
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

pub(crate) fn read_text(path: &Path) -> Result<String, ToolError> {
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
pub(crate) fn write_atomic(path: &Path, content: impl AsRef<[u8]>) -> Result<(), ToolError> {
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

pub(crate) fn change(path: &str, kind: &'static str, before: &str, after: &str) -> Change {
    let diff = TextDiff::from_lines(before, after)
        .unified_diff()
        .header(path, path)
        .to_string();
    Change {
        path: path.into(),
        kind,
        diff,
        from: None,
    }
}

/// Paths are followed through links, so removing or renaming a link by its
/// name would act on the file it points to.
pub(crate) fn not_a_link(ctx: &ToolContext, shown: &str) -> Result<(), ToolError> {
    let named = ctx.workspace()?.root().join(shown);
    if named.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
        return Err(ToolError::Failed(format!(
            "{shown} is a symbolic link; this would act on the file it points to. Use \
             run_command to remove or move the link itself."
        )));
    }
    Ok(())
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

fn ago(seconds: u64) -> String {
    let (count, unit) = match seconds {
        0..=119 => (seconds, "second"),
        120..=7_199 => (seconds / 60, "minute"),
        7_200..=172_799 => (seconds / 3_600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

fn describe(path: &Path, shown: &str) -> Result<ToolOutput, ToolError> {
    let fail = |e: std::io::Error| ToolError::Failed(format!("{shown}: {e}"));
    let meta = std::fs::metadata(path).map_err(fail)?;
    let mut facts = vec![format!("{} bytes", meta.len())];
    // Counting lines must not become a way to read a credential file.
    if meta.len() <= MAX_FILE_BYTES && !is_sensitive(path) {
        match read_text(path) {
            Ok(text) => {
                facts.push(format!("{} lines", text.lines().count()));
                if text.contains("\r\n") {
                    facts.push("CRLF line endings".into());
                }
            }
            Err(_) => facts.push("not text".into()),
        }
    }
    if let Some(age) = meta.modified().ok().and_then(|t| t.elapsed().ok()) {
        facts.push(format!("changed {}", ago(age.as_secs())));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 != 0 {
            facts.push("executable".into());
        }
    }
    if meta.permissions().readonly() {
        facts.push("read-only".into());
    }
    Ok(ToolOutput::text(format!("{shown}: {}", facts.join(", "))))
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
            "List a directory (names ending in '/' are directories). Given a file, report its \
             size, line count and when it changed.",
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
        if dir.is_file() {
            return describe(&dir, path_of(&input));
        }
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

#[derive(Deserialize)]
struct SearchInput {
    pattern: Option<String>,
    name: Option<String>,
    path: Option<String>,
}

#[async_trait]
impl Tool for SearchFiles {
    fn parallel(&self) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        spec(
            "search_files",
            "Find files by name, search their contents, or both. `pattern` is a regular expression \
             for contents; `name` is a glob such as *.rs or src/**/test_*.py. Respects .gitignore.",
            json!({"pattern": {"type": "string"}, "name": {"type": "string"}, "path": {"type": "string"}}),
            &[],
        )
    }
    fn title(&self, input: &Value) -> String {
        let text = |key: &str| input[key].as_str().filter(|t| !t.is_empty());
        match (text("pattern"), text("name")) {
            (Some(pattern), Some(name)) => format!("Search for {pattern} in {name}"),
            (Some(pattern), None) => format!("Search for {pattern}"),
            (None, name) => format!("Find files {}", name.unwrap_or("")),
        }
    }
    fn actions(&self, input: &Value, ctx: &ToolContext) -> Result<Vec<Action>, ToolError> {
        ReadFile.actions(&json!({"path": path_of(input)}), ctx)
    }
    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let i: SearchInput = parse(&input)?;
        let wanted = |t: Option<String>| t.filter(|t| !t.is_empty());
        let (pattern, name) = (wanted(i.pattern), wanted(i.name));
        if pattern.is_none() && name.is_none() {
            return Err(ToolError::Invalid(
                "give a `pattern`, a `name`, or both".into(),
            ));
        }
        let regex = pattern
            .map(|p| regex::Regex::new(&p))
            .transpose()
            .map_err(|e| ToolError::Invalid(e.to_string()))?;
        // A glob without a slash is about the file's own name.
        let in_folders = name.as_deref().is_some_and(|n| n.contains('/'));
        let glob = name
            .map(|n| {
                globset::GlobBuilder::new(n.trim_start_matches("./"))
                    .literal_separator(true)
                    .build()
                    .map(|g| g.compile_matcher())
            })
            .transpose()
            .map_err(|e| ToolError::Invalid(e.to_string()))?;
        let base = ctx.resolve_read(i.path.as_deref().unwrap_or("."))?.path;
        let root = ctx.workspace()?.root().to_path_buf();
        let cancel = ctx.cancel.clone();
        let found = tokio::task::spawn_blocking(move || {
            let mut found = Vec::new();
            let walk = ignore::WalkBuilder::new(&base)
                .hidden(false)
                .require_git(false)
                .sort_by_file_path(Ord::cmp)
                .filter_entry(|e| e.file_name() != ".git")
                .build();
            for entry in walk.flatten() {
                if cancel.is_cancelled() || found.len() >= 200 {
                    break;
                }
                // Links are not regular files, so they are never followed.
                if !entry.file_type().is_some_and(|t| t.is_file()) {
                    continue;
                }
                let shown = entry.path().strip_prefix(&root).unwrap_or(entry.path());
                if let Some(glob) = &glob {
                    let under = entry.path().strip_prefix(&base).unwrap_or(entry.path());
                    let matched = if in_folders {
                        glob.is_match(under) || glob.is_match(shown)
                    } else {
                        glob.is_match(entry.file_name())
                    };
                    if !matched {
                        continue;
                    }
                }
                let Some(regex) = &regex else {
                    found.push(shown.display().to_string());
                    continue;
                };
                if is_sensitive(entry.path()) {
                    continue;
                }
                let Ok(text) = read_text(entry.path()) else {
                    continue;
                };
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
        Ok(ToolOutput::text(match found.len() {
            0 => "No matches".into(),
            200 => format!("{}\n[Stopped at 200. Narrow the search.]", found.join("\n")),
            _ => found.join("\n"),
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

pub(crate) fn guard(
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
            changes: vec![change(&i.path, kind, &before, &i.content)],
            ..Default::default()
        })
    }
}

/// The lines of `text` that look most like the start of `old`, if any do.
fn nearest(text: &str, old: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let simple = |l: &str| plain_text(&l.split_whitespace().collect::<Vec<_>>().join(" "));
    let at = old
        .lines()
        .enumerate()
        .filter(|(_, l)| l.trim().len() >= 4)
        .find_map(|(offset, wanted)| {
            let wanted = simple(wanted);
            let found = lines.iter().position(|l| simple(l) == wanted)?;
            Some(found.saturating_sub(offset))
        })?;
    let from = at.saturating_sub(1);
    let to = (at + old.lines().count() + 1)
        .min(lines.len())
        .min(from + 12);
    let shown: String = lines[from..to]
        .iter()
        .map(|l| format!("{}\n", l.chars().take(200).collect::<String>()))
        .collect();
    let tabs = if shown.lines().any(|l| l.starts_with('\t')) {
        " (this file indents with tabs)"
    } else {
        ""
    };
    Some(format!(
        "The closest text starts at line {}{tabs}:\n{shown}",
        from + 1
    ))
}

/// Why a replacement could not be made, and what to send instead.
fn problem(miss: Miss, content: &str, old: &str, new: &str) -> String {
    match miss {
        Miss::NotFound => {
            let new = new.trim();
            let lf = |t: &str| t.replace("\r\n", "\n");
            if new.chars().count() >= 8 && lf(content).contains(&lf(new)) {
                return "`old` was not found, but the file already contains `new`, so this \
                        change may already be made. Read the file to check."
                    .into();
            }
            match nearest(content, old) {
                Some(near) => {
                    format!("`old` was not found exactly (check spaces and indentation). {near}")
                }
                None => "`old` was not found; read the file again and copy the text exactly".into(),
            }
        }
        Miss::Ambiguous(lines) => {
            let shown: Vec<String> = lines.iter().take(8).map(usize::to_string).collect();
            let more = if lines.len() > 8 { ", …" } else { "" };
            format!(
                "`old` matches {} places (lines {}{more}). Add surrounding lines so it matches \
                 once, or set replace_all.",
                lines.len(),
                shown.join(", ")
            )
        }
        Miss::LooseEverywhere => "`old` matches several places only when spacing or characters \
                                  are ignored. replace_all needs an exact copy of the text."
            .into(),
        Miss::Indentation => format!(
            "`old` matches only if indentation is ignored, and the indentation of `new` cannot \
             be carried over safely. Copy the lines with their exact indentation. {}",
            nearest(content, old).unwrap_or_default()
        ),
    }
}

/// The lines around a change that did not match exactly, to check it landed.
fn landed(content: &str, lines: Range<usize>) -> String {
    content
        .lines()
        .skip(lines.start)
        .take(lines.len().clamp(1, 20))
        .map(|l| format!("{}\n", l.chars().take(200).collect::<String>()))
        .collect()
}

#[derive(Deserialize)]
struct Replacement {
    #[serde(alias = "old_string")]
    old: String,
    #[serde(alias = "new_string")]
    new: String,
    #[serde(default)]
    replace_all: bool,
}

#[derive(Deserialize)]
struct EditInput {
    path: String,
    #[serde(alias = "old_string")]
    old: Option<String>,
    #[serde(alias = "new_string")]
    new: Option<String>,
    #[serde(default)]
    replace_all: bool,
    edits: Option<Vec<Replacement>>,
}

impl EditInput {
    fn replacements(self) -> Result<(String, Vec<Replacement>), ToolError> {
        let both = "give either `old` and `new`, or `edits`";
        let list = match (self.old, self.new, self.edits.filter(|e| !e.is_empty())) {
            (Some(old), Some(new), None) => vec![Replacement {
                old,
                new,
                replace_all: self.replace_all,
            }],
            (None, None, Some(edits)) => edits,
            _ => return Err(ToolError::Invalid(both.into())),
        };
        Ok((self.path, list))
    }
}

pub struct EditFile;

#[async_trait]
impl Tool for EditFile {
    fn spec(&self) -> ToolSpec {
        let text = json!({"type": "string"});
        let flag = json!({"type": "boolean"});
        spec(
            "edit_file",
            "Change parts of a file by replacing text: `old` and `new` for one change, or `edits` \
             for several at once (all or none). Copy `old` from the file with its indentation; it \
             must match one place unless replace_all is true.",
            json!({"path": text, "old": text, "new": text, "replace_all": flag, "edits": {
                "type": "array",
                "items": {"type": "object", "required": ["old", "new"],
                          "properties": {"old": text, "new": text, "replace_all": flag}}
            }}),
            &["path"],
        )
    }
    fn mutates(&self) -> bool {
        true
    }
    fn title(&self, input: &Value) -> String {
        match input["edits"].as_array().map_or(0, Vec::len) {
            0 | 1 => format!("Edit {}", path_of(input)),
            n => format!("Edit {} ({n} changes)", path_of(input)),
        }
    }
    fn actions(&self, input: &Value, ctx: &ToolContext) -> Result<Vec<Action>, ToolError> {
        write_actions(input, ctx)
    }
    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let (path, edits) = parse::<EditInput>(&input)?.replacements()?;
        let target = ctx.resolve(&path)?.path;
        let before = read_text(&target)?;
        guard(ctx, &target, &path, &before, false)?;
        let total = edits.len();
        let mut after = before.clone();
        let (mut count, mut notes) = (0, String::new());
        for (index, edit) in edits.iter().enumerate() {
            // Nothing is written until every change has found its place.
            let fail = |why: String| {
                ToolError::Failed(match total {
                    1 => why,
                    _ => format!(
                        "change {} of {total}: {why}\nNothing in {path} was changed.",
                        index + 1
                    ),
                })
            };
            if edit.old.is_empty() {
                return Err(fail(
                    "`old` is empty. To create or replace a whole file, use write_file.".into(),
                ));
            }
            if edit.old == edit.new {
                return Err(fail("`old` and `new` are the same.".into()));
            }
            let done = replace(&after, &edit.old, &edit.new, edit.replace_all)
                .map_err(|miss| fail(problem(miss, &after, &edit.old, &edit.new)))?;
            count += done.count;
            if let Some(loose) = done.loose {
                notes.push_str(&format!(
                    "\nNot an exact match ({} differed). Check the result:\n{}",
                    loose.name(),
                    landed(&done.content, done.lines)
                ));
            }
            after = done.content;
        }
        if after == before {
            return Err(ToolError::Failed(format!(
                "these changes leave {path} as it was"
            )));
        }
        write_atomic(&target, &after)?;
        ctx.session.files.edited(&target, &after);
        Ok(ToolOutput {
            content: format!("edited {path} ({count} replacement(s)){notes}"),
            changes: vec![change(&path, "modified", &before, &after)],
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
        not_a_link(ctx, &shown)?;
        let target = ctx.resolve(&shown)?.path;
        let before = read_text(&target).unwrap_or_default();
        guard(ctx, &target, &shown, &before, false)?;
        std::fs::remove_file(&target).map_err(|e| ToolError::Failed(format!("{shown}: {e}")))?;
        ctx.session.files.forget(&target);
        Ok(ToolOutput {
            content: format!("deleted {shown}"),
            changes: vec![change(&shown, "deleted", &before, "")],
            ..Default::default()
        })
    }
}
