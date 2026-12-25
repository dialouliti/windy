pub mod bash;
mod edit;
mod grep;
mod path;
mod read;

use bash::BashToolConfig;
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

pub const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_MAX_TOOL_RESULT_BYTES: usize = 1024 * 1024;
const TRUNCATION_MARKER: &str = "\n...[tool result truncated]...\n";

pub type ToolFuture<'a> = Pin<Box<dyn Future<Output = Result<String, ToolError>> + Send + 'a>>;

pub trait Tool: Send + Sync {
    fn definition(&self) -> ToolSpec;

    fn timeout(&self) -> Option<Duration> {
        None
    }

    fn execute<'a>(&'a self, arguments: Value, context: &'a ToolContext) -> ToolFuture<'a>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolContext {
    pub cwd: PathBuf,
}

impl ToolContext {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self { cwd: cwd.into() }
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }
}

impl Default for ToolContext {
    fn default() -> Self {
        Self::new(".")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRegistryConfig {
    pub context: ToolContext,
    pub default_timeout: Duration,
    pub max_result_bytes: usize,
    pub bash: BashToolConfig,
}

impl Default for ToolRegistryConfig {
    fn default() -> Self {
        Self {
            context: ToolContext::default(),
            default_timeout: DEFAULT_TOOL_TIMEOUT,
            max_result_bytes: DEFAULT_MAX_TOOL_RESULT_BYTES,
            bash: BashToolConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolSpec {
    #[serde(rename = "type")]
    pub kind: ToolKind,
    pub function: ToolFunction,
}

impl ToolSpec {
    pub fn function(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
    ) -> Self {
        Self {
            kind: ToolKind::Function,
            function: ToolFunction {
                name: name.into(),
                description: description.into(),
                parameters,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolKind {
    Function,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolFunction {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Error)]
pub enum ToolError {
    #[error("tool is already registered: {0}")]
    DuplicateTool(String),
    #[error("unknown tool: {0}")]
    UnknownTool(String),
    #[error("invalid arguments for tool {name}: {source}")]
    InvalidArguments {
        name: String,
        source: serde_json::Error,
    },
    #[error("tool {name} timed out after {timeout_ms} ms")]
    Timeout { name: String, timeout_ms: u128 },
    #[error("{0}")]
    Execution(String),
}

impl ToolError {
    pub fn execution(message: impl Into<String>) -> Self {
        Self::Execution(message.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResult {
    pub is_error: bool,
    pub content: String,
}

impl ToolResult {
    pub fn success(content: impl Into<String>) -> Self {
        Self {
            is_error: false,
            content: content.into(),
        }
    }

    pub fn error(error: impl std::fmt::Display) -> Self {
        Self {
            is_error: true,
            content: error.to_string(),
        }
    }

    pub fn into_model_content(self) -> String {
        serde_json::to_string(&self).expect("serializing a tool result cannot fail")
    }

    fn limit_content(&mut self, max_bytes: usize) {
        if self.content.len() > max_bytes {
            self.content = truncate_to_bytes(&self.content, max_bytes);
        }
    }
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: Vec<Box<dyn Tool>>,
    config: ToolRegistryConfig,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_config(config: ToolRegistryConfig) -> Self {
        Self {
            tools: Vec::new(),
            config,
        }
    }

    pub fn with_builtins(config: ToolRegistryConfig) -> Result<Self, ToolError> {
        let bash_config = config.bash.clone();
        let mut registry = Self::with_config(config);
        registry.register(read::ReadTool)?;
        registry.register(edit::EditTool)?;
        registry.register(grep::GrepTool::new())?;
        registry.register(bash::BashTool::new(bash_config))?;
        Ok(registry)
    }

    pub fn register<T: Tool + 'static>(&mut self, tool: T) -> Result<(), ToolError> {
        let definition = tool.definition();
        let name = definition.function.name;
        if self
            .tools
            .iter()
            .any(|registered| registered.definition().function.name == name)
        {
            return Err(ToolError::DuplicateTool(name));
        }
        self.tools.push(Box::new(tool));
        Ok(())
    }

    pub fn definitions(&self) -> Vec<ToolSpec> {
        self.tools.iter().map(|tool| tool.definition()).collect()
    }

    pub async fn execute(&self, name: &str, arguments: &str) -> ToolResult {
        let mut result = match self
            .tools
            .iter()
            .find(|tool| tool.definition().function.name == name)
        {
            None => ToolResult::error(ToolError::UnknownTool(name.to_string())),
            Some(tool) => match serde_json::from_str(arguments) {
                Err(source) => ToolResult::error(ToolError::InvalidArguments {
                    name: name.to_string(),
                    source,
                }),
                Ok(arguments) => {
                    let timeout = tool.timeout().unwrap_or(self.config.default_timeout);
                    let execution = tool.execute(arguments, &self.config.context);
                    match tokio::time::timeout(timeout, execution).await {
                        Ok(Ok(content)) => ToolResult::success(content),
                        Ok(Err(error)) => ToolResult::error(error),
                        Err(_) => ToolResult::error(ToolError::Timeout {
                            name: name.to_string(),
                            timeout_ms: timeout.as_millis(),
                        }),
                    }
                }
            },
        };
        result.limit_content(self.config.max_result_bytes);
        result
    }
}

fn truncate_to_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    if max_bytes == 0 {
        return String::new();
    }
    if TRUNCATION_MARKER.len() >= max_bytes {
        return prefix_to_bytes(text, max_bytes);
    }

    let retained_bytes = max_bytes - TRUNCATION_MARKER.len();
    let head_bytes = retained_bytes / 2;
    let tail_bytes = retained_bytes - head_bytes;
    let head_end = previous_char_boundary(text, head_bytes);
    let mut tail_start = text.len() - tail_bytes;
    while !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }

    let mut result =
        String::with_capacity(head_end + TRUNCATION_MARKER.len() + text.len() - tail_start);
    result.push_str(&text[..head_end]);
    result.push_str(TRUNCATION_MARKER);
    result.push_str(&text[tail_start..]);
    result
}

fn prefix_to_bytes(text: &str, max_bytes: usize) -> String {
    text[..previous_char_boundary(text, max_bytes)].to_string()
}

fn previous_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    use serde_json::json;
    use tokio::sync::oneshot;

    use super::*;

    struct TestTool {
        name: &'static str,
        fails: bool,
    }

    impl TestTool {
        fn new(name: &'static str) -> Self {
            Self { name, fails: false }
        }
    }

    impl Tool for TestTool {
        fn definition(&self) -> ToolSpec {
            ToolSpec::function(self.name, "Test tool", json!({"type": "object"}))
        }

        fn execute<'a>(&'a self, arguments: Value, _context: &'a ToolContext) -> ToolFuture<'a> {
            Box::pin(async move {
                if self.fails {
                    Err(ToolError::execution("test failure"))
                } else {
                    Ok(arguments.to_string())
                }
            })
        }
    }

    struct OutputTool {
        output: String,
        fails: bool,
    }

    impl Tool for OutputTool {
        fn definition(&self) -> ToolSpec {
            ToolSpec::function("output", "Return output", json!({"type": "object"}))
        }

        fn execute<'a>(&'a self, _arguments: Value, _context: &'a ToolContext) -> ToolFuture<'a> {
            Box::pin(async move {
                if self.fails {
                    Err(ToolError::execution(self.output.clone()))
                } else {
                    Ok(self.output.clone())
                }
            })
        }
    }

    struct PendingTool {
        timeout: Option<Duration>,
    }

    impl Tool for PendingTool {
        fn definition(&self) -> ToolSpec {
            ToolSpec::function("pending", "Wait forever", json!({"type": "object"}))
        }

        fn timeout(&self) -> Option<Duration> {
            self.timeout
        }

        fn execute<'a>(&'a self, _arguments: Value, _context: &'a ToolContext) -> ToolFuture<'a> {
            Box::pin(async { std::future::pending().await })
        }
    }

    struct DropGuard(Arc<AtomicBool>);

    impl Drop for DropGuard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    struct CancellationTool {
        started: Mutex<Option<oneshot::Sender<()>>>,
        dropped: Arc<AtomicBool>,
    }

    impl Tool for CancellationTool {
        fn definition(&self) -> ToolSpec {
            ToolSpec::function("cancel", "Wait until cancelled", json!({"type": "object"}))
        }

        fn execute<'a>(&'a self, _arguments: Value, _context: &'a ToolContext) -> ToolFuture<'a> {
            let started = self.started.lock().unwrap().take();
            Box::pin(async move {
                let _guard = DropGuard(self.dropped.clone());
                started
                    .expect("cancellation tool is called once")
                    .send(())
                    .unwrap();
                std::future::pending().await
            })
        }
    }

    #[test]
    fn builtin_registry_exposes_builtin_tools() {
        let registry = ToolRegistry::with_builtins(ToolRegistryConfig::default()).unwrap();
        let names: Vec<String> = registry
            .definitions()
            .into_iter()
            .map(|definition| definition.function.name)
            .collect();

        assert_eq!(names, ["read", "edit", "grep", "bash"]);
    }

    #[test]
    fn registry_returns_definitions_and_rejects_duplicates() {
        let mut registry = ToolRegistry::new();
        registry.register(TestTool::new("first")).unwrap();
        registry.register(TestTool::new("second")).unwrap();

        let definitions = registry.definitions();
        assert_eq!(definitions.len(), 2);
        assert_eq!(definitions[0].function.name, "first");
        assert_eq!(definitions[1].function.name, "second");
        assert!(matches!(
            registry.register(TestTool::new("first")),
            Err(ToolError::DuplicateTool(name)) if name == "first"
        ));
    }

    #[tokio::test]
    async fn registry_routes_arguments_and_returns_success() {
        let mut registry = ToolRegistry::new();
        registry.register(TestTool::new("echo")).unwrap();

        let result = registry.execute("echo", "{\"text\":\"hi\"}").await;
        assert_eq!(result, ToolResult::success("{\"text\":\"hi\"}".to_string()));
        assert_eq!(
            result.into_model_content(),
            "{\"is_error\":false,\"content\":\"{\\\"text\\\":\\\"hi\\\"}\"}"
        );
    }

    #[tokio::test]
    async fn registry_converts_call_errors_to_tool_results() {
        let mut registry = ToolRegistry::new();
        registry.register(TestTool::new("echo")).unwrap();
        registry
            .register(TestTool {
                name: "fails",
                fails: true,
            })
            .unwrap();

        let unknown = registry.execute("missing", "{}").await;
        assert!(unknown.is_error);
        assert!(unknown.content.contains("unknown tool: missing"));

        let invalid = registry.execute("echo", "not-json").await;
        assert!(invalid.is_error);
        assert!(invalid.content.contains("invalid arguments for tool echo"));

        let failed = registry.execute("fails", "{}").await;
        assert_eq!(failed, ToolResult::error("test failure"));
    }

    #[tokio::test]
    async fn passes_working_directory_to_tools() {
        struct CurrentDirectoryTool;

        impl Tool for CurrentDirectoryTool {
            fn definition(&self) -> ToolSpec {
                ToolSpec::function("cwd", "Return cwd", json!({"type": "object"}))
            }

            fn execute<'a>(
                &'a self,
                _arguments: Value,
                context: &'a ToolContext,
            ) -> ToolFuture<'a> {
                Box::pin(async move { Ok(context.cwd().display().to_string()) })
            }
        }

        let config = ToolRegistryConfig {
            context: ToolContext::new("/work/project"),
            ..ToolRegistryConfig::default()
        };
        let mut registry = ToolRegistry::with_config(config);
        registry.register(CurrentDirectoryTool).unwrap();

        let result = registry.execute("cwd", "{}").await;
        assert_eq!(result, ToolResult::success("/work/project"));
    }

    #[tokio::test]
    async fn applies_default_timeout_and_per_tool_override() {
        let config = ToolRegistryConfig {
            default_timeout: Duration::from_millis(10),
            ..ToolRegistryConfig::default()
        };
        let mut registry = ToolRegistry::with_config(config);
        registry.register(PendingTool { timeout: None }).unwrap();

        let result =
            tokio::time::timeout(Duration::from_secs(1), registry.execute("pending", "{}"))
                .await
                .expect("default timeout should finish");
        assert!(result.is_error);
        assert!(result.content.contains("pending"));
        assert!(result.content.contains("timed out after 10 ms"));

        let config = ToolRegistryConfig {
            default_timeout: Duration::from_secs(60),
            ..ToolRegistryConfig::default()
        };
        let mut registry = ToolRegistry::with_config(config);
        registry
            .register(PendingTool {
                timeout: Some(Duration::from_millis(10)),
            })
            .unwrap();

        let result =
            tokio::time::timeout(Duration::from_secs(1), registry.execute("pending", "{}"))
                .await
                .expect("tool timeout override should finish");
        assert!(result.is_error);
        assert!(result.content.contains("timed out after 10 ms"));
    }

    #[tokio::test]
    async fn limits_success_and_error_results_at_utf8_boundaries() {
        let output = format!("{}конец🙂", "begin-🙂".repeat(100));
        for fails in [false, true] {
            let config = ToolRegistryConfig {
                max_result_bytes: 80,
                ..ToolRegistryConfig::default()
            };
            let mut registry = ToolRegistry::with_config(config);
            registry
                .register(OutputTool {
                    output: output.clone(),
                    fails,
                })
                .unwrap();

            let result = registry.execute("output", "{}").await;
            assert_eq!(result.is_error, fails);
            assert!(result.content.len() <= 80);
            assert!(result.content.starts_with("begin-"));
            assert!(result.content.ends_with("конец🙂"));
            assert!(result.content.contains(TRUNCATION_MARKER));
        }
    }

    #[tokio::test]
    async fn very_small_result_limit_returns_bounded_valid_utf8() {
        let config = ToolRegistryConfig {
            max_result_bytes: 1,
            ..ToolRegistryConfig::default()
        };
        let mut registry = ToolRegistry::with_config(config);
        registry
            .register(OutputTool {
                output: "🙂🙂🙂".to_string(),
                fails: false,
            })
            .unwrap();

        let result = registry.execute("output", "{}").await;
        assert!(result.content.len() <= 1);
        assert_eq!(result.content, "");
    }

    #[tokio::test]
    async fn dropping_execution_drops_tool_future() {
        let (started_tx, started_rx) = oneshot::channel();
        let dropped = Arc::new(AtomicBool::new(false));
        let mut registry = ToolRegistry::new();
        registry
            .register(CancellationTool {
                started: Mutex::new(Some(started_tx)),
                dropped: Arc::clone(&dropped),
            })
            .unwrap();
        let registry = Arc::new(registry);

        let task = {
            let registry = Arc::clone(&registry);
            tokio::spawn(async move { registry.execute("cancel", "{}").await })
        };
        started_rx.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(dropped.load(Ordering::SeqCst));
    }
}
