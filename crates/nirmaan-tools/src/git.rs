//! The `git` tool looks at the repository; `git_write` changes it. Neither can
//! force a push, skip hooks or throw work away unasked.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use async_trait::async_trait;
use nirmaan_checkpoint::is_secret;
use nirmaan_core::ToolSpec;
use nirmaan_permissions::{is_sensitive, Action};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::fs::{change, read_text};
use crate::shell::{capture, Ran};
use crate::{guard, parse, secrets, Tool, ToolContext, ToolError, ToolOutput};

const LIMIT: Duration = Duration::from_secs(120);

/// `git` in `root`, which never waits for a person and takes no repository,
/// index or editor from the environment. With `hooks`, the repository's own
/// hooks run, as they should when something is being changed. Without it, a
/// command that only looks runs none and writes nothing.
fn command(root: &Path, secrets: &[String], hooks: bool) -> Command {
    let mut command = Command::new("git");
    let (key, value) = guard::BARE;
    command.current_dir(root).args([
        "-c",
        &format!("{key}={value}"),
        "-c",
        "core.quotepath=false",
        "-c",
        "color.ui=false",
        "-c",
        "core.fsmonitor=false",
        // Checking signatures would run whatever program the repository names.
        "-c",
        "log.showSignature=false",
    ]);
    if !hooks {
        command.args(["-c", "core.hooksPath=/dev/null"]);
        command.env("GIT_OPTIONAL_LOCKS", "0");
    }
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_NAMESPACE",
        "GIT_OBJECT_DIRECTORY",
    ] {
        command.env_remove(name);
    }
    for name in secrets {
        command.env_remove(name);
    }
    command.envs([
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_PAGER", "cat"),
        ("PAGER", "cat"),
        ("GIT_EDITOR", "true"),
        ("GIT_SEQUENCE_EDITOR", "true"),
        ("GIT_LITERAL_PATHSPECS", "1"),
        ("LC_ALL", "C"),
    ]);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
}

/// A quick question to git, answered now.
fn query(root: &Path, args: &[&str]) -> Result<String, String> {
    guard::check(root)?;
    let out = command(root, &[], false)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "git is not installed".into(),
            _ => e.to_string(),
        })?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(secrets::hide_in_addresses(
            String::from_utf8_lossy(&out.stderr).trim(),
        ))
    }
}

/// Whether `dir` is inside a git repository.
pub fn repository(dir: &Path) -> bool {
    dir.ancestors().any(|d| d.join(".git").exists())
}

/// The checked-out branch.
pub fn current_branch(root: &Path) -> Option<String> {
    let name = query(root, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok()?;
    Some(name.trim().to_string()).filter(|n| !n.is_empty() && !n.starts_with(['-', '+']))
}

/// Whether the repository around `root` has a remote on GitHub (or a GitHub
/// Enterprise server, which keeps "github" in its address).
pub fn github_remote(root: &Path) -> bool {
    repository(root)
        && query(root, &["remote", "--verbose"])
            .is_ok_and(|list| list.to_ascii_lowercase().contains("github"))
}

/// Files with changes not yet committed, relative to `root`.
pub fn uncommitted(root: &Path) -> Vec<String> {
    changed_files(root, &["."], None).unwrap_or_default()
}

fn names(listing: &str) -> impl Iterator<Item = String> + '_ {
    listing
        .split('\0')
        .filter(|n| !n.is_empty())
        .map(str::to_string)
}

fn has_commits(root: &Path) -> bool {
    query(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_ok()
}

/// Files under `paths` that differ from the last commit or are new. `filter`
/// is a `--diff-filter`, which also leaves new files out.
fn changed_files(root: &Path, paths: &[&str], filter: Option<&str>) -> Result<Vec<String>, String> {
    let filter_flag = filter.map(|f| format!("--diff-filter={f}"));
    let mut args = if has_commits(root) {
        let mut args = vec!["diff", "--name-only", "-z", "--relative", "--no-renames"];
        args.extend(filter_flag.as_deref());
        args.push("HEAD");
        args
    } else {
        vec!["ls-files", "-z", "--cached"]
    };
    args.push("--");
    args.extend(paths);
    let mut found: Vec<String> = names(&query(root, &args)?).collect();
    if filter.is_none() {
        let mut args = vec!["ls-files", "-z", "--others", "--exclude-standard", "--"];
        args.extend(paths);
        found.extend(names(&query(root, &args)?));
    }
    found.sort();
    found.dedup();
    Ok(found)
}

fn failed(ran: &Ran) -> ToolError {
    let text = match ran.stderr.trim() {
        "" => ran.stdout.trim(),
        text => text,
    };
    ToolError::Failed(secrets::hide_in_addresses(text))
}

async fn run(
    ctx: &ToolContext,
    args: &[&str],
    input: Option<&str>,
    hooks: bool,
) -> Result<Ran, ToolError> {
    let root = ctx.workspace()?.root();
    guard::check(root).map_err(ToolError::Failed)?;
    let mut git = command(root, &ctx.secret_envs, hooks);
    git.args(args);
    capture(git, input, LIMIT, &ctx.cancel).await
}

/// What a command that only looks printed.
async fn look(ctx: &ToolContext, args: &[&str]) -> Result<String, ToolError> {
    printed(run(ctx, args, None, false).await?)
}

/// What a command that changes the repository printed.
async fn act(ctx: &ToolContext, args: &[&str]) -> Result<String, ToolError> {
    printed(run(ctx, args, None, true).await?)
}

fn printed(ran: Ran) -> Result<String, ToolError> {
    if ran.success {
        Ok(secrets::hide_in_addresses(&ran.stdout))
    } else {
        Err(failed(&ran))
    }
}

/// A path the model gave, as git should be given it: inside the workspace and
/// relative to it.
fn inside(ctx: &ToolContext, path: &str) -> Result<(String, PathBuf), ToolError> {
    let resolved = ctx.resolve(path)?;
    if !resolved.inside {
        return Err(ToolError::Failed(format!("{path} is outside the project")));
    }
    let relative = resolved
        .path
        .strip_prefix(ctx.workspace()?.root())
        .unwrap_or(&resolved.path);
    let relative = relative.to_string_lossy().replace('\\', "/");
    let relative = if relative.is_empty() {
        ".".into()
    } else {
        relative
    };
    Ok((relative, resolved.path))
}

/// A revision, which must not be able to pass for an option or name a file.
fn revision(rev: &str) -> Result<&str, ToolError> {
    let odd = rev.is_empty()
        || rev.starts_with('-')
        || rev
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == ':');
    if odd {
        return Err(ToolError::Invalid(format!("`{rev}` is not a revision")));
    }
    Ok(rev)
}

