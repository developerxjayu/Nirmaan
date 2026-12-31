//! `apply_patch`: change, create, rename and delete several files in one call.
//!
//! The format is the one Codex uses, which many models already write well. The
//! whole patch is worked out in memory first, so a mistake in its last line
//! leaves every file as it was.

use std::path::PathBuf;

use async_trait::async_trait;
use nirmaan_core::ToolSpec;
use nirmaan_permissions::Action;
use serde_json::{json, Value};

use crate::fs::{change, guard, not_a_link, write_atomic, MAX_FILE_BYTES};
use crate::matching::{ending_of, plain_text, rewrite, windows, Loose};
use crate::{Change, Tool, ToolContext, ToolError, ToolOutput};

const BEGIN: &str = "*** Begin Patch";
const END: &str = "*** End Patch";
const ADD: &str = "*** Add File: ";
const DELETE: &str = "*** Delete File: ";
const UPDATE: &str = "*** Update File: ";
const MOVE: &str = "*** Move to: ";
const END_OF_FILE: &str = "*** End of File";

#[derive(Debug, PartialEq)]
enum Op {
    Add {
        path: String,
        content: String,
    },
    Delete {
        path: String,
    },
    Update {
        path: String,
        to: Option<String>,
        hunks: Vec<Hunk>,
    },
}

#[derive(Debug, PartialEq, Default)]
struct Hunk {
    /// A line that comes before the change, to say which place is meant.
    after: Option<String>,
    old: Vec<String>,
    new: Vec<String>,
    at_end: bool,
}

/// The text after `@@`, ignoring the line numbers of a unified diff.
fn anchor(line: &str) -> Option<String> {
    let mut rest = line.strip_prefix("@@")?.trim();
    if rest.starts_with('-') {
        rest = rest.split_once("@@").map_or("", |(_, after)| after.trim());
    }
    (!rest.is_empty()).then(|| rest.to_string())
}

fn parse(text: &str) -> Result<Vec<Op>, String> {
    let mut lines: Vec<&str> = text
        .trim()
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    // Some models wrap the patch as they would in a shell or a chat.
    let fenced = lines
        .first()
        .is_some_and(|l| l.starts_with("```") || l.contains("<<"));
    if fenced && lines.len() > 2 {
        lines.pop();
        lines.remove(0);
    }
    if lines.first().map(|l| l.trim()) != Some(BEGIN) {
        return Err(format!("the patch must start with `{BEGIN}`"));
    }
    if lines.len() < 2 || lines.last().map(|l| l.trim()) != Some(END) {
        return Err(format!(
            "the patch does not end with `{END}`, so it may be cut off. Send it again complete."
        ));
    }
    let body = &lines[1..lines.len() - 1];
    let header = |l: &str| l.starts_with("*** ") && l.trim_end() != END_OF_FILE;
    let mut ops = Vec::new();
    let mut at = 0;
    let named = |value: &str| -> Result<String, String> {
        let value = value.trim();
        if value.is_empty() {
            return Err("a file name is missing".into());
        }
        Ok(value.to_string())
    };
    while at < body.len() {
        let line = body[at];
        at += 1;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(path) = line.strip_prefix(ADD) {
            let mut content = String::new();
            let mut blank = 0;
            while at < body.len() && !header(body[at]) {
                if let Some(text) = body[at].strip_prefix('+') {
                    // Blank lines without a `+` count only inside the file.
                    content.extend(std::iter::repeat_n('\n', blank));
                    blank = 0;
                    content.push_str(text);
                    content.push('\n');
                } else if body[at].is_empty() {
                    blank += 1;
                } else {
                    return Err(format!(
                        "every line of a new file starts with `+`; this one does not: {}",
                        body[at]
                    ));
                }
                at += 1;
            }
            ops.push(Op::Add {
                path: named(path)?,
                content,
            });
        } else if let Some(path) = line.strip_prefix(DELETE) {
            ops.push(Op::Delete { path: named(path)? });
        } else if let Some(path) = line.strip_prefix(UPDATE) {
            let mut to = None;
            if let Some(next) = body.get(at).and_then(|l| l.strip_prefix(MOVE)) {
                to = Some(named(next)?);
                at += 1;
            }
            let mut hunks: Vec<Hunk> = Vec::new();
            let mut hunk = Hunk::default();
            // Empty lines before the next header are spacing, not context.
            let mut spacing = 0;
            while at < body.len() && !header(body[at]) {
                let text = body[at];
                at += 1;
                if text.is_empty() {
                    spacing += 1;
                    continue;
                }
                if !text.starts_with("@@") {
                    for _ in 0..spacing {
                        hunk.old.push(String::new());
                        hunk.new.push(String::new());
                    }
                }
                spacing = 0;
                if text.starts_with("@@") {
                    if hunk != Hunk::default() {
                        hunks.push(std::mem::take(&mut hunk));
                    }
                    hunk.after = anchor(text);
                } else if text.trim_end() == END_OF_FILE {
                    hunk.at_end = true;
                } else if let Some(rest) = text.strip_prefix(' ') {
                    hunk.old.push(rest.into());
                    hunk.new.push(rest.into());
                } else if let Some(rest) = text.strip_prefix('-') {
                    hunk.old.push(rest.into());
                } else if let Some(rest) = text.strip_prefix('+') {
                    hunk.new.push(rest.into());
                } else {
                    return Err(format!(
                        "a line in a change starts with a space, `-`, `+` or `@@`; this one does \
                         not: {text}"
                    ));
                }
            }
            if !hunk.old.is_empty() || !hunk.new.is_empty() {
                hunks.push(hunk);
            }
            if hunks.is_empty() && to.is_none() {
                return Err(format!("`{UPDATE}{path}` changes nothing"));
            }
            ops.push(Op::Update {
                path: named(path)?,
                to,
                hunks,
            });
        } else {
            return Err(format!("unexpected line in the patch: {line}"));
        }
    }
    if ops.is_empty() {
        return Err("the patch names no file".into());
    }
    Ok(ops)
}

