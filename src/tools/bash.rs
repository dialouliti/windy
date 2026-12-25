use std::{
    fmt, io,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    str::FromStr,
};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
    sync::mpsc,
};

use super::{Tool, ToolContext, ToolError, ToolFuture, ToolSpec};

pub const DEFAULT_MAX_BASH_STDOUT_BYTES: usize = 1024 * 1024;
pub const DEFAULT_MAX_BASH_STDERR_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BashPolicy {
    Allow,
    #[default]
    Ask,
    Deny,
}

impl fmt::Display for BashPolicy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Allow => formatter.write_str("allow"),
            Self::Ask => formatter.write_str("ask"),
            Self::Deny => formatter.write_str("deny"),
        }
    }
}

impl FromStr for BashPolicy {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "allow" => Ok(Self::Allow),
            "ask" => Ok(Self::Ask),
            "deny" => Ok(Self::Deny),
            _ => Err("expected allow, ask or deny".to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BashToolConfig {
    pub default_policy: BashPolicy,
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
    pub max_stdout_bytes: usize,
    pub max_stderr_bytes: usize,
}

impl Default for BashToolConfig {
    fn default() -> Self {
        Self {
            default_policy: BashPolicy::Ask,
            allow: Vec::new(),
            ask: Vec::new(),
            deny: Vec::new(),
            max_stdout_bytes: DEFAULT_MAX_BASH_STDOUT_BYTES,
            max_stderr_bytes: DEFAULT_MAX_BASH_STDERR_BYTES,
        }
    }
}

pub(crate) struct BashTool {
    config: BashToolConfig,
    shell: PathBuf,
}

impl BashTool {
    pub(crate) fn new(config: BashToolConfig) -> Self {
        Self {
            config,
            shell: PathBuf::from("/bin/sh"),
        }
    }

    fn policy(&self, command: &str) -> BashPolicy {
        if self.config.deny.iter().any(|rule| rule == command) {
            BashPolicy::Deny
        } else if self.config.ask.iter().any(|rule| rule == command) {
            BashPolicy::Ask
        } else if self.config.allow.iter().any(|rule| rule == command) {
            BashPolicy::Allow
        } else {
            self.config.default_policy
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BashArguments {
    command: String,
}

impl Tool for BashTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec::function(
            "bash",
            "Run a command with /bin/sh -c in the working directory. The configured allow/ask/deny policy is enforced. Returns the exit code, stdout and stderr.",
            json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Complete shell command to execute"
                    }
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        )
    }

    fn execute<'a>(&'a self, arguments: Value, context: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments: BashArguments = serde_json::from_value(arguments).map_err(|error| {
                ToolError::execution(format!("invalid bash arguments: {error}"))
            })?;
            let command = arguments.command;
            if command.trim().is_empty() {
                return Err(ToolError::execution("bash command must not be empty"));
            }
            match self.policy(&command) {
                BashPolicy::Allow => {}
                BashPolicy::Ask => {
                    return Err(ToolError::execution(format!(
                        "bash permission required for command {command:?}; add its exact string to tools.bash.allow or use --bash-policy allow"
                    )));
                }
                BashPolicy::Deny => {
                    return Err(ToolError::execution(format!(
                        "bash command denied by policy: {command:?}"
                    )));
                }
            }

            let cwd = context.cwd().canonicalize().map_err(|error| {
                ToolError::execution(format!(
                    "failed to resolve working directory {}: {error}",
                    context.cwd().display()
                ))
            })?;
            run_command(
                &self.shell,
                &command,
                &cwd,
                self.config.max_stdout_bytes,
                self.config.max_stderr_bytes,
            )
            .await
        })
    }
}

struct ChildGuard {
    child: Child,
    process_group: Option<i32>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        let process_group = process_group_id(&child);
        Self {
            child,
            process_group,
        }
    }

    fn terminate(&mut self) {
        #[cfg(unix)]
        if let Some(process_group) = self.process_group {
            unsafe {
                libc::kill(-process_group, libc::SIGKILL);
            }
        }
        let _ = self.child.start_kill();
    }

    fn disarm(&mut self) {
        self.process_group = None;
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.process_group.is_some() {
            self.terminate();
        }
    }
}

#[cfg(unix)]
fn process_group_id(child: &Child) -> Option<i32> {
    child.id().and_then(|pid| i32::try_from(pid).ok())
}

#[cfg(not(unix))]
fn process_group_id(_child: &Child) -> Option<i32> {
    None
}

struct StreamOutput {
    captured: Vec<u8>,
    truncated: bool,
}