/// New files, which a diff against the last commit does not show.
fn new_files(listing: &str) -> String {
    let total = listing.lines().count();
    if total == 0 {
        return String::new();
    }
    let shown: Vec<&str> = listing.lines().take(30).collect();
    let mut out = format!("\nNew files, not in the diff:\n{}", shown.join("\n"));
    if total > shown.len() {
        out.push_str(&format!("\nand {} more", total - shown.len()));
    }
    out
}

/// The installed git, for the health check.
pub fn version() -> Option<String> {
    // Asking for the version reads no repository, wherever this is run from.
    let out = command(Path::new("."), &[], false)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// What `/git` shows: the branch, what is not committed and the latest commits.
pub fn overview(root: &Path) -> Result<String, String> {
    const MOST: usize = 20;
    if !repository(root) {
        return Err("This project is not a git repository.".into());
    }
    let status = query(root, &["status", "--short", "--branch", "--", "."])?;
    let mut lines = status.lines();
    let branch = lines.next().unwrap_or_default().trim_start_matches("## ");
    let changed: Vec<&str> = lines.collect();
    let mut out = format!("Branch: {branch}\n");
    if changed.is_empty() {
        out.push_str("Nothing to commit.\n");
    } else {
        out.push_str(&format!("Not committed ({}):\n", changed.len()));
        for line in changed.iter().take(MOST) {
            out.push_str(&format!("  {line}\n"));
        }
        if changed.len() > MOST {
            out.push_str(&format!("  and {} more\n", changed.len() - MOST));
        }
    }
    if has_commits(root) {
        let log = ["log", "--date=short", "--format=  %h %ad %s", "-n", "5"];
        out.push_str(&format!("Latest commits:\n{}", query(root, &log)?));
    }
    Ok(out)
}

/// Everything not committed, as a patch with new files named. Empty when there
/// is nothing.
pub fn pending_diff(root: &Path) -> Result<String, String> {
    if !repository(root) {
        return Err("This project is not a git repository.".into());
    }
    let mut text = String::new();
    let mut listing = vec!["ls-files", "--others", "--exclude-standard"];
    if has_commits(root) {
        let diff = [
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--stat",
            "--patch",
            "HEAD",
            "--",
            ".",
        ];
        text = hide_secret_files(&query(root, &diff)?, None);
    } else {
        listing.push("--cached");
    }
    listing.extend(["--", "."]);
    text.push_str(&new_files(&query(root, &listing)?));
    Ok(text)
}

/// Leave credential files out of a patch, unless one was asked for by name.
fn hide_secret_files(patch: &str, asked: Option<&str>) -> String {
    let secret = |name: &str| {
        (is_secret(name) || is_sensitive(Path::new(name)))
            && !asked.is_some_and(|a| Path::new(name).ends_with(a))
    };
    let mut out = String::new();
    let mut hiding = false;
    for line in patch.split_inclusive('\n') {
        let header = line.trim_end();
        let named: Option<Vec<&str>> = if let Some(rest) = header.strip_prefix("diff --git a/") {
            Some(rest.split(" b/").collect())
        } else {
            header
                .strip_prefix("diff --cc ")
                .or_else(|| header.strip_prefix("diff --combined "))
                .map(|name| vec![name])
        };
        if let Some(named) = named {
            hiding = named.iter().any(|n| secret(n));
            out.push_str(line);
            if hiding {
                out.push_str("(a credential file; not shown)\n");
            }
        } else if !hiding {
            out.push_str(line);
        }
    }
    out
}

#[derive(Deserialize)]
struct Look {
    action: String,
    path: Option<String>,
    rev: Option<String>,
    #[serde(default)]
    staged: bool,
    limit: Option<usize>,
    start: Option<usize>,
}

pub struct Git;

#[async_trait]
impl Tool for Git {
    fn parallel(&self) -> bool {
        true
    }

    fn offered(&self, ctx: &ToolContext) -> bool {
        ctx.workspace.as_ref().is_some_and(|w| repository(w.root()))
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "git".into(),
            description: "Look at the repository. status; diff (uncommitted changes, or `staged`, \
                or against `rev` such as main...HEAD); log; show (a commit); file (`path` as it was \
                at `rev`); blame; branches."
                .into(),
            schema: json!({"type": "object", "required": ["action"], "properties": {
                "action": {"type": "string",
                    "enum": ["status", "diff", "log", "show", "file", "blame", "branches"]},
                "path": {"type": "string"}, "rev": {"type": "string"},
                "staged": {"type": "boolean"}, "limit": {"type": "integer"},
                "start": {"type": "integer", "description": "first line for blame"}
            }}),
        }
    }

    fn title(&self, input: &Value) -> String {
        let text = |key: &str| input[key].as_str().unwrap_or("");
        format!(
            "Git {}",
            [text("action"), text("rev"), text("path")]
                .iter()
                .filter(|t| !t.is_empty())
                .copied()
                .collect::<Vec<_>>()
                .join(" ")
        )
    }

    fn actions(&self, input: &Value, ctx: &ToolContext) -> Result<Vec<Action>, ToolError> {
        let mut actions = vec![Action::Read {
            path: ctx.workspace()?.root().to_path_buf(),
            inside: true,
        }];
        // Naming a credential file asks, as reading it would.
        if let Some(path) = input["path"].as_str().filter(|p| !p.is_empty()) {
            let resolved = ctx.resolve(path)?;
            actions.push(Action::Read {
                path: resolved.path,
                inside: resolved.inside,
            });
        }
        Ok(actions)
    }

    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let i: Look = parse(&input)?;
        let path = match i.path.as_deref().filter(|p| !p.is_empty()) {
            Some(path) => Some(inside(ctx, path)?.0),
            None => None,
        };
        let path = path.as_deref();
        let under = path.unwrap_or(".");
        let rev = i
            .rev
            .as_deref()
            .filter(|r| !r.is_empty())
            .map(revision)
            .transpose()?;
        let named = |what: &str| {
            path.filter(|p| *p != ".")
                .ok_or_else(|| ToolError::Invalid(format!("`{what}` needs a `path`")))
        };
        let text = match i.action.as_str() {
            "status" => {
                let mut text = look(ctx, &["status", "--short", "--branch", "--", under]).await?;
                for (file, doing) in [
                    ("MERGE_HEAD", "a merge"),
                    ("REBASE_HEAD", "a rebase"),
                    ("CHERRY_PICK_HEAD", "a cherry-pick"),
                    ("REVERT_HEAD", "a revert"),
                ] {
                    if run(
                        ctx,
                        &["rev-parse", "--verify", "--quiet", file],
                        None,
                        false,
                    )
                    .await?
                    .success
                    {
                        text.push_str(&format!("In the middle of {doing}.\n"));
                    }
                }
                if text.lines().count() <= 1 {
                    text.push_str("Nothing to commit.\n");
                }
                text
            }
            "diff" => {
                let mut args = vec![
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--stat",
                    "--patch",
                ];
                if i.staged {
                    args.push("--cached");
                }
                let uncommitted = !i.staged && rev.is_none();
                let committed = has_commits(ctx.workspace()?.root());
                // Against the last commit, so staged changes are included.
                args.extend(rev.or((uncommitted && committed).then_some("HEAD")));
                args.extend(["--", under]);
                let mut text = hide_secret_files(&look(ctx, &args).await?, path);
                if uncommitted {
                    let mut args = vec!["ls-files", "--others", "--exclude-standard"];
                    if !committed {
                        args.push("--cached");
                    }
                    args.extend(["--", under]);
                    text.push_str(&new_files(&look(ctx, &args).await?));
                }
                if text.trim().is_empty() {
                    "No changes.".into()
                } else {
                    text
                }
            }
            "log" => {
                let count = i.limit.unwrap_or(15).clamp(1, 100).to_string();
                let mut args = vec![
                    "log",
                    "--date=short",
                    "--format=%h %ad %an: %s%d",
                    "-n",
                    &count,
                ];
                args.extend(rev);
                args.extend(["--", under]);
                look(ctx, &args).await?
            }
            "show" => {
                let args = [
                    "show",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--stat",
                    "--patch",
                    "--date=iso",
                    "--format=commit %H%nAuthor: %an%nDate: %ad%n%n%B",
                    rev.unwrap_or("HEAD"),
                    "--",
                    under,
                ];
                hide_secret_files(&look(ctx, &args).await?, path)
            }
            "file" => {
                let spec = format!("{}:./{}", rev.unwrap_or("HEAD"), named("file")?);
                let text = look(ctx, &["show", "--no-textconv", &spec]).await?;
                if text.contains('\0') {
                    return Err(ToolError::Failed("that is not a text file".into()));
                }
                text
            }
            "blame" => {
                let lines = format!(
                    "{},+{}",
                    i.start.unwrap_or(1).max(1),
                    i.limit.unwrap_or(200).clamp(1, 1_000)
                );
                let mut args = vec!["blame", "--no-textconv", "--date=short", "-L", &lines];
                args.extend(rev);
                args.extend(["--", named("blame")?]);
                look(ctx, &args).await?
            }
            "branches" => look(ctx, &["branch", "--all", "--verbose"]).await?,
            other => {
                return Err(ToolError::Invalid(format!(
                    "unknown action `{other}` (to change the repository, use git_write)"
                )))
            }
        };
        Ok(ToolOutput::text(text))
    }
}

