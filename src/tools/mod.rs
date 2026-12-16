use std::{future::Future, pin::Pin};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

pub type ToolFuture<'a> = Pin<Box<dyn Future<Output = Result<String, ToolError>> + Send + 'a>>;

pub trait Tool: Send + Sync {
    fn definition(&self) -> ToolSpec;
    fn execute(&self, arguments: Value) -> ToolFuture<'_>;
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
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: Vec<Box<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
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
        let Some(tool) = self
            .tools
            .iter()
            .find(|tool| tool.definition().function.name == name)
        else {
            return ToolResult::error(ToolError::UnknownTool(name.to_string()));
        };
        let arguments = match serde_json::from_str(arguments) {
            Ok(arguments) => arguments,
            Err(source) => {
                return ToolResult::error(ToolError::InvalidArguments {
                    name: name.to_string(),
                    source,
                });
            }
        };
        match tool.execute(arguments).await {
            Ok(content) => ToolResult::success(content),
            Err(error) => ToolResult::error(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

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

        fn execute(&self, arguments: Value) -> ToolFuture<'_> {
            Box::pin(async move {
                if self.fails {
                    Err(ToolError::execution("test failure"))
                } else {
                    Ok(arguments.to_string())
                }
            })
        }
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
}