enum Completion {
    Exited(io::Result<ExitStatus>),
    OutputLimit(&'static str),
}

async fn run_command(
    shell: &Path,
    command: &str,
    cwd: &Path,
    max_stdout_bytes: usize,
    max_stderr_bytes: usize,
) -> Result<String, ToolError> {
    let mut process = Command::new(shell);
    process
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    process.process_group(0);

    let child = process.spawn().map_err(|error| {
        ToolError::execution(format!(
            "failed to start bash with {}: {error}",
            shell.display()
        ))
    })?;
    let mut guard = ChildGuard::new(child);
    let stdout = guard
        .child
        .stdout
        .take()
        .ok_or_else(|| ToolError::execution("failed to capture bash stdout"))?;
    let stderr = guard
        .child
        .stderr
        .take()
        .ok_or_else(|| ToolError::execution("failed to capture bash stderr"))?;
    let (limit_sender, mut limit_receiver) = mpsc::unbounded_channel();
    let stdout_task = tokio::spawn(read_stream(
        stdout,
        max_stdout_bytes,
        "stdout",
        limit_sender.clone(),
    ));
    let stderr_task = tokio::spawn(read_stream(
        stderr,
        max_stderr_bytes,
        "stderr",
        limit_sender.clone(),
    ));
    drop(limit_sender);

    let completion = tokio::select! {
        status = guard.child.wait() => Completion::Exited(status),
        stream = limit_receiver.recv() => {
            match stream {
                Some(stream) => Completion::OutputLimit(stream),
                None => Completion::Exited(guard.child.wait().await),
            }
        }
    };
    let (status_result, output_limit) = match completion {
        Completion::Exited(status) => (status, None),
        Completion::OutputLimit(stream) => {
            guard.terminate();
            let status = guard.child.wait().await;
            (status, Some(stream))
        }
    };
    if status_result.is_err() {
        guard.terminate();
    }

    let (stdout, stderr) = tokio::join!(stdout_task, stderr_task);

    let status = status_result
        .map_err(|error| ToolError::execution(format!("failed to wait for bash: {error}")))?;
    let stdout = stdout
        .map_err(|error| ToolError::execution(format!("bash stdout task failed: {error}")))?
        .map_err(|error| ToolError::execution(format!("failed to read bash stdout: {error}")))?;
    let stderr = stderr
        .map_err(|error| ToolError::execution(format!("bash stderr task failed: {error}")))?
        .map_err(|error| ToolError::execution(format!("failed to read bash stderr: {error}")))?;
    let output_limit = output_limit.or(if stdout.truncated {
        Some("stdout")
    } else if stderr.truncated {
        Some("stderr")
    } else {
        None
    });
    if output_limit.is_some() {
        guard.terminate();
    }
    guard.disarm();
    let output = format_output(status, stdout, stderr);

    if let Some(stream) = output_limit {
        return Err(ToolError::execution(format!(
            "bash {stream} exceeded its output limit; process group terminated\n{output}"
        )));
    }
    if !status.success() {
        return Err(ToolError::execution(format!(
            "bash command failed\n{output}"
        )));
    }
    Ok(output)
}

async fn read_stream(
    reader: impl AsyncRead + Unpin,
    max_bytes: usize,
    stream: &'static str,
    limit_sender: mpsc::UnboundedSender<&'static str>,
) -> io::Result<StreamOutput> {
    let mut reader = reader;
    let mut captured = Vec::new();
    let mut total_bytes = 0usize;
    let mut truncated = false;
    let mut buffer = [0; 8192];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            return Ok(StreamOutput {
                captured,
                truncated,
            });
        }
        total_bytes = total_bytes.saturating_add(read);
        let remaining = max_bytes.saturating_sub(captured.len());
        captured.extend_from_slice(&buffer[..read.min(remaining)]);
        if total_bytes > max_bytes && !truncated {
            truncated = true;
            let _ = limit_sender.send(stream);
        }
    }
}

fn format_output(status: ExitStatus, stdout: StreamOutput, stderr: StreamOutput) -> String {
    let exit_code = status.code().map_or_else(
        || "terminated by signal".to_string(),
        |code| code.to_string(),
    );
    format!(
        "exit_code: {exit_code}\nstdout:\n{}\nstderr:\n{}",
        stream_text("stdout", stdout),
        stream_text("stderr", stderr)
    )
}