#[derive(Deserialize)]
struct Write {
    action: String,
    #[serde(default)]
    paths: Vec<String>,
    message: Option<String>,
    branch: Option<String>,
    #[serde(default)]
    create: bool,
    remote: Option<String>,
}

impl Write {
    fn of(input: &Value) -> Result<Self, ToolError> {
        parse(input)
    }

    /// The paths, which must name files or folders rather than everything.
    fn named(&self, ctx: &ToolContext) -> Result<Vec<String>, ToolError> {
        self.paths
            .iter()
            .map(|p| {
                let (relative, _) = inside(ctx, p)?;
                if relative == "." {
                    return Err(ToolError::Invalid(
                        "name the files or folders; the whole project at once is not allowed"
                            .into(),
                    ));
                }
                Ok(relative)
            })
            .collect()
    }

    fn some_paths(&self, ctx: &ToolContext) -> Result<Vec<String>, ToolError> {
        let paths = self.named(ctx)?;
        if paths.is_empty() {
            return Err(ToolError::Invalid(format!(
                "`{}` needs `paths`",
                self.action
            )));
        }
        Ok(paths)
    }

    fn message(&self) -> Result<&str, ToolError> {
        self.message
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .ok_or_else(|| ToolError::Invalid("`commit` needs a `message`".into()))
    }

