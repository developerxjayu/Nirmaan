//! Long-running commands such as development servers.
//!
//! One [`Processes`] lives as long as Nirmaan does. A process keeps running
//! after the task that started it, its output is kept in memory, and every one
//! is killed when Nirmaan exits.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use nirmaan_core::ToolSpec;
use nirmaan_permissions::Action;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::shell::{command_for, kill_tree, Signal};
use crate::{parse, Tool, ToolContext, ToolError, ToolOutput};

/// Output kept per process; older output is dropped.
const KEEP: usize = 256 * 1024;
/// How long a new process is watched, so an immediate failure is reported.
const SETTLE: Duration = Duration::from_secs(if cfg!(windows) { 6 } else { 3 });
/// How long a process has to end after being asked to before it is killed.
const GRACE: Duration = Duration::from_secs(3);
const DEFAULT_LINES: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Running,
    /// Ended by itself. `None` means a signal ended it.
    Exited(Option<i32>),
    /// Ended because it was asked to.
    Stopped,
}

impl State {
    pub fn describe(self) -> String {
        match self {
            State::Running => "running".into(),
            State::Exited(Some(code)) => format!("exited with code {code}"),
            State::Exited(None) => "ended by a signal".into(),
            State::Stopped => "stopped".into(),
        }
    }
}

/// A process as shown to the user or the agent.
#[derive(Debug, Clone)]
pub struct Info {
    pub id: u32,
    pub command: String,
    pub dir: PathBuf,
    pub pid: u32,
    pub state: State,
    pub age: Duration,
    /// A local address it printed, if any.
    pub url: Option<String>,
}

#[derive(Default)]
struct Log {
    bytes: VecDeque<u8>,
    /// Kept from the output as it arrives, so it survives the buffer rolling.
    url: Option<String>,
}

impl Log {
    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend(chunk);
        let excess = self.bytes.len().saturating_sub(KEEP);
        self.bytes.drain(..excess);
        if self.url.is_none() {
            let recent = self.bytes.len().saturating_sub(chunk.len() + 200);
            let text: Vec<u8> = self.bytes.range(recent..).copied().collect();
            self.url = local_url(&plain(&String::from_utf8_lossy(&text)));
        }
    }

    fn text(&self) -> String {
        let (a, b) = self.bytes.as_slices();
        plain(&String::from_utf8_lossy(&[a, b].concat()))
    }
}

/// Terminal colour and cursor codes mean nothing outside a terminal.
fn plain(text: &str) -> String {
    static CODES: OnceLock<regex::Regex> = OnceLock::new();
    let codes = CODES.get_or_init(|| {
        regex::Regex::new(r"\x1b(\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(\x07|\x1b\\)|.)")
            .expect("valid pattern")
    });
    codes.replace_all(text, "").replace('\r', "\n")
}

fn local_url(text: &str) -> Option<String> {
    static URL: OnceLock<regex::Regex> = OnceLock::new();
    let url = URL.get_or_init(|| {
        regex::Regex::new(
            r"https?://(localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1?\])(:\d{2,5})?[^\s\x22'<>)]*",
        )
        .expect("valid pattern")
    });
    // Only a finished word, so a chunk boundary cannot cut the port short.
    let found = url.find(text)?;
    text[found.end()..].chars().next()?;
    let found = found.as_str().trim_end_matches(['.', ',']);
    // A server listening everywhere is opened on this machine.
    Some(
        found
            .replace("//0.0.0.0", "//localhost")
            .replace("//[::]", "//localhost"),
    )
}

struct Process {
    id: u32,
    command: String,
    dir: PathBuf,
    pid: u32,
    started: Instant,
    log: Arc<Mutex<Log>>,
    state: watch::Receiver<State>,
    stop: CancellationToken,
    /// Whether an exit of its own has been told to the agent and the user.
    told_agent: AtomicBool,
    told_user: AtomicBool,
}