fn preview(lines: &[String]) -> String {
    lines
        .iter()
        .take(8)
        .map(|l| format!("{}\n", l.chars().take(200).collect::<String>()))
        .collect()
}

/// Apply the changes to one file's text, and say how loosely any matched.
fn apply(content: &str, hunks: &[Hunk]) -> Result<(String, Option<Loose>), String> {
    let ending = ending_of(content);
    // Each line with its own ending, so untouched ones keep theirs.
    let mut lines: Vec<(String, &str)> = content
        .split_inclusive('\n')
        .map(|full| {
            if let Some(text) = full.strip_suffix("\r\n") {
                (text.to_string(), "\r\n")
            } else if let Some(text) = full.strip_suffix('\n') {
                (text.to_string(), "\n")
            } else {
                (full.to_string(), "")
            }
        })
        .collect();
    let mut cursor = 0;
    let mut loosest = None;
    for (index, hunk) in hunks.iter().enumerate() {
        let number = index + 1;
        let texts: Vec<&str> = lines.iter().map(|l| l.0.as_str()).collect();
        let anchored = match &hunk.after {
            None => None,
            Some(wanted) => {
                let wanted = plain_text(wanted.trim());
                let rest = || texts.iter().enumerate().skip(cursor);
                let found = rest()
                    .find(|(_, l)| plain_text(l.trim()) == wanted)
                    .or_else(|| rest().find(|(_, l)| plain_text(l).contains(&wanted)))
                    .ok_or_else(|| {
                        format!("change {number}: no line `{wanted}` after the one before it")
                    })?;
                Some(found.0)
            }
        };
        let from = anchored.unwrap_or(cursor);
        if hunk.old.is_empty() {
            let at = anchored.map_or(lines.len(), |a| a + 1);
            // A file that ended without a newline still does.
            let mut last_ending = ending;
            if at == lines.len() {
                if let Some(last) = lines.last_mut() {
                    if last.1.is_empty() {
                        last.1 = ending;
                        last_ending = "";
                    }
                }
            }
            let count = hunk.new.len();
            let added = hunk.new.iter().enumerate().map(|(i, text)| {
                let end = if i + 1 == count { last_ending } else { ending };
                (text.clone(), end)
            });
            lines.splice(at..at, added);
            cursor = at + count;
            continue;
        }
        let old: Vec<&str> = hunk.old.iter().map(String::as_str).collect();
        let exact: Vec<usize> = (from..=texts.len().saturating_sub(old.len()))
            .filter(|at| texts.get(*at..at + old.len()) == Some(&old[..]))
            .collect();
        let (mut found, level) = if !exact.is_empty() {
            (exact, None)
        } else {
            let mut loose = (Vec::new(), None);
            for level in [Loose::Spacing, Loose::Indentation] {
                let found = windows(&texts, &old, from, level);
                if !found.is_empty() {
                    loose = (found, Some(level));
                    break;
                }
            }
            loose
        };
        if hunk.at_end {
            let end = texts.len().saturating_sub(old.len());
            if found.contains(&end) {
                found = vec![end];
            }
        }
        let Some(&at) = found.first() else {
            let earlier = !windows(&texts, &old, 0, Loose::Indentation).is_empty();
            let why = if earlier {
                "are above the previous change; list changes in the order they appear"
            } else {
                "were not found; read the file again and copy them exactly"
            };
            return Err(format!(
                "change {number}: these lines {why}:\n{}",
                preview(&hunk.old)
            ));
        };
        if found.len() > 1 && anchored.is_none() {
            let places: Vec<String> = found.iter().take(8).map(|i| (i + 1).to_string()).collect();
            return Err(format!(
                "change {number} matches {} places (lines {}). Add more unchanged lines around \
                 it, or an `@@` line above it.",
                found.len(),
                places.join(", ")
            ));
        }
        let actual: Vec<&str> = texts[at..at + old.len()].to_vec();
        let new: Vec<&str> = hunk.new.iter().map(String::as_str).collect();
        let replacement: Vec<String> = match level {
            None => hunk.new.clone(),
            Some(level) => rewrite(&actual, &old, &new, level).ok_or_else(|| {
                format!(
                    "change {number} matches only if indentation is ignored, and the new lines' \
                     indentation cannot be carried over safely. Copy the lines exactly."
                )
            })?,
        };
        loosest = loosest.max(level);
        // Lines unchanged at either end keep their own endings.
        let was = &lines[at..at + old.len()];
        let same = |(a, b): &(&(String, &str), &String)| a.0 == **b;
        let head = was.iter().zip(&replacement).take_while(same).count();
        let tail = was
            .iter()
            .rev()
            .zip(replacement.iter().rev())
            .take_while(same)
            .count();
        let final_ending = was.last().map_or(ending, |l| l.1);
        let count = replacement.len();
        let added: Vec<(String, &str)> = replacement
            .into_iter()
            .enumerate()
            .map(|(i, text)| {
                let end = if i + 1 == count {
                    final_ending
                } else if i < head && i < was.len() {
                    was[i].1
                } else if count - i <= tail && count - i <= was.len() {
                    was[was.len() - (count - i)].1
                } else {
                    ending
                };
                // Only the file's last line may lack an ending.
                (
                    text,
                    if end.is_empty() && i + 1 != count {
                        ending
                    } else {
                        end
                    },
                )
            })
            .collect();
        lines.splice(at..at + old.len(), added);
        cursor = at + count;
    }
    let out = lines
        .iter()
        .flat_map(|(text, end)| [text.as_str(), end])
        .collect();
    Ok((out, loosest))
}