fn stream_text(stream: &str, output: StreamOutput) -> String {
    let mut text = String::from_utf8_lossy(&output.captured).into_owned();
    if output.truncated {
        text.push_str(&format!("\n...[bash {stream} truncated]..."));
    }
    text
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path, sync::Arc, time::Duration};

    use serde_json::json;
    use tempfile::tempdir;

    use super::*;
    use crate::tools::{ToolRegistry, ToolRegistryConfig};

    fn allowed(command: &str) -> BashToolConfig {
        BashToolConfig {
            allow: vec![command.to_string()],
            ..BashToolConfig::default()
        }
    }

    fn registry(root: &Path, bash: BashToolConfig, timeout: Duration) -> ToolRegistry {
        let mut registry = ToolRegistry::with_config(ToolRegistryConfig {
            context: ToolContext::new(root),
            default_timeout: timeout,
            bash: bash.clone(),
            ..ToolRegistryConfig::default()
        });
        registry.register(BashTool::new(bash)).unwrap();
        registry
    }

    async fn execute(registry: &ToolRegistry, arguments: Value) -> crate::tools::ToolResult {
        registry.execute("bash", &arguments.to_string()).await
    }

    #[tokio::test]
    async fn runs_in_working_directory_with_inherited_environment() {
        let root = tempdir().unwrap();
        let command = "printf 'out\\n'; pwd; printf '%s\\n' \"$PATH\"; printf 'err' >&2";
        let registry = registry(root.path(), allowed(command), Duration::from_secs(30));

        let result = execute(&registry, json!({"command": command})).await;

        assert!(!result.is_error, "{}", result.content);
        let expected = format!(
            "exit_code: 0\nstdout:\nout\n{}\n{}\n\nstderr:\nerr",
            root.path().canonicalize().unwrap().display(),
            std::env::var("PATH").unwrap()
        );
        assert_eq!(result.content, expected);
    }

    #[tokio::test]
    async fn returns_nonzero_status_and_both_streams() {
        let root = tempdir().unwrap();
        let command = "printf 'partial'; printf 'bad' >&2; exit 7";
        let registry = registry(root.path(), allowed(command), Duration::from_secs(30));

        let result = execute(&registry, json!({"command": command})).await;

        assert!(result.is_error);
        assert!(result.content.contains("exit_code: 7"));
        assert!(result.content.contains("stdout:\npartial"));
        assert!(result.content.contains("stderr:\nbad"));
    }

    #[tokio::test]
    async fn enforces_exact_rules_before_spawning() {
        let root = tempdir().unwrap();
        let marker = root.path().join("marker");
        let allowed_command = "printf allowed";
        let command = format!("{allowed_command}; printf ran > '{}'", marker.display());
        let config = BashToolConfig {
            allow: vec![allowed_command.to_string()],
            ..BashToolConfig::default()
        };
        let registry = registry(root.path(), config, Duration::from_secs(30));

        let result = execute(&registry, json!({"command": command})).await;

        assert!(result.is_error);
        assert!(result.content.contains("permission required"));
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn deny_and_ask_override_allow_and_default() {
        let root = tempdir().unwrap();
        let marker = root.path().join("marker");
        let command = format!("printf ran > '{}'", marker.display());
        let tool = BashTool::new(BashToolConfig {
            default_policy: BashPolicy::Allow,
            allow: vec![command.clone()],
            ask: vec![command.clone()],
            deny: vec![command.clone()],
            ..BashToolConfig::default()
        });
        assert_eq!(tool.policy(&command), BashPolicy::Deny);

        let config = BashToolConfig {
            default_policy: BashPolicy::Allow,
            allow: vec![command.clone()],
            ask: vec![command.clone()],
            ..BashToolConfig::default()
        };
        let registry = registry(root.path(), config, Duration::from_secs(30));
        let result = execute(&registry, json!({"command": command})).await;

        assert!(result.is_error);
        assert!(result.content.contains("permission required"));
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn rejects_empty_commands_and_unknown_arguments() {
        let root = tempdir().unwrap();
        let registry = registry(
            root.path(),
            BashToolConfig {
                default_policy: BashPolicy::Allow,
                ..BashToolConfig::default()
            },
            Duration::from_secs(30),
        );

        let empty = execute(&registry, json!({"command": "  \n"})).await;
        let unknown = execute(&registry, json!({"command": "pwd", "cwd": "/"})).await;

        assert!(empty.content.contains("must not be empty"));
        assert!(unknown.content.contains("unknown field"));
    }

    #[tokio::test]
    async fn limits_stdout_and_stderr_independently() {
        let root = tempdir().unwrap();
        let stdout_command = "printf '1234567890'";
        let stdout_registry = registry(
            root.path(),
            BashToolConfig {
                max_stdout_bytes: 4,
                ..allowed(stdout_command)
            },
            Duration::from_secs(30),
        );
        let stdout = execute(&stdout_registry, json!({"command": stdout_command})).await;

        assert!(stdout.is_error);
        assert!(stdout.content.contains("stdout exceeded"));
        assert!(stdout.content.contains("1234"));
        assert!(!stdout.content.contains("12345"));
        assert!(stdout.content.contains("[bash stdout truncated]"));

        let stderr_command = "printf 'abcdefghij' >&2";
        let stderr_registry = registry(
            root.path(),
            BashToolConfig {
                max_stderr_bytes: 4,
                ..allowed(stderr_command)
            },
            Duration::from_secs(30),
        );
        let stderr = execute(&stderr_registry, json!({"command": stderr_command})).await;

        assert!(stderr.is_error);
        assert!(stderr.content.contains("stderr exceeded"));
        assert!(stderr.content.contains("abcd"));
        assert!(!stderr.content.contains("abcde"));
        assert!(stderr.content.contains("[bash stderr truncated]"));
    }

    #[tokio::test]
    async fn drains_both_streams_concurrently_and_handles_non_utf8() {
        let root = tempdir().unwrap();
        let command = "i=0; while [ \"$i\" -lt 1000 ]; do printf '0123456789abcdef'; printf 'fedcba9876543210' >&2; i=$((i+1)); done; printf '\\377'";
        let registry = registry(
            root.path(),
            BashToolConfig {
                max_stdout_bytes: 32 * 1024,
                max_stderr_bytes: 32 * 1024,
                ..allowed(command)
            },
            Duration::from_secs(30),
        );

        let result = execute(&registry, json!({"command": command})).await;

        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.len() > 32_000);
        assert!(result.content.contains('\u{fffd}'));
        assert!(!result.content.contains("truncated"));
    }

    #[cfg(unix)]
    fn command_with_children(root: &Path, suffix: &str) -> String {
        format!(
            "echo $$ > '{}'; sleep 30 & echo $! > '{}'; {suffix}",
            root.join("shell.pid").display(),
            root.join("child.pid").display()
        )
    }

    #[cfg(unix)]
    async fn wait_for_children(root: &Path) {
        for attempt in 0..100 {
            if root.join("shell.pid").exists() && root.join("child.pid").exists() {
                return;
            }
            assert!(attempt < 99, "bash child processes did not start");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[cfg(unix)]
    fn assert_process_stopped(pid: &str) {
        for attempt in 0..50 {
            let status = std::process::Command::new("ps")
                .args(["-p", pid, "-o", "stat="])
                .output()
                .unwrap();
            let state = String::from_utf8_lossy(&status.stdout);
            if !status.status.success() || state.trim().is_empty() || state.starts_with('Z') {
                return;
            }
            assert!(attempt < 49, "process {pid} is still running: {state}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    fn assert_children_stopped(root: &Path) {
        let shell = fs::read_to_string(root.join("shell.pid")).unwrap();
        let child = fs::read_to_string(root.join("child.pid")).unwrap();
        assert_process_stopped(shell.trim());
        assert_process_stopped(child.trim());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_shell_and_background_processes() {
        let root = tempdir().unwrap();
        let command = command_with_children(root.path(), "wait");
        let registry = registry(root.path(), allowed(&command), Duration::from_millis(50));

        let result = execute(&registry, json!({"command": command})).await;

        assert!(result.is_error);
        assert!(result.content.contains("timed out"));
        assert_children_stopped(root.path());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_execution_kills_process_group() {
        let root = tempdir().unwrap();
        let command = command_with_children(root.path(), "wait");
        let registry = Arc::new(registry(
            root.path(),
            allowed(&command),
            Duration::from_secs(30),
        ));
        let task = {
            let registry = Arc::clone(&registry);
            let arguments = json!({"command": command});
            tokio::spawn(async move { execute(&registry, arguments).await })
        };
        wait_for_children(root.path()).await;

        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());

        assert_children_stopped(root.path());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_limit_kills_process_group() {
        let root = tempdir().unwrap();
        let command = command_with_children(
            root.path(),
            "i=0; while [ \"$i\" -lt 10000 ]; do printf '0123456789abcdef'; i=$((i+1)); done; wait",
        );
        let registry = registry(
            root.path(),
            BashToolConfig {
                max_stdout_bytes: 64,
                ..allowed(&command)
            },
            Duration::from_secs(30),
        );

        let result = execute(&registry, json!({"command": command})).await;

        assert!(result.is_error);
        assert!(result.content.contains("stdout exceeded"));
        assert_children_stopped(root.path());
    }
}