impl Process {
    fn info(&self) -> Info {
        Info {
            id: self.id,
            command: self.command.clone(),
            dir: self.dir.clone(),
            pid: self.pid,
            state: *self.state.borrow(),
            age: self.started.elapsed(),
            url: self.log.lock().expect("log").url.clone(),
        }
    }
}

/// The background processes of one run of Nirmaan.
#[derive(Default)]
pub struct Processes {
    next: AtomicU32,
    all: Mutex<BTreeMap<u32, Arc<Process>>>,
}

fn drain(stream: Option<impl AsyncRead + Unpin + Send + 'static>, log: Arc<Mutex<Log>>) {
    tokio::spawn(async move {
        let Some(mut stream) = stream else { return };
        let mut buffer = [0u8; 4096];
        while let Ok(n @ 1..) = stream.read(&mut buffer).await {
            log.lock().expect("log").push(&buffer[..n]);
        }
    });
}

impl Processes {
    fn get(&self, id: u32) -> Option<Arc<Process>> {
        self.all.lock().expect("processes").get(&id).cloned()
    }

    fn every(&self) -> Vec<Arc<Process>> {
        self.all
            .lock()
            .expect("processes")
            .values()
            .cloned()
            .collect()
    }

    /// Start `command` in `dir`. `secrets` are removed from its environment.
    pub fn start(&self, command: &str, dir: &Path, secrets: &[String]) -> Result<u32, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.launch(id, command, dir, secrets)?;
        Ok(id)
    }

    fn launch(&self, id: u32, command: &str, dir: &Path, secrets: &[String]) -> Result<(), String> {
        let mut shell = command_for(command, secrets);
        shell
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Otherwise Python holds its output back until it has a lot of it.
            .env("PYTHONUNBUFFERED", "1");
        let mut child = shell
            .spawn()
            .map_err(|e| format!("could not start the shell: {e}"))?;
        let pid = child.id().ok_or("the command ended before it started")?;
        let log = Arc::new(Mutex::new(Log::default()));
        drain(child.stdout.take(), log.clone());
        drain(child.stderr.take(), log.clone());
        let (changed, state) = watch::channel(State::Running);
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        tokio::spawn(async move {
            let ended = tokio::select! {
                status = child.wait() => {
                    State::Exited(status.ok().and_then(|s| s.code()))
                }
                _ = stopped.cancelled() => {
                    kill_tree(pid, Signal::Ask);
                    if tokio::time::timeout(GRACE, child.wait()).await.is_err() {
                        kill_tree(pid, Signal::Kill);
                        let _ = child.wait().await;
                    }
                    State::Stopped
                }
            };
            // Nothing the command started may outlive it.
            kill_tree(pid, Signal::Kill);
            // Let the last output arrive before anyone is told it ended.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let _ = changed.send(ended);
        });
        let process = Process {
            id,
            command: command.into(),
            dir: dir.into(),
            pid,
            started: Instant::now(),
            log,
            state,
            stop,
            told_agent: AtomicBool::new(false),
            told_user: AtomicBool::new(false),
        };
        self.all
            .lock()
            .expect("processes")
            .insert(id, Arc::new(process));
        Ok(())
    }

    /// Wait briefly for a new process to print an address or fail.
    pub async fn settle(&self, id: u32, cancel: &CancellationToken) {
        let Some(process) = self.get(id) else { return };
        let until = Instant::now() + SETTLE;
        while Instant::now() < until && *process.state.borrow() == State::Running {
            if process.log.lock().expect("log").url.is_some() {
                break;
            }
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
    }

    pub fn info(&self, id: u32) -> Option<Info> {
        self.get(id).map(|p| p.info())
    }

    pub fn list(&self) -> Vec<Info> {
        self.every().iter().map(|p| p.info()).collect()
    }

    pub fn running(&self) -> Vec<Info> {
        let mut list = self.list();
        list.retain(|p| p.state == State::Running);
        list
    }

    /// The last `lines` lines of output.
    pub fn output(&self, id: u32, lines: usize) -> Option<String> {
        let text = self.get(id)?.log.lock().expect("log").text();
        let all: Vec<&str> = text.lines().collect();
        let from = all.len().saturating_sub(lines);
        Some(all[from..].join("\n"))
    }

    /// Stop it and wait until it has ended.
    pub async fn stop(&self, id: u32) -> Option<State> {
        let process = self.get(id)?;
        process.stop.cancel();
        let mut state = process.state.clone();
        let ended = tokio::time::timeout(GRACE + Duration::from_secs(2), async {
            state.wait_for(|s| *s != State::Running).await.map(|s| *s)
        })
        .await;
        Some(match ended {
            Ok(Ok(state)) => state,
            _ => *process.state.borrow(),
        })
    }

    /// Stop it and start the same command again under the same number.
    pub async fn restart(&self, id: u32, secrets: &[String]) -> Result<(), String> {
        let old = self.get(id).ok_or_else(|| unknown(id))?;
        self.stop(id).await;
        self.launch(id, &old.command, &old.dir, secrets)
    }

    fn newly_ended(&self, told: impl Fn(&Process) -> &AtomicBool) -> Vec<Info> {
        self.every()
            .iter()
            .filter(|p| matches!(*p.state.borrow(), State::Exited(_)))
            .filter(|p| !told(p).swap(true, Ordering::Relaxed))
            .map(|p| p.info())
            .collect()
    }

    /// The agent has already been told how this one ended.
    fn mark_told_agent(&self, id: u32) {
        if let Some(process) = self.get(id) {
            process.told_agent.store(true, Ordering::Relaxed);
        }
    }

    /// Processes that ended on their own since this was last asked for the agent.
    pub fn ended_for_agent(&self) -> Vec<Info> {
        self.newly_ended(|p| &p.told_agent)
    }

    /// As [`Self::ended_for_agent`], for the interface.
    pub fn ended_for_user(&self) -> Vec<Info> {
        self.newly_ended(|p| &p.told_user)
    }

    /// Kill everything now, without waiting. For when Nirmaan is leaving.
    pub fn kill_all(&self) -> usize {
        let mut killed = 0;
        for process in self.every() {
            if *process.state.borrow() == State::Running {
                process.stop.cancel();
                kill_tree(process.pid, Signal::Kill);
                killed += 1;
            }
        }
        killed
    }
}

