use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nirmaan_core::ToolSpec;
use nirmaan_permissions::{is_read_only_command, Action};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::{guard, parse, process, Tool, ToolContext, ToolError, ToolOutput};

/// Bytes kept from each end of a stream. The model sees less; the rest is in
/// the saved output.
const KEEP: usize = 256 * 1024;

#[derive(Default)]
struct Capture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: usize,
}

impl Capture {
    fn push(&mut self, bytes: &[u8]) {
        self.total += bytes.len();
        let room = KEEP.saturating_sub(self.head.len()).min(bytes.len());
        self.head.extend_from_slice(&bytes[..room]);
        self.tail.extend(&bytes[room..]);
        let excess = self.tail.len().saturating_sub(KEEP);
        self.tail.drain(..excess);
    }

    fn render(&self) -> String {
        let mut out = String::from_utf8_lossy(&self.head).into_owned();
        let omitted = self.total - self.head.len() - self.tail.len();
        if omitted > 0 {
            out.push_str(&format!("\n… [{omitted} bytes omitted] …\n"));
        }
        let tail: Vec<u8> = self.tail.iter().copied().collect();
        out.push_str(&String::from_utf8_lossy(&tail));
        out
    }
}

fn drain(
    stream: Option<impl AsyncRead + Unpin + Send + 'static>,
    into: Arc<Mutex<Capture>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Some(mut stream) = stream else { return };
        let mut buffer = [0u8; 4096];
        while let Ok(n @ 1..) = stream.read(&mut buffer).await {
            into.lock().expect("capture").push(&buffer[..n]);
        }
    })
}

/// How firmly to end a process tree.
#[derive(Clone, Copy)]
pub(crate) enum Signal {
    /// Give it the chance to shut down.
    Ask,
    Kill,
}

/// Signal a command and everything it started.
pub(crate) fn kill_tree(pid: u32, signal: Signal) {
    #[cfg(unix)]
    {
        let signal = match signal {
            Signal::Ask => libc::SIGTERM,
            Signal::Kill => libc::SIGKILL,
        };
        // SAFETY: killpg only sends a signal; the group id is our own child's.
        unsafe {
            libc::killpg(pid as libc::pid_t, signal);
        }
    }
    #[cfg(windows)]
    {
        let mut kill = std::process::Command::new("taskkill");
        kill.args(["/T", "/PID", &pid.to_string()]);
        if matches!(signal, Signal::Kill) {
            kill.arg("/F");
        }
        let _ = kill.stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

/// Kills the command and everything it started, however we leave.
struct ProcessTree(Option<u32>);

impl Drop for ProcessTree {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            kill_tree(pid, Signal::Kill);
        }
    }
}

/// What a program printed and how it ended.
pub(crate) struct Ran {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Run a program to completion, feeding it `input`, and end it and its children
/// if the task is cancelled or it takes longer than `limit`.
pub(crate) async fn capture(
    command: std::process::Command,
    input: Option<&str>,
    limit: Duration,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<Ran, ToolError> {
    let name = command.get_program().to_string_lossy().into_owned();
    let mut command = Command::from(command);
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|e| {
        ToolError::Failed(match e.kind() {
            std::io::ErrorKind::NotFound => format!("{name} is not installed"),
            _ => format!("could not start {name}: {e}"),
        })
    })?;
    let tree = ProcessTree(child.id());
    let stdout = Arc::new(Mutex::new(Capture::default()));
    let stderr = Arc::new(Mutex::new(Capture::default()));
    let mut readers = [
        drain(child.stdout.take(), stdout.clone()),
        drain(child.stderr.take(), stderr.clone()),
    ];
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        // A program that exits without reading is reported by its status.
        let _ = tokio::io::AsyncWriteExt::write_all(&mut stdin, input.as_bytes()).await;
    }
    let status = tokio::select! {
        status = tokio::time::timeout(limit, child.wait()) => status,
        _ = cancel.cancelled() => return Err(ToolError::Cancelled),
    };
    drop(tree);
    for reader in &mut readers {
        let _ = tokio::time::timeout(Duration::from_secs(2), reader).await;
    }
    let status = status
        .map_err(|_| ToolError::Failed(format!("{name} took more than {}s", limit.as_secs())))?
        .map_err(|e| ToolError::Failed(e.to_string()))?;
    let stdout = stdout.lock().expect("capture").render();
    let stderr = stderr.lock().expect("capture").render();
    Ok(Ran {
        success: status.success(),
        stdout,
        stderr,
    })
}

