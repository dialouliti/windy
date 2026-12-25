use std::{io, path::PathBuf, process::Stdio};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader},
    process::Command,
};

use super::{Tool, ToolContext, ToolError, ToolFuture, ToolSpec, path::existing_search_path};

const DEFAULT_MAX_RESULTS: usize = 200;
const MAX_RESULTS: usize = 1000;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_ERROR_BYTES: usize = 64 * 1024;

pub(crate) struct GrepTool {
    command: PathBuf,
}

impl GrepTool {
    pub(crate) fn new() -> Self {
        Self {
            command: PathBuf::from("rg"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrepArguments {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    ignore_case: Option<bool>,
    max_results: Option<usize>,
}

impl Tool for GrepTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec::function(
            "grep",
            "Search with ripgrep regex syntax. Respects gitignore rules and skips hidden and binary files by default.",
            json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Ripgrep regular expression" },
                    "path": { "type": "string", "description": "File or directory to search, defaults to the working directory" },
                    "glob": { "type": "string", "description": "Optional ripgrep glob, for example *.rs" },
                    "ignore_case": { "type": "boolean", "default": false },
                    "max_results": { "type": "integer", "minimum": 1, "maximum": MAX_RESULTS, "default": DEFAULT_MAX_RESULTS }
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
        )
    }

    fn execute<'a>(&'a self, arguments: Value, context: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments: GrepArguments = serde_json::from_value(arguments).map_err(|error| {
                ToolError::execution(format!("invalid grep arguments: {error}"))
            })?;
            let max_results = arguments.max_results.unwrap_or(DEFAULT_MAX_RESULTS);
            if max_results == 0 || max_results > MAX_RESULTS {
                return Err(ToolError::execution(format!(
                    "grep max_results must be between 1 and {MAX_RESULTS}"
                )));
            }
            let path = existing_search_path(context, arguments.path.as_deref().unwrap_or("."))?;

            let mut command = Command::new(&self.command);
            command
                .current_dir(path.root())
                .args([
                    "--no-config",
                    "--line-number",
                    "--with-filename",
                    "--no-heading",
                    "--color",
                    "never",
                    "--encoding",
                    "utf-8",
                    "--max-filesize",
                    "10485760",
                    "--max-columns",
                    "500",
                    "--max-columns-preview",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            if arguments.ignore_case.unwrap_or(false) {
                command.arg("--ignore-case");
            }
            if let Some(glob) = arguments.glob {
                command.arg("--glob").arg(glob);
            }
            command
                .arg("--")
                .arg(arguments.pattern)
                .arg(path.relative());

            let mut child = command.spawn().map_err(|error| {
                ToolError::execution(format!(
                    "failed to start rg; install ripgrep and ensure it is in PATH: {error}"
                ))
            })?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| ToolError::execution("failed to capture rg stdout"))?;
            let stderr = child
                .stderr
                .take()
                .ok_or_else(|| ToolError::execution("failed to capture rg stderr"))?;
            let stderr_task = tokio::spawn(read_stderr(stderr));
            let mut lines = BufReader::new(stdout).lines();
            let mut output = String::new();
            let mut result_count = 0;
            let mut truncated = false;

            loop {
                let line = match lines.next_line().await {
                    Ok(line) => line,
                    Err(error) => {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        let _ = stderr_task.await;
                        return Err(ToolError::execution(format!(
                            "failed to read rg output: {error}"
                        )));
                    }
                };
                let Some(line) = line else {
                    break;
                };
                if result_count == max_results
                    || output.len().saturating_add(line.len() + 1) > MAX_OUTPUT_BYTES
                {
                    truncated = true;
                    break;
                }
                output.push_str(line.strip_prefix("./").unwrap_or(&line));
                output.push('\n');
                result_count += 1;
            }

            if truncated {
                let _ = child.kill().await;
            }
            let status = child
                .wait()
                .await
                .map_err(|error| ToolError::execution(format!("failed to wait for rg: {error}")))?;
            let stderr = stderr_task
                .await
                .map_err(|error| ToolError::execution(format!("rg stderr task failed: {error}")))?
                .map_err(|error| {
                    ToolError::execution(format!("failed to read rg stderr: {error}"))
                })?;

            if truncated {
                output.push_str("[grep results truncated]\n");
                return Ok(output);
            }
            if !status.success() && status.code() != Some(1) {
                let message = String::from_utf8_lossy(&stderr);
                return Err(ToolError::execution(format!(
                    "rg failed with {status}: {}",
                    message.trim()
                )));
            }
            if output.is_empty() {
                Ok("No matches found".to_string())
            } else {
                Ok(output)
            }
        })
    }
}

