use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Tool, ToolContext, ToolError, ToolFuture, ToolSpec,
    path::{existing_file, read_utf8},
};

const DEFAULT_LINE_LIMIT: usize = 400;
const MAX_LINE_LIMIT: usize = 2000;

pub(crate) struct ReadTool;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArguments {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

impl Tool for ReadTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec::function(
            "read",
            "Read a UTF-8 text file with line numbers. Paths are confined to the working directory.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path relative to the working directory, or an absolute path inside it" },
                    "offset": { "type": "integer", "minimum": 1, "description": "First line to read (1-based), defaults to 1" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_LINE_LIMIT, "description": "Maximum number of lines, defaults to 400" }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        )
    }

    fn execute<'a>(&'a self, arguments: Value, context: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments: ReadArguments = serde_json::from_value(arguments).map_err(|error| {
                ToolError::execution(format!("invalid read arguments: {error}"))
            })?;
            let offset = arguments.offset.unwrap_or(1);
            let limit = arguments.limit.unwrap_or(DEFAULT_LINE_LIMIT);
            if offset == 0 {
                return Err(ToolError::execution("read offset must be at least 1"));
            }
            if limit == 0 || limit > MAX_LINE_LIMIT {
                return Err(ToolError::execution(format!(
                    "read limit must be between 1 and {MAX_LINE_LIMIT}"
                )));
            }

            let path = existing_file(context, &arguments.path)?;
            let text = read_utf8(&path.path).await?;
            let lines: Vec<&str> = text.lines().collect();
            let start = offset - 1;
            let end = start.saturating_add(limit).min(lines.len());
            let selected = lines.get(start..end).unwrap_or(&[]);

            let mut output = format!(
                "Path: {}\nTotal lines: {}\nOffset: {}\nReturned lines: {}\n",
                path.relative(),
                lines.len(),
                offset,
                selected.len()
            );
            for (index, line) in selected.iter().enumerate() {
                output.push_str(&format!("{} | {}\n", start + index + 1, line));
            }
            Ok(output)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use serde_json::Value;
    use tempfile::tempdir;

    use super::*;
    use crate::tools::{ToolRegistry, ToolRegistryConfig, ToolResult};

    async fn execute(root: &Path, arguments: Value) -> ToolResult {
        let mut registry = ToolRegistry::with_config(ToolRegistryConfig {
            context: ToolContext::new(root),
            ..ToolRegistryConfig::default()
        });
        registry.register(ReadTool).unwrap();
        registry.execute("read", &arguments.to_string()).await
    }

    #[tokio::test]
    async fn reads_a_numbered_line_range() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("file.txt"), "zero\none\ntwo\nthree\n").unwrap();

        let result = execute(
            root.path(),
            json!({"path": "file.txt", "offset": 2, "limit": 2}),
        )
        .await;

        assert!(!result.is_error);
        assert!(result.content.contains("Total lines: 4"));
        assert!(result.content.contains("Returned lines: 2"));
        assert!(result.content.contains("2 | one"));
        assert!(result.content.contains("3 | two"));
        assert!(!result.content.contains("4 | three"));
    }

    #[tokio::test]
    async fn handles_empty_files_and_ranges_past_eof() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("empty.txt"), "").unwrap();

        let empty = execute(root.path(), json!({"path": "empty.txt"})).await;
        let past_eof = execute(root.path(), json!({"path": "empty.txt", "offset": 10})).await;

        assert!(!empty.is_error);
        assert!(empty.content.contains("Total lines: 0"));
        assert!(empty.content.contains("Returned lines: 0"));
        assert!(!past_eof.is_error);
        assert!(past_eof.content.contains("Offset: 10"));
        assert!(past_eof.content.contains("Returned lines: 0"));
    }

    #[tokio::test]
    async fn rejects_invalid_ranges_and_unknown_fields() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("file.txt"), "text").unwrap();

        for arguments in [
            json!({"path": "file.txt", "offset": 0}),
            json!({"path": "file.txt", "limit": 0}),
            json!({"path": "file.txt", "limit": MAX_LINE_LIMIT + 1}),
            json!({"path": "file.txt", "unknown": true}),
        ] {
            let result = execute(root.path(), arguments).await;
            assert!(result.is_error, "arguments should fail: {result:?}");
        }
    }

    #[tokio::test]
    async fn rejects_non_utf8_and_oversized_files() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("binary.bin"), [0xff, 0xfe]).unwrap();
        let large = fs::File::create(root.path().join("large.txt")).unwrap();
        large
            .set_len(super::super::path::MAX_FILE_BYTES as u64 + 1)
            .unwrap();

        let binary = execute(root.path(), json!({"path": "binary.bin"})).await;
        let large = execute(root.path(), json!({"path": "large.txt"})).await;

        assert!(binary.is_error);
        assert!(binary.content.contains("not valid UTF-8"));
        assert!(large.is_error);
        assert!(large.content.contains("10 MiB"));
    }
}