impl Drop for Processes {
    fn drop(&mut self) {
        self.kill_all();
    }
}

fn unknown(id: u32) -> String {
    format!("there is no background process {id}")
}

/// One line about a process.
pub fn summary(info: &Info) -> String {
    let age = info.age.as_secs();
    let age = match age {
        0..=59 => format!("{age}s"),
        60..=3599 => format!("{}m", age / 60),
        _ => format!("{}h", age / 3600),
    };
    let url = info
        .url
        .as_ref()
        .map_or(String::new(), |u| format!(" · {u}"));
    format!(
        "#{} {} · pid {} · {age} · {}{url}",
        info.id,
        info.state.describe(),
        info.pid,
        info.command
    )
}

/// What the agent is told after starting or restarting one.
pub(crate) fn report(processes: &Processes, id: u32) -> ToolOutput {
    let Some(info) = processes.info(id) else {
        return ToolOutput::text(unknown(id));
    };
    let output = processes.output(id, 30).unwrap_or_default();
    let mut content = format!("Background process {}\n", summary(&info));
    if let Some(url) = &info.url {
        content.push_str(&format!("It printed the address {url}\n"));
    }
    if output.is_empty() {
        content.push_str("No output yet.\n");
    } else {
        content.push_str(&format!("--- output so far ---\n{output}\n"));
    }
    let failed = matches!(info.state, State::Exited(code) if code != Some(0));
    if info.state != State::Running {
        // Said here, so it need not be said again as news.
        processes.mark_told_agent(id);
    }
    if info.state == State::Running {
        content.push_str(&format!(
            "It is still running. Use the process tool with id {id} to read more or stop it. \
             Running is not proof that it works: check it if that matters."
        ));
    }
    ToolOutput {
        content,
        failed,
        ..Default::default()
    }
}