async fn read_stderr(reader: impl AsyncRead + Unpin) -> io::Result<Vec<u8>> {
    let mut reader = reader;
    let mut captured = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            return Ok(captured);
        }
        let remaining = MAX_ERROR_BYTES.saturating_sub(captured.len());
        captured.extend_from_slice(&buffer[..read.min(remaining)]);
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path, time::Duration};

    use serde_json::Value;
    use tempfile::tempdir;

    use super::*;
    use crate::tools::{ToolRegistry, ToolRegistryConfig, ToolResult};

    fn registry(root: &Path) -> ToolRegistry {
        registry_with_tool(root, GrepTool::new(), Duration::from_secs(30))
    }

    fn registry_with_tool(root: &Path, tool: GrepTool, timeout: Duration) -> ToolRegistry {
        let mut registry = ToolRegistry::with_config(ToolRegistryConfig {
            context: ToolContext::new(root),
            default_timeout: timeout,
            ..ToolRegistryConfig::default()
        });
        registry.register(tool).unwrap();
        registry
    }

    async fn execute(registry: &ToolRegistry, arguments: Value) -> ToolResult {
        registry.execute("grep", &arguments.to_string()).await
    }

    #[tokio::test]
    async fn searches_regex_with_glob_case_and_ignore_rules() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("a.rs"), "Alpha\nbeta alpha\n").unwrap();
        fs::write(root.path().join("b.txt"), "alpha text\n").unwrap();
        fs::write(root.path().join("ignored.txt"), "alpha ignored\n").unwrap();
        fs::write(root.path().join(".hidden"), "alpha hidden\n").unwrap();
        fs::write(root.path().join("binary"), b"alpha\0hidden").unwrap();
        fs::write(root.path().join(".ignore"), "ignored.txt\n").unwrap();
        let registry = registry(root.path());

        let rust_only = execute(
            &registry,
            json!({"pattern": "alpha", "ignore_case": true, "glob": "*.rs"}),
        )
        .await;
        let defaults = execute(&registry, json!({"pattern": "alpha"})).await;

        assert!(!rust_only.is_error, "{}", rust_only.content);
        assert!(rust_only.content.contains("a.rs:1:Alpha"));
        assert!(rust_only.content.contains("a.rs:2:beta alpha"));
        assert!(!rust_only.content.contains("b.txt"));
        assert!(!defaults.is_error, "{}", defaults.content);
        assert!(defaults.content.contains("b.txt:1:alpha text"));
        assert!(!defaults.content.contains("ignored.txt"));
        assert!(!defaults.content.contains(".hidden"));
        assert!(!defaults.content.contains("binary"));
    }

    #[tokio::test]
    async fn limits_results_and_marks_truncation() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("many.txt"), "one\ntwo\nthree\n").unwrap();
        let registry = registry(root.path());

        let result = execute(&registry, json!({"pattern": "o|t", "max_results": 2})).await;

        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("many.txt:1:one"));
        assert!(result.content.contains("many.txt:2:two"));
        assert!(!result.content.contains("many.txt:3:three"));
        assert!(result.content.contains("[grep results truncated]"));
    }

    #[tokio::test]
    async fn handles_no_matches_invalid_regex_and_outside_paths() {
        let base = tempdir().unwrap();
        let root = base.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("file.txt"), "text").unwrap();
        fs::write(base.path().join("outside.txt"), "text").unwrap();
        let registry = registry(&root);

        let no_matches = execute(&registry, json!({"pattern": "missing"})).await;
        let invalid = execute(&registry, json!({"pattern": "["})).await;
        let outside = execute(
            &registry,
            json!({"pattern": "text", "path": "../outside.txt"}),
        )
        .await;

        assert_eq!(no_matches, ToolResult::success("No matches found"));
        assert!(invalid.is_error);
        assert!(invalid.content.contains("rg failed"));
        assert!(outside.is_error);
        assert!(outside.content.contains("escapes working directory"));
    }

    #[tokio::test]
    async fn reports_missing_ripgrep_binary() {
        let root = tempdir().unwrap();
        let tool = GrepTool {
            command: root.path().join("missing-rg"),
        };
        let registry = registry_with_tool(root.path(), tool, Duration::from_secs(30));

        let result = execute(&registry, json!({"pattern": "text"})).await;

        assert!(result.is_error);
        assert!(result.content.contains("install ripgrep"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_execution_kills_search_process() {
        use std::{os::unix::fs::PermissionsExt, sync::Arc};

        let root = tempdir().unwrap();
        let script = root.path().join("slow-rg.sh");
        let pid_file = root.path().join("slow-rg.pid");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n",
                pid_file.display()
            ),
        )
        .unwrap();
        let mut permissions = fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&script, permissions).unwrap();
        let tool = GrepTool { command: script };
        let registry = Arc::new(registry_with_tool(
            root.path(),
            tool,
            Duration::from_secs(30),
        ));
        let task = {
            let registry = Arc::clone(&registry);
            tokio::spawn(async move { execute(&registry, json!({"pattern": "text"})).await })
        };

        let mut started = false;
        for _ in 0..100 {
            if pid_file.exists() {
                started = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(started, "search process did not start");
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());

        let pid = fs::read_to_string(&pid_file).unwrap();
        let pid = pid.trim();
        for attempt in 0..50 {
            let status = std::process::Command::new("ps")
                .args(["-p", pid, "-o", "stat="])
                .output()
                .unwrap();
            let state = String::from_utf8_lossy(&status.stdout);
            if !status.status.success() || state.trim().is_empty() || state.starts_with('Z') {
                return;
            }
            assert!(
                attempt < 49,
                "search process {pid} is still running: {state}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}