/// One file as the patch will leave it.
struct File {
    path: PathBuf,
    shown: String,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
    /// Which file's content this is, after a rename.
    from: Option<usize>,
}

fn text_of(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes)
        .ok()
        .filter(|t| !t.contains('\0'))
}

struct Plan<'a> {
    ctx: &'a ToolContext,
    files: Vec<File>,
}

impl Plan<'_> {
    fn open(&mut self, shown: &str) -> Result<usize, ToolError> {
        let path = self.ctx.resolve(shown)?.path;
        if let Some(index) = self.files.iter().position(|f| f.path == path) {
            return Ok(index);
        }
        let fail = |e: std::io::Error| ToolError::Failed(format!("{shown}: {e}"));
        let before = match std::fs::metadata(&path) {
            Ok(meta) if !meta.is_file() => {
                return Err(ToolError::Failed(format!("{shown} is not a file")))
            }
            Ok(meta) if meta.len() > MAX_FILE_BYTES => {
                return Err(ToolError::Failed(format!("{shown} is too large to patch")))
            }
            Ok(_) => Some(std::fs::read(&path).map_err(fail)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(fail(e)),
        };
        self.files.push(File {
            path,
            shown: shown.to_string(),
            after: before.clone(),
            before,
            from: None,
        });
        Ok(self.files.len() - 1)
    }

    /// Refuse to touch a file that changed since the agent read it.
    fn fresh(&self, index: usize) -> Result<(), ToolError> {
        let file = &self.files[index];
        match file.before.as_deref().and_then(text_of) {
            Some(text) => guard(self.ctx, &file.path, &file.shown, text, false),
            None => Ok(()),
        }
    }

    fn missing(&self, index: usize) -> ToolError {
        ToolError::Failed(format!("{} does not exist", self.files[index].shown))
    }

    fn taken(&self, index: usize, instead: &str) -> ToolError {
        ToolError::Failed(format!(
            "{} already exists{instead}",
            self.files[index].shown
        ))
    }

    /// Work out what one operation does, returning a note about loose matches.
    fn take(&mut self, op: &Op) -> Result<Option<String>, ToolError> {
        match op {
            Op::Add { path, content } => {
                let index = self.open(path)?;
                if self.files[index].after.is_some() {
                    return Err(self.taken(index, "; use `*** Update File:` to change it"));
                }
                self.files[index].after = Some(content.clone().into_bytes());
                Ok(None)
            }
            Op::Delete { path } => {
                not_a_link(self.ctx, path)?;
                let index = self.open(path)?;
                if self.files[index].after.is_none() {
                    return Err(self.missing(index));
                }
                self.fresh(index)?;
                self.files[index].after = None;
                Ok(None)
            }
            Op::Update { path, to, hunks } => {
                if to.is_some() {
                    not_a_link(self.ctx, path)?;
                }
                let index = self.open(path)?;
                let Some(mut content) = self.files[index].after.clone() else {
                    return Err(self.missing(index));
                };
                let mut note = None;
                if !hunks.is_empty() {
                    self.fresh(index)?;
                    let text = text_of(&content).ok_or_else(|| {
                        ToolError::Failed(format!("{path} is not a UTF-8 text file"))
                    })?;
                    let (after, loose) = apply(text, hunks)
                        .map_err(|why| ToolError::Failed(format!("{path}: {why}")))?;
                    note = loose
                        .map(|l| format!("{path}: not an exact match ({} differed)", l.name()));
                    content = after.into_bytes();
                }
                match to {
                    None => self.files[index].after = Some(content),
                    Some(to) => {
                        let target = self.open(to)?;
                        if self.files[target].after.is_some() {
                            return Err(self.taken(target, ""));
                        }
                        self.files[target].after = Some(content);
                        self.files[target].from = Some(self.files[index].from.unwrap_or(index));
                        self.files[index].after = None;
                        self.files[index].from = None;
                    }
                }
                Ok(note)
            }
        }
    }

    /// Write everything, or put back what was written if something fails.
    fn commit(&self) -> Result<(), ToolError> {
        let changed = |f: &&File| f.before != f.after;
        // New content first, so a rename never has a moment with neither file.
        let writes = self
            .files
            .iter()
            .filter(changed)
            .filter(|f| f.after.is_some());
        let removals = self
            .files
            .iter()
            .filter(changed)
            .filter(|f| f.after.is_none());
        let mut done: Vec<&File> = Vec::new();
        let result = writes.chain(removals).try_for_each(|file| {
            done.push(file);
            match &file.after {
                Some(content) => {
                    write_atomic(&file.path, content)?;
                    // A renamed script stays executable.
                    if let Some(from) = file.from {
                        if let Ok(meta) = std::fs::metadata(&self.files[from].path) {
                            let _ = std::fs::set_permissions(&file.path, meta.permissions());
                        }
                    }
                    Ok(())
                }
                None => std::fs::remove_file(&file.path)
                    .map_err(|e| ToolError::Failed(format!("{}: {e}", file.shown))),
            }
        });
        let Err(error) = result else {
            return Ok(());
        };
        let restored = done.iter().rev().all(|file| match &file.before {
            Some(content) => write_atomic(&file.path, content).is_ok(),
            None => std::fs::remove_file(&file.path).is_ok() || !file.path.exists(),
        });
        let state = if restored {
            "Nothing was changed."
        } else {
            "Some files could not be put back; check them."
        };
        Err(ToolError::Failed(format!("{error}. {state}")))
    }

    /// Tell the session what it now knows, and describe what changed.
    fn finish(&self) -> Vec<Change> {
        let mut changes = Vec::new();
        for (index, file) in self.files.iter().enumerate() {
            let before = file.before.as_deref().and_then(text_of).unwrap_or("");
            let after = file.after.as_deref().and_then(text_of);
            if let Some(from) = file.from {
                let origin = &self.files[from];
                self.ctx
                    .session
                    .files
                    .moved(&origin.path, &file.path, after);
                let was = origin.before.as_deref().and_then(text_of).unwrap_or("");
                let mut renamed = change(&file.shown, "renamed", was, after.unwrap_or(""));
                renamed.from = Some(origin.shown.clone());
                changes.push(renamed);
                continue;
            }
            if file.before == file.after {
                continue;
            }
            let renamed_away = self.files.iter().any(|f| f.from == Some(index));
            let kind = match (&file.before, &file.after) {
                (_, None) if renamed_away => continue,
                (None, _) => "created",
                (_, None) => "deleted",
                _ => "modified",
            };
            match (kind, after) {
                ("created", Some(text)) => self.ctx.session.files.saw(&file.path, text, true),
                ("modified", Some(text)) => self.ctx.session.files.edited(&file.path, text),
                _ => self.ctx.session.files.forget(&file.path),
            }
            changes.push(change(&file.shown, kind, before, after.unwrap_or("")));
        }
        changes
    }
}