pub struct ProcessTool;

#[derive(Deserialize)]
struct Input {
    action: String,
    id: Option<u32>,
    lines: Option<usize>,
}

#[async_trait]
impl Tool for ProcessTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "process".into(),
            description: "Manage background processes started with run_command: list them, read a \
                          process's latest output and state, stop it, or restart it."
                .into(),
            schema: json!({"type": "object", "properties": {
                "action": {"type": "string", "enum": ["list", "output", "stop", "restart"]},
                "id": {"type": "integer", "description": "Needed for all but list"},
                "lines": {"type": "integer", "description": "Lines of output to return"}
            }, "required": ["action"]}),
        }
    }
    fn mutates(&self) -> bool {
        true
    }
    // The log is already bounded and can be asked for again.
    fn spills(&self) -> bool {
        false
    }
    fn title(&self, input: &Value) -> String {
        let action = input.get("action").and_then(Value::as_str).unwrap_or("?");
        match input.get("id").and_then(Value::as_u64) {
            Some(id) => format!("Process {id}: {action}"),
            None => format!("Processes: {action}"),
        }
    }
    fn actions(&self, input: &Value, ctx: &ToolContext) -> Result<Vec<Action>, ToolError> {
        // Restarting runs the command again, so it is approved like one.
        let restart = input.get("action").and_then(Value::as_str) == Some("restart");
        let found = input
            .get("id")
            .and_then(Value::as_u64)
            .and_then(|id| ctx.processes.info(id as u32));
        Ok(match (restart, found) {
            (true, Some(info)) => vec![Action::Command {
                command: info.command,
                background: true,
            }],
            _ => vec![],
        })
    }

    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let i: Input = parse(&input)?;
        let processes = &ctx.processes;
        if i.action == "list" {
            let list: Vec<String> = processes.list().iter().map(summary).collect();
            return Ok(ToolOutput::text(if list.is_empty() {
                "No background processes.".into()
            } else {
                list.join("\n")
            }));
        }
        let id =
            i.id.ok_or_else(|| ToolError::Invalid("`id` is needed for this action".into()))?;
        let info = processes
            .info(id)
            .ok_or_else(|| ToolError::Invalid(unknown(id)))?;
        match i.action.as_str() {
            "output" => {
                let lines = i.lines.unwrap_or(DEFAULT_LINES).clamp(1, 500);
                let output = processes.output(id, lines).unwrap_or_default();
                let output = if output.is_empty() {
                    "No output.".into()
                } else {
                    output
                };
                Ok(ToolOutput::text(format!("{}\n{output}", summary(&info))))
            }
            "stop" => {
                processes.stop(id).await;
                let info = processes.info(id).unwrap_or(info);
                Ok(ToolOutput::text(summary(&info)))
            }
            "restart" => {
                processes
                    .restart(id, &ctx.secret_envs)
                    .await
                    .map_err(ToolError::Failed)?;
                processes.settle(id, &ctx.cancel).await;
                Ok(report(processes, id))
            }
            other => Err(ToolError::Invalid(format!(
                "unknown action `{other}`; use list, output, stop or restart"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_found_once_they_are_complete() {
        assert_eq!(
            local_url("Serving HTTP on port 8000 (http://0.0.0.0:8000/) ...\n"),
            Some("http://localhost:8000/".into())
        );
        assert_eq!(
            local_url("  Local:   http://localhost:5173/app.\n"),
            Some("http://localhost:5173/app".into())
        );
        // Cut off in the middle of the port by a chunk boundary.
        assert_eq!(local_url("http://localhost:51"), None);
        assert_eq!(local_url("see https://example.com/docs "), None);
    }

    #[test]
    fn colour_codes_are_removed() {
        assert_eq!(plain("\x1b[32mready\x1b[0m\x1b]0;title\x07!"), "ready!");
    }
}