    /// A branch name that git accepts and that cannot pass for an option or a
    /// forced refspec.
    fn branch(&self, root: &Path) -> Result<&str, ToolError> {
        let name = self.branch.as_deref().unwrap_or("").trim();
        if name.is_empty() {
            return Err(ToolError::Invalid(format!(
                "`{}` needs a `branch`",
                self.action
            )));
        }
        if name.starts_with(['-', '+'])
            || query(root, &["check-ref-format", "--branch", name]).is_err()
        {
            return Err(ToolError::Invalid(format!("`{name}` is not a branch name")));
        }
        Ok(name)
    }
}

/// What a push would send, and where.
struct Push {
    remote: String,
    branch: String,
    target: String,
    /// The commits not yet there, as arguments to `git log`.
    range: Vec<String>,
    commits: usize,
    url: String,
    set_upstream: bool,
}

fn plan_push(root: &Path, asked: Option<&str>) -> Result<Push, String> {
    let branch = query(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .map_err(|_| "not on a branch, so there is nothing to push".to_string())?
        .trim()
        .to_string();
    let setting = |name: &str| {
        query(root, &["config", "--get", name])
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let upstream = setting(&format!("branch.{branch}.remote")).filter(|r| r != ".");
    let remotes: Vec<String> = query(root, &["remote"])?
        .lines()
        .map(str::to_string)
        .collect();
    let remote = match asked.filter(|a| !a.is_empty()) {
        Some(asked) => asked.to_string(),
        None => match &upstream {
            Some(upstream) => upstream.clone(),
            None if remotes.iter().any(|r| r == "origin") => "origin".into(),
            None if remotes.len() == 1 => remotes[0].clone(),
            None => return Err("say which remote to push to".into()),
        },
    };
    // Only a configured remote, so it cannot be an option or a stray address.
    if !remotes.contains(&remote) || remote.starts_with('-') {
        return Err(format!("there is no remote called `{remote}`"));
    }
    let target = setting(&format!("branch.{branch}.merge"))
        .filter(|_| upstream.as_deref() == Some(remote.as_str()))
        .and_then(|m| m.strip_prefix("refs/heads/").map(str::to_string))
        .unwrap_or_else(|| branch.clone());
    if [&branch, &target].iter().any(|n| n.starts_with(['-', '+'])) {
        return Err("a branch with that name cannot be pushed safely; push it by hand".into());
    }
    let tracking = format!("refs/remotes/{remote}/{target}");
    let range = if query(root, &["rev-parse", "--verify", "--quiet", &tracking]).is_ok() {
        vec![format!("{tracking}..HEAD")]
    } else {
        vec!["HEAD".into(), "--not".into(), format!("--remotes={remote}")]
    };
    let mut args = vec!["rev-list", "--count"];
    args.extend(range.iter().map(String::as_str));
    let commits: usize = query(root, &args)?.trim().parse().unwrap_or(0);
    // A new branch at an already pushed commit still has to be created.
    if commits == 0 && query(root, &["rev-parse", "--verify", "--quiet", &tracking]).is_ok() {
        return Err(format!("{remote} already has everything on {branch}"));
    }
    let url = query(root, &["remote", "get-url", "--push", &remote])?;
    Ok(Push {
        url: secrets::hide_in_addresses(url.trim()),
        set_upstream: upstream.is_none(),
        remote,
        branch,
        target,
        range,
        commits,
    })
}

impl Push {
    fn describe(&self) -> String {
        let main = matches!(self.target.as_str(), "main" | "master");
        format!(
            "Push {} commit{} on `{}` to {} `{}`{}\n{}",
            self.commits,
            if self.commits == 1 { "" } else { "s" },
            self.branch,
            self.remote,
            self.target,
            if main { ", the main branch" } else { "" },
            self.url
        )
    }
}

/// Refuse to put a credential into history or send one out.
fn inspect(ctx: &ToolContext, files: &[String], patch: &str, doing: &str) -> Result<(), ToolError> {
    let refuse = |why: String| {
        Err(ToolError::Failed(format!(
            "{why}, so nothing was {doing}. Remove it (or ignore the file), or ask the user to do \
             this by hand."
        )))
    };
    if let Some(name) = files.iter().find(|f| is_secret(f)) {
        return refuse(format!("`{name}` looks like a credential file"));
    }
    let added: String = patch
        .lines()
        .filter(|l| l.starts_with('+') && !l.starts_with("+++ "))
        .flat_map(|l| [&l[1..], "\n"])
        .collect();
    if let Some(what) = secrets::find(&added) {
        return refuse(format!("the changes contain what looks like {what}"));
    }
    if ctx.redact(added.clone()) != added {
        return refuse("the changes contain one of your API keys".into());
    }
    Ok(())
}

async fn commit(ctx: &ToolContext, i: &Write) -> Result<String, ToolError> {
    let root = ctx.workspace()?.root();
    let message = i.message()?;
    let paths = i.named(ctx)?;
    let specs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let (files, mut patch) = if specs.is_empty() {
        let files: Vec<String> =
            names(&look(ctx, &["diff", "--cached", "--name-only", "-z"]).await?).collect();
        if files.is_empty() {
            let waiting = uncommitted(root);
            return Err(ToolError::Failed(format!(
                "nothing is staged. Give `paths` to commit. Files with changes: {}",
                if waiting.is_empty() {
                    "none".into()
                } else {
                    waiting.join(", ")
                }
            )));
        }
        let patch = look(
            ctx,
            &["diff", "--cached", "--no-ext-diff", "--no-textconv", "-U0"],
        )
        .await?;
        (files, patch)
    } else {
        let files = changed_files(root, &specs, None).map_err(ToolError::Failed)?;
        if files.is_empty() {
            return Err(ToolError::Failed(
                "there are no changes in those paths".into(),
            ));
        }
        let mut patch = String::new();
        if has_commits(root) {
            let mut args = vec![
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "-U0",
                "HEAD",
                "--",
            ];
            args.extend(&specs);
            patch = look(ctx, &args).await?;
        }
        (files, patch)
    };
    // New files are not in a diff against HEAD.
    if !specs.is_empty() {
        let mut args = vec!["ls-files", "-z", "--others", "--exclude-standard", "--"];
        args.extend(&specs);
        if !has_commits(root) {
            args.insert(2, "--cached");
        }
        for name in names(&look(ctx, &args).await?) {
            if let Ok(text) = read_text(&root.join(name)) {
                for line in text.lines() {
                    patch.push_str(&format!("\n+{line}"));
                }
            }
        }
    }
    inspect(ctx, &files, &patch, "committed")?;
    let mut args = vec!["commit", "-F", "-"];
    if !specs.is_empty() {
        let mut add = vec!["add", "--"];
        add.extend(&specs);
        act(ctx, &add).await?;
        // Only these paths, whatever else the user had staged.
        args.push("--");
        args.extend(&specs);
    }
    let ran = run(ctx, &args, Some(message), true).await?;
    if !ran.success {
        return Err(failed(&ran));
    }
    look(ctx, &["log", "-1", "--stat", "--format=Committed %h: %s"]).await
}

async fn push(ctx: &ToolContext, i: &Write) -> Result<String, ToolError> {
    let root = ctx.workspace()?.root();
    let plan = plan_push(root, i.remote.as_deref()).map_err(ToolError::Failed)?;
    let range: Vec<&str> = plan.range.iter().map(String::as_str).collect();
    let mut args = vec!["log", "--format=", "--name-only", "-z"];
    args.extend(&range);
    let files: Vec<String> = names(&look(ctx, &args).await?)
        .map(|n| n.trim_start_matches('\n').to_string())
        .filter(|n| !n.is_empty())
        .collect();
    let mut args = vec![
        "log",
        "--format=",
        "--patch",
        "--no-ext-diff",
        "--no-textconv",
        "-U0",
    ];
    args.extend(&range);
    let patch = look(ctx, &args).await?;
    inspect(ctx, &files, &patch, "pushed")?;
    let mut git = command(root, &ctx.secret_envs, true);
    // Fail rather than wait for a passphrase nobody can type.
    if std::env::var_os("GIT_SSH_COMMAND").is_none()
        && query(root, &["config", "--get", "core.sshCommand"]).is_err()
    {
        git.env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes");
    }
    git.args(["push", "--no-follow-tags"]);
    if plan.set_upstream {
        git.arg("--set-upstream");
    }
    git.arg(&plan.remote).arg(format!(
        "refs/heads/{}:refs/heads/{}",
        plan.branch, plan.target
    ));
    let ran = capture(git, None, LIMIT, &ctx.cancel).await?;
    if !ran.success {
        return Err(failed(&ran));
    }
    Ok(format!(
        "Pushed {} to {} {}.\n{}",
        plan.branch,
        plan.remote,
        plan.target,
        secrets::hide_in_addresses(ran.stderr.trim())
    ))
}

/// What `restore` would throw away, as things stand now.
struct Discard {
    files: Vec<String>,
    /// Files undo cannot bring back, each with why.
    unsaved: Vec<(String, &'static str)>,
    /// Files with a staged version that is neither in the folder nor in the
    /// last commit, each with where git has it.
    staged: Vec<(String, String)>,
    /// Files in a merge conflict, which restoring settles.
    conflicted: Vec<String>,
    /// Changes when any of the above, or any file's content, does.
    state: u64,
}

impl Discard {
    /// What the user is asked.
    fn question(&self, undo: bool) -> String {
        let mut text = format!("Discard uncommitted changes to {}", self.files.join(", "));
        if !undo {
            text.push_str("\nThere is no undo for this.");
        } else if self.unsaved.is_empty() && self.staged.is_empty() && self.conflicted.is_empty() {
            text.push_str(" (/undo brings them back)");
        } else {
            let saved: Vec<&str> = self.saved().collect();
            if !saved.is_empty() {
                text.push_str(&format!("\n/undo brings back {}.", saved.join(", ")));
            }
            for (file, why) in &self.unsaved {
                text.push_str(&format!("\nGone for good: {file} ({why})."));
            }
        }
        for (file, id) in &self.staged {
            text.push_str(&format!(
                "\nAlso discarded: what is staged for {file}, which /undo does not restore (git \
                 keeps it for a while as {id})."
            ));
        }
        for file in &self.conflicted {
            text.push_str(&format!(
                "\nAlso dropped: the merge conflict in {file}, keeping the last commit's version."
            ));
        }
        text
    }

    /// The files undo should end up holding.
    fn saved(&self) -> impl Iterator<Item = &str> {
        self.files
            .iter()
            .filter(|f| !self.unsaved.iter().any(|(name, _)| name == *f))
            .map(String::as_str)
    }
}

/// Restoring `file` must not remove anything git does not have: a folder where
/// the file was, or a file or link where one of its folders was.
fn in_the_way(root: &Path, file: &str) -> Result<(), ToolError> {
    let refuse = |what: String| {
        Err(ToolError::Failed(format!(
            "{what}, and restoring would delete it. Nothing was changed; move it out of the way \
             first, or ask the user to."
        )))
    };
    let full = root.join(file);
    let folder = full.symlink_metadata().is_ok_and(|m| m.is_dir());
    if folder && std::fs::read_dir(&full).is_ok_and(|mut inside| inside.next().is_some()) {
        return refuse(format!(
            "`{file}` is now a folder or a submodule with files in it"
        ));
    }
    for above in Path::new(file).ancestors().skip(1) {
        if above.as_os_str().is_empty() {
            break;
        }
        let there = root.join(above).symlink_metadata();
        if there.is_ok_and(|m| !m.is_dir()) {
            return refuse(format!(
                "`{}` is now a file or a link where `{file}` had a folder",
                above.display()
            ));
        }
    }
    Ok(())
}

/// Entries as git lists them: what is before the tab, and the name after it.
fn entries(listing: &str) -> impl Iterator<Item = (Vec<&str>, &str)> {
    listing
        .split('\0')
        .filter_map(|record| record.split_once('\t'))
        .map(|(about, name)| (about.split(' ').collect(), name))
}

/// Files whose uncommitted changes `restore` would discard. New files are left
/// alone: there is no earlier version to go back to.
fn to_discard(ctx: &ToolContext, i: &Write) -> Result<Discard, ToolError> {
    let root = ctx.workspace()?.root();
    let paths = i.some_paths(ctx)?;
    let specs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let files = if has_commits(root) {
        changed_files(root, &specs, Some("MDT")).map_err(ToolError::Failed)?
    } else {
        Vec::new()
    };
    if files.is_empty() {
        return Err(ToolError::Failed(
            "none of those paths has changes to a committed file (a new file is removed with \
             delete_file)"
                .into(),
        ));
    }
    // It could not be brought back: credential files are never copied for undo.
    if let Some(name) = files.iter().find(|f| is_secret(f)) {
        return Err(ToolError::Failed(format!(
            "`{name}` looks like a credential file; restore it by hand"
        )));
    }
    for file in &files {
        in_the_way(root, file)?;
    }
    let listing = |args: &[&str]| {
        let mut all = args.to_vec();
        all.push("--");
        all.extend(files.iter().map(String::as_str));
        query(root, &all).map_err(ToolError::Failed)
    };
    let index = listing(&["ls-files", "-s", "-z"])?;
    // Names as this folder sees them, which `ls-tree` also gives by default.
    let committed = listing(&["ls-tree", "-z", "-l", "HEAD"])?;
    let edited = listing(&["diff-files", "--name-only", "-z", "--relative"])?;
    let edited: Vec<&str> = edited.split('\0').collect();
    let limit = ctx.checkpoint.as_ref().map(|c| c.largest());

    let mut state = std::hash::DefaultHasher::new();
    let (mut unsaved, mut staged, mut conflicted) = (Vec::new(), Vec::new(), Vec::new());
    index.hash(&mut state);
    for file in &files {
        let full = root.join(file);
        let meta = full.symlink_metadata();
        let content = match &meta {
            Ok(m) if m.is_symlink() => std::fs::read_link(&full)
                .map(|to| to.into_os_string().into_encoded_bytes())
                .ok(),
            Ok(m) if m.is_file() => std::fs::read(&full).ok(),
            _ => None,
        };
        (file, &content).hash(&mut state);

        let last = entries(&committed).find(|(_, name)| name == file);
        // mode, type, id, then the size padded with spaces.
        let size = |about: &[&str]| about.last().and_then(|s| s.parse::<u64>().ok());
        if let Some(limit) = limit {
            let here = meta.as_ref().ok().filter(|m| m.is_file()).map(|m| m.len());
            if here.is_some_and(|bytes| bytes > limit) {
                unsaved.push((file.clone(), "too large for undo"));
            } else if last
                .as_ref()
                .and_then(|(about, _)| size(about))
                .is_some_and(|bytes| bytes > limit)
            {
                unsaved.push((file.clone(), "its committed version is too large for undo"));
            }
        }
        let held = entries(&index).find(|(_, name)| name == file);
        if let Some((about, _)) = held {
            // mode, id, stage.
            if let [_, id, stage] = about[..] {
                let as_committed = last.as_ref().is_some_and(|(l, _)| l.get(2) == Some(&id));
                if stage != "0" {
                    conflicted.push(file.clone());
                } else if !as_committed && edited.contains(&file.as_str()) {
                    staged.push((file.clone(), id.chars().take(12).collect()));
                }
            }
        }
    }
    Ok(Discard {
        state: state.finish(),
        files,
        unsaved,
        staged,
        conflicted,
    })
}

async fn restore(ctx: &ToolContext, i: &Write) -> Result<ToolOutput, ToolError> {
    let root = ctx.workspace()?.root();
    let shown = ctx.session.discard.lock().expect("discard").take();
    let plan = to_discard(ctx, i)?;
    // Only what was asked about goes; anything newer is asked about again.
    if shown != Some(plan.state) {
        return Err(ToolError::Failed(
            "those files changed after the user was asked, so nothing was discarded. Call \
             `restore` again to ask about them as they are now."
                .into(),
        ));
    }
    if let Some(checkpoint) = &ctx.checkpoint {
        let saved: Vec<&str> = plan.saved().collect();
        if !checkpoint.holds(&saved).await {
            return Err(ToolError::Failed(
                "undo could not save those files, so nothing was discarded. The user can run \
                 `git restore` themselves if the changes are not wanted."
                    .into(),
            ));
        }
    }
    let files = &plan.files;
    let before: Vec<String> = files
        .iter()
        .map(|f| read_text(&root.join(f)).unwrap_or_default())
        .collect();
    let mut args = vec![
        "restore",
        "--source=HEAD",
        "--staged",
        "--worktree",
        // A setting can otherwise send this into submodules.
        "--no-recurse-submodules",
        "--",
    ];
    args.extend(files.iter().map(String::as_str));
    act(ctx, &args).await?;
    let changes = files
        .iter()
        .zip(before)
        .map(|(file, before)| {
            let path = root.join(file);
            ctx.session.files.forget(&path);
            let after = read_text(&path).unwrap_or_default();
            change(file, "restored", &before, &after)
        })
        .collect();
    let mut content = format!("Restored to the last commit: {}", files.join(", "));
    for (file, id) in &plan.staged {
        content.push_str(&format!("\nWhat was staged for {file} was {id}."));
    }
    Ok(ToolOutput {
        content,
        changes,
        ..Default::default()
    })
}

pub struct GitWrite;

#[async_trait]
impl Tool for GitWrite {
    fn mutates(&self) -> bool {
        true
    }

    fn offered(&self, ctx: &ToolContext) -> bool {
        Git.offered(ctx)
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "git_write".into(),
            description: "Change the repository: stage or unstage `paths`; commit `message` (with \
                `paths`, or what is staged); branch (create `branch`); switch to `branch` (`create` \
                to make it); restore `paths` to the last commit; push the current branch (never \
                forced). Commit or push only when the user asked."
                .into(),
            schema: json!({"type": "object", "required": ["action"], "properties": {
                "action": {"type": "string",
                    "enum": ["stage", "unstage", "commit", "branch", "switch", "restore", "push"]},
                "paths": {"type": "array", "items": {"type": "string"}},
                "message": {"type": "string"}, "branch": {"type": "string"},
                "create": {"type": "boolean"}, "remote": {"type": "string"}
            }}),
        }
    }

    fn title(&self, input: &Value) -> String {
        let action = input["action"].as_str().unwrap_or("");
        let paths: Vec<&str> = input["paths"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let detail = match action {
            "commit" => input["message"]
                .as_str()
                .and_then(|m| m.trim().lines().next())
                .unwrap_or("")
                .to_string(),
            "branch" | "switch" => input["branch"].as_str().unwrap_or("").to_string(),
            _ if paths.len() > 2 => format!("{} files", paths.len()),
            _ => paths.join(", "),
        };
        let detail: String = detail.chars().take(60).collect();
        format!("Git {action} {detail}").trim_end().to_string()
    }

    fn actions(&self, input: &Value, ctx: &ToolContext) -> Result<Vec<Action>, ToolError> {
        let i = Write::of(input)?;
        let root = ctx.workspace()?.root();
        let list = |paths: &[String]| paths.join(", ");
        let what = match i.action.as_str() {
            "stage" => format!("Stage {}", list(&i.some_paths(ctx)?)),
            "unstage" => format!("Unstage {}", list(&i.some_paths(ctx)?)),
            "commit" => {
                let paths = i.named(ctx)?;
                let files = if paths.is_empty() {
                    "what is staged".into()
                } else {
                    list(&paths)
                };
                let message = i.message()?;
                format!("Commit {files}\n{message}")
            }
            "branch" => format!("Create the branch `{}`", i.branch(root)?),
            "switch" if i.create => format!("Create and switch to `{}`", i.branch(root)?),
            "switch" => format!("Switch to `{}`", i.branch(root)?),
            "push" => {
                let plan = plan_push(root, i.remote.as_deref()).map_err(ToolError::Failed)?;
                return Ok(vec![Action::Publish {
                    what: plan.describe(),
                }]);
            }
            "restore" => {
                let plan = to_discard(ctx, &i)?;
                *ctx.session.discard.lock().expect("discard") = Some(plan.state);
                let mut actions = vec![Action::Discard {
                    what: plan.question(ctx.checkpoint.is_some()),
                }];
                // Declared as writes too, so undo records what is thrown away.
                for file in &plan.files {
                    let resolved = ctx.resolve(file)?;
                    actions.push(Action::Write {
                        path: resolved.path,
                        inside: resolved.inside,
                    });
                }
                return Ok(actions);
            }
            other => {
                return Err(ToolError::Invalid(format!("unknown action `{other}`")));
            }
        };
        Ok(vec![Action::Git { what }])
    }

    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let i = Write::of(&input)?;
        let root = ctx.workspace()?.root();
        let text = match i.action.as_str() {
            "stage" => {
                let paths = i.some_paths(ctx)?;
                let specs: Vec<&str> = paths.iter().map(String::as_str).collect();
                let files = changed_files(root, &specs, None).map_err(ToolError::Failed)?;
                if let Some(name) = files.iter().find(|f| is_secret(f)) {
                    return Err(ToolError::Failed(format!(
                        "`{name}` looks like a credential file, so nothing was staged"
                    )));
                }
                let mut args = vec!["add", "--"];
                args.extend(&specs);
                act(ctx, &args).await?;
                format!("Staged {}", paths.join(", "))
            }
            "unstage" => {
                let paths = i.some_paths(ctx)?;
                let mut args = if has_commits(root) {
                    vec!["restore", "--staged", "--"]
                } else {
                    vec!["rm", "--cached", "-r", "-q", "--"]
                };
                args.extend(paths.iter().map(String::as_str));
                act(ctx, &args).await?;
                format!("Unstaged {}", paths.join(", "))
            }
            "commit" => commit(ctx, &i).await?,
            "branch" => {
                let name = i.branch(root)?;
                act(ctx, &["branch", name]).await?;
                format!("Created {name}; the checked-out branch is unchanged")
            }
            "switch" => {
                let name = i.branch(root)?;
                let mut args = vec![
                    "switch",
                    // Otherwise an ignored file is replaced without a word.
                    "--no-overwrite-ignore",
                    "--no-recurse-submodules",
                ];
                if i.create {
                    args.push("--create");
                }
                args.push(name);
                // git itself refuses if this would overwrite local changes.
                act(ctx, &args).await?;
                let status = look(ctx, &["status", "--short", "--branch"]).await?;
                format!("Now on {name}\n{status}")
            }
            "restore" => return restore(ctx, &i).await,
            "push" => push(ctx, &i).await?,
            other => return Err(ToolError::Invalid(format!("unknown action `{other}`"))),
        };
        Ok(ToolOutput::text(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looking_runs_no_hooks_and_changing_does() {
        let args = |hooks| -> Vec<String> {
            command(Path::new("."), &[], hooks)
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        assert!(args(false).contains(&"core.hooksPath=/dev/null".to_string()));
        assert!(!args(true).iter().any(|a| a.starts_with("core.hooksPath")));
        for hooks in [false, true] {
            assert!(args(hooks).contains(&"core.fsmonitor=false".to_string()));
            assert!(args(hooks).contains(&"log.showSignature=false".to_string()));
        }
    }

    #[test]
    fn revisions_cannot_be_options_or_file_paths() {
        for good in ["HEAD~2", "main...HEAD", "v1.0^{commit}", "abc1234"] {
            assert!(revision(good).is_ok(), "{good}");
        }
        for bad in ["--output=x", "-p", "HEAD:.env", "a b", ""] {
            assert!(revision(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn credential_files_are_left_out_of_patches() {
        let patch = "diff --git a/a.txt b/a.txt\n+one\ndiff --git a/conf/.env b/conf/.env\n\
                     +KEY=1\ndiff --git a/b b/b\n+two\n";
        let shown = hide_secret_files(patch, None);
        assert!(!shown.contains("KEY=1"), "{shown}");
        assert!(shown.contains("+one") && shown.contains("+two"));
        // Asked for by name, and the request was approved.
        assert!(hide_secret_files(patch, Some("conf/.env")).contains("KEY=1"));
    }
}