/// The files a patch names, for titles and for the record of what changed.
pub fn patched_files(patch: &str) -> Vec<String> {
    patch
        .lines()
        .filter_map(|line| {
            [ADD, DELETE, UPDATE, MOVE]
                .iter()
                .find_map(|marker| line.strip_prefix(marker))
        })
        .map(|name| name.trim().to_string())
        .collect()
}

pub struct ApplyPatch;

fn patch_of(input: &Value) -> Result<Vec<Op>, ToolError> {
    let patch = input["patch"]
        .as_str()
        .ok_or_else(|| ToolError::Invalid("missing `patch`".into()))?;
    parse(patch).map_err(ToolError::Invalid)
}

#[async_trait]
impl Tool for ApplyPatch {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "apply_patch".into(),
            description: "Change several files at once, and rename files; all of it applies or \
                none. Format:\n*** Begin Patch\n*** Update File: src/a.rs\n*** Move to: src/b.rs  \
                (only to rename)\n@@ fn main() {  (optional: a line above the change)\n \
                unchanged line\n-old line\n+new line\n*** Add File: notes.txt\n+first line\n*** \
                Delete File: old.txt\n*** End Patch"
                .into(),
            schema: json!({"type": "object", "properties": {"patch": {"type": "string"}},
                           "required": ["patch"]}),
        }
    }

    fn mutates(&self) -> bool {
        true
    }

    fn title(&self, input: &Value) -> String {
        let files = patched_files(input["patch"].as_str().unwrap_or(""));
        match files.len() {
            0 => "Apply patch".into(),
            1 | 2 => format!("Patch {}", files.join(", ")),
            n => format!("Patch {n} files"),
        }
    }

    fn actions(&self, input: &Value, ctx: &ToolContext) -> Result<Vec<Action>, ToolError> {
        patch_of(input)?
            .iter()
            .map(|op| {
                Ok(match op {
                    Op::Add { path, .. } => {
                        let r = ctx.resolve(path)?;
                        Action::Write {
                            path: r.path,
                            inside: r.inside,
                        }
                    }
                    Op::Delete { path } => {
                        let r = ctx.resolve(path)?;
                        Action::Delete {
                            path: r.path,
                            inside: r.inside,
                        }
                    }
                    Op::Update { path, to: None, .. } => {
                        let r = ctx.resolve(path)?;
                        Action::Write {
                            path: r.path,
                            inside: r.inside,
                        }
                    }
                    Op::Update {
                        path, to: Some(to), ..
                    } => {
                        let (from, to) = (ctx.resolve(path)?, ctx.resolve(to)?);
                        Action::Move {
                            inside: from.inside && to.inside,
                            from: from.path,
                            to: to.path,
                        }
                    }
                })
            })
            .collect()
    }

    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let ops = patch_of(&input)?;
        let mut plan = Plan {
            ctx,
            files: Vec::new(),
        };
        let mut notes = Vec::new();
        for op in &ops {
            notes.extend(plan.take(op)?);
        }
        if plan.files.iter().all(|f| f.before == f.after) {
            return Err(ToolError::Failed("the patch changes nothing".into()));
        }
        plan.commit()?;
        let changes = plan.finish();
        let mut content = String::from("Done:");
        for change in &changes {
            content.push_str(&match &change.from {
                Some(from) => format!("\nrenamed {from} to {}", change.path),
                None => format!("\n{} {}", change.kind, change.path),
            });
        }
        for note in notes {
            content.push_str(&format!("\n{note}; check the result."));
        }
        Ok(ToolOutput {
            content,
            changes,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hunks(patch: &str) -> Vec<Hunk> {
        match parse(&format!("{BEGIN}\n{UPDATE}f\n{patch}\n{END}"))
            .unwrap()
            .remove(0)
        {
            Op::Update { hunks, .. } => hunks,
            other => panic!("{other:?}"),
        }
    }

    fn patched(content: &str, patch: &str) -> String {
        apply(content, &hunks(patch)).unwrap().0
    }

    fn refusal(content: &str, patch: &str) -> String {
        apply(content, &hunks(patch)).unwrap_err()
    }

    #[test]
    fn a_patch_is_read_into_operations() {
        let ops = parse(
            "```\n*** Begin Patch\n*** Add File: a\n+one\n\n+three\n\n*** Delete File: b\n*** \
             Update File: c\n*** Move to: d\n*** End Patch\n```",
        )
        .unwrap();
        assert_eq!(
            ops,
            vec![
                Op::Add {
                    path: "a".into(),
                    content: "one\n\nthree\n".into()
                },
                Op::Delete { path: "b".into() },
                Op::Update {
                    path: "c".into(),
                    to: Some("d".into()),
                    hunks: vec![]
                },
            ]
        );
    }

    #[test]
    fn broken_patches_are_refused() {
        for broken in [
            "*** Update File: a\n*** End Patch",
            "*** Begin Patch\n*** Update File: a\n-x\n+y",
            "*** Begin Patch\n*** End Patch",
            "*** Begin Patch\n*** Update File: a\n*** End Patch",
            "*** Begin Patch\n*** Update File: a\nx\n*** End Patch",
            "*** Begin Patch\n*** Add File: a\nx\n*** End Patch",
            "*** Begin Patch\nhello\n*** End Patch",
        ] {
            assert!(parse(broken).is_err(), "{broken}");
        }
    }

    #[test]
    fn changes_apply_in_order_with_context() {
        let file = "fn a() {\n    one();\n}\n\nfn b() {\n    one();\n}\n";
        assert_eq!(
            patched(file, "@@ fn b() {\n-    one();\n+    two();"),
            "fn a() {\n    one();\n}\n\nfn b() {\n    two();\n}\n"
        );
        assert_eq!(
            patched(
                file,
                " fn a() {\n-    one();\n+    zero();\n@@\n fn b() {\n-    one();\n+    two();"
            ),
            "fn a() {\n    zero();\n}\n\nfn b() {\n    two();\n}\n"
        );
        // Unified-diff line numbers are ignored.
        assert_eq!(
            patched(file, "@@ -5,3 +5,3 @@ fn b() {\n-    one();\n+    two();"),
            patched(file, "@@ fn b() {\n-    one();\n+    two();")
        );
    }

    #[test]
    fn an_unclear_or_missing_place_is_refused() {
        let file = "x\ny\nx\ny\n";
        assert!(refusal(file, "-x\n+z").contains("matches 2 places (lines 1, 3)"));
        assert!(refusal(file, "-q\n+z").contains("were not found"));
        assert!(refusal("a\nb\n", "-b\n+B\n@@\n-a\n+A").contains("above the previous change"));
        assert!(refusal(file, "@@ nowhere\n-x\n+z").contains("no line `nowhere`"));
    }

    #[test]
    fn lines_can_be_added_at_a_place_or_at_the_end() {
        assert_eq!(patched("a\nb\n", "@@ a\n+new"), "a\nnew\nb\n");
        assert_eq!(patched("a\nb\n", "+c"), "a\nb\nc\n");
        assert_eq!(patched("a\nb", "+c"), "a\nb\nc");
        assert_eq!(patched("", "+c"), "c\n");
        assert_eq!(patched("x\ny\nx\n", "-x\n+z\n*** End of File"), "x\ny\nz\n");
    }

    #[test]
    fn endings_and_indentation_follow_the_file() {
        assert_eq!(
            patched("a\r\nb\r\nc\r\n", " a\n-b\n+B\n c"),
            "a\r\nB\r\nc\r\n"
        );
        assert_eq!(patched("a\r\nb\nc\n", " a\n-b\n+B\n c"), "a\r\nB\nc\n");
        assert_eq!(patched("a\nb", "-b\n+B"), "a\nB");
        let file = "impl X {\n    fn a() {\n        go();\n    }\n}\n";
        let out = apply(file, &hunks(" fn a() {\n-    go();\n+    stop();\n }")).unwrap();
        assert_eq!(out.0, "impl X {\n    fn a() {\n        stop();\n    }\n}\n");
        assert_eq!(out.1, Some(Loose::Indentation));
    }
}