/// The platform shell running `command`, in its own process group and without
/// anything that looks like a secret in its environment.
pub(crate) fn command_for(command: &str, secrets: &[String]) -> Command {
    #[cfg(windows)]
    let mut shell = {
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-Command", command]);
        c
    };
    #[cfg(not(windows))]
    let mut shell = {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c.process_group(0);
        c
    };
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy().into_owned();
        if name.ends_with("_API_KEY") || secrets.contains(&name) {
            shell.env_remove(name);
        }
    }
    if is_read_only_command(command) {
        // It runs without being asked about, so it may only look.
        shell
            .envs(guard::config_env(guard::LOOKING))
            .env("GIT_OPTIONAL_LOCKS", "0");
    } else if guard::runs_git(command) {
        shell.envs(guard::config_env(&[guard::BARE]));
    }
    shell
}

pub struct RunCommand;

#[async_trait]
impl Tool for RunCommand {
    fn spec(&self) -> ToolSpec {
        let kind = if cfg!(windows) {
            "PowerShell"
        } else {
            "POSIX sh"
        };
        ToolSpec {
            name: "run_command".into(),
            description: format!(
                "Run a {kind} command in the workspace and return its output and exit code. \
                 Non-interactive. Processes left running are killed when the command ends, so \
                 start servers and watchers with `background: true` (without `&`)."
            ),
            schema: json!({"type": "object", "properties": {
                "command": {"type": "string"},
                "timeout_secs": {"type": "integer"},
                "background": {
                    "type": "boolean",
                    "description": "Keep it running and return after a few seconds. Manage it with the process tool."
                }
            }, "required": ["command"]}),
        }
    }
    fn mutates(&self) -> bool {
        true
    }
    fn title(&self, input: &Value) -> String {
        let command = input.get("command").and_then(Value::as_str).unwrap_or("");
        format!("Run {command}")
    }
    fn actions(&self, input: &Value, _: &ToolContext) -> Result<Vec<Action>, ToolError> {
        let command = input
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::Invalid("missing command".into()))?;
        Ok(vec![Action::Command {
            command: command.into(),
            background: input.get("background").and_then(Value::as_bool) == Some(true),
        }])
    }

    async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        #[derive(Deserialize)]
        struct Input {
            command: String,
            timeout_secs: Option<u64>,
            #[serde(default)]
            background: bool,
        }
        let i: Input = parse(&input)?;
        if guard::runs_git(&i.command) {
            guard::check(ctx.workspace()?.root()).map_err(ToolError::Failed)?;
        }
        if i.background {
            let id = ctx
                .processes
                .start(&i.command, ctx.workspace()?.root(), &ctx.secret_envs)
                .map_err(ToolError::Failed)?;
            ctx.processes.settle(id, &ctx.cancel).await;
            return Ok(process::report(&ctx.processes, id));
        }
        let mut command = command_for(&i.command, &ctx.secret_envs);
        command
            .current_dir(ctx.workspace()?.root())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // The configured limit is a ceiling; the model may only lower it.
        let limit = match (ctx.command_timeout.as_secs(), i.timeout_secs) {
            (0, asked) => asked.map(Duration::from_secs),
            (max, asked) => Some(Duration::from_secs(asked.unwrap_or(max).min(max))),
        };

        let mut child = command
            .spawn()
            .map_err(|e| ToolError::Failed(format!("could not start the shell: {e}")))?;
        let tree = ProcessTree(child.id());
        let stdout = Arc::new(Mutex::new(Capture::default()));
        let stderr = Arc::new(Mutex::new(Capture::default()));
        let mut readers = [
            drain(child.stdout.take(), stdout.clone()),
            drain(child.stderr.take(), stderr.clone()),
        ];

        let timer = async {
            match limit {
                Some(limit) => tokio::time::sleep(limit).await,
                None => std::future::pending().await,
            }
        };
        let status = tokio::select! {
            status = child.wait() => Some(status.map_err(|e| ToolError::Failed(e.to_string()))?),
            _ = timer => None,
            _ = ctx.cancel.cancelled() => return Err(ToolError::Cancelled),
        };
        // Background children may hold the pipes open, so end the tree first.
        drop(tree);
        for reader in &mut readers {
            let _ = tokio::time::timeout(Duration::from_secs(2), reader).await;
        }

        let mut content = match status {
            Some(s) => match s.code() {
                Some(code) => format!("exit code: {code}\n"),
                None => "terminated by a signal\n".into(),
            },
            None => format!("timed out after {}s\n", limit.unwrap_or_default().as_secs()),
        };
        for (label, stream) in [("stdout", stdout), ("stderr", stderr)] {
            let text = stream.lock().expect("capture").render();
            if !text.is_empty() {
                content.push_str(&format!("--- {label} ---\n{text}"));
                if !content.ends_with('\n') {
                    content.push('\n');
                }
            }
        }
        Ok(ToolOutput {
            content,
            failed: !status.is_some_and(|s| s.success()),
            ..Default::default()
        })
    }
}
