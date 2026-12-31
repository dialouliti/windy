use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Value, json};
use similar::TextDiff;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use super::{
    Tool, ToolContext, ToolError, ToolFuture, ToolSpec,
    path::{MAX_FILE_BYTES, ResolvedPath, existing_file, read_utf8, writable_path},
};

pub(crate) struct EditTool;

#[derive(Deserialize)]
#[serde(untagged)]
enum EditArguments {
    Replace(ReplaceArguments),
    Write(WriteArguments),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplaceArguments {
    path: String,
    old_string: String,
    new_string: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteArguments {
    path: String,
    content: String,
}

impl Tool for EditTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec::function(
            "edit",
            "Edit a UTF-8 file atomically and return a unified diff. Use either one exact replacement or a full-file write.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_string": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Text to replace exactly once; use together with new_string"
                    },
                    "new_string": {
                        "type": "string",
                        "description": "Replacement text; use together with old_string"
                    },
                    "content": {
                        "type": "string",
                        "description": "Complete file content; use instead of old_string and new_string"
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        )
    }

    fn execute<'a>(&'a self, arguments: Value, context: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments: EditArguments = serde_json::from_value(arguments).map_err(|error| {
                ToolError::execution(format!("invalid edit arguments: {error}"))
            })?;
            match arguments {
                EditArguments::Replace(arguments) => replace(context, arguments).await,
                EditArguments::Write(arguments) => write(context, arguments).await,
            }
        })
    }
}

async fn replace(context: &ToolContext, arguments: ReplaceArguments) -> Result<String, ToolError> {
    if arguments.old_string.is_empty() {
        return Err(ToolError::execution("old_string must not be empty"));
    }
    let path = existing_file(context, &arguments.path)?;
    let original = read_utf8(&path.path).await?;
    let matches = original.match_indices(&arguments.old_string).count();
    match matches {
        0 => {
            return Err(ToolError::execution(format!(
                "old_string was not found in {}",
                path.relative()
            )));
        }
        1 => {}
        count => {
            return Err(ToolError::execution(format!(
                "old_string is ambiguous in {}: found {count} occurrences; provide more context",
                path.relative()
            )));
        }
    }

    let updated = original.replacen(&arguments.old_string, &arguments.new_string, 1);
    finish_edit(path, Some(original), updated).await
}

async fn write(context: &ToolContext, arguments: WriteArguments) -> Result<String, ToolError> {
    let path = writable_path(context, &arguments.path)?;
    let original = if path.existed {
        Some(read_utf8(&path.path).await?)
    } else {
        None
    };
    finish_edit(path, original, arguments.content).await
}

async fn finish_edit(
    path: ResolvedPath,
    original: Option<String>,
    updated: String,
) -> Result<String, ToolError> {
    if updated.len() > MAX_FILE_BYTES {
        return Err(ToolError::execution(format!(
            "edited file exceeds the 10 MiB limit: {}",
            path.relative()
        )));
    }
    if original.as_deref() == Some(updated.as_str()) {
        return Ok(format!("No changes: {}", path.relative()));
    }

    let relative = path.relative();
    let old_label = if original.is_some() {
        format!("a/{relative}")
    } else {
        "/dev/null".to_string()
    };
    let new_label = format!("b/{relative}");
    let diff = TextDiff::from_lines(original.as_deref().unwrap_or(""), &updated)
        .unified_diff()
        .context_radius(3)
        .header(&old_label, &new_label)
        .to_string();

    write_atomically(&path, original.as_deref(), &updated).await?;
    Ok(diff)
}

async fn write_atomically(
    path: &ResolvedPath,
    original: Option<&str>,
    updated: &str,
) -> Result<(), ToolError> {
    let parent = path.path.parent().ok_or_else(|| {
        ToolError::execution(format!("path has no parent: {}", path.path.display()))
    })?;
    let file_name = path
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temporary_path = parent.join(format!(".{file_name}.windy-{}.tmp", Uuid::new_v4()));
    let mut guard = TemporaryPathGuard::new(temporary_path.clone());

    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary_path)
        .await
        .map_err(|error| {
            ToolError::execution(format!(
                "failed to create temporary file for {}: {error}",
                path.relative()
            ))
        })?;
    if original.is_some() {
        let permissions = tokio::fs::metadata(&path.path)
            .await
            .map_err(|error| {
                ToolError::execution(format!(
                    "failed to read permissions for {}: {error}",
                    path.relative()
                ))
            })?
            .permissions();
        file.set_permissions(permissions).await.map_err(|error| {
            ToolError::execution(format!(
                "failed to preserve permissions for {}: {error}",
                path.relative()
            ))
        })?;
    }
    file.write_all(updated.as_bytes()).await.map_err(|error| {
        ToolError::execution(format!("failed to write {}: {error}", path.relative()))
    })?;
    file.sync_all().await.map_err(|error| {
        ToolError::execution(format!("failed to sync {}: {error}", path.relative()))
    })?;
    drop(file);

    if let Some(expected) = original {
        let current = read_utf8(&path.path).await?;
        if current != expected {
            return Err(ToolError::execution(format!(
                "file changed during editing; no changes written: {}",
                path.relative()
            )));
        }
        tokio::fs::rename(&temporary_path, &path.path)
            .await
            .map_err(|error| {
                ToolError::execution(format!(
                    "failed to atomically replace {}: {error}",
                    path.relative()
                ))
            })?;
    } else {
        tokio::fs::hard_link(&temporary_path, &path.path)
            .await
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    ToolError::execution(format!(
                        "file appeared during editing; no changes written: {}",
                        path.relative()
                    ))
                } else {
                    ToolError::execution(format!(
                        "failed to atomically create {}: {error}",
                        path.relative()
                    ))
                }
            })?;
        tokio::fs::remove_file(&temporary_path)
            .await
            .map_err(|error| {
                ToolError::execution(format!(
                    "created {} but failed to remove temporary file: {error}",
                    path.relative()
                ))
            })?;
    }

    guard.disarm();
    Ok(())
}

struct TemporaryPathGuard {
    path: PathBuf,
    armed: bool,
}

impl TemporaryPathGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TemporaryPathGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use serde_json::Value;
    use tempfile::tempdir;

    use super::*;
    use crate::tools::{ToolRegistry, ToolRegistryConfig, ToolResult};

    fn registry(root: &Path) -> ToolRegistry {
        let mut registry = ToolRegistry::with_config(ToolRegistryConfig {
            context: ToolContext::new(root),
            ..ToolRegistryConfig::default()
        });
        registry.register(EditTool).unwrap();
        registry
    }

    async fn execute(registry: &ToolRegistry, arguments: Value) -> ToolResult {
        registry.execute("edit", &arguments.to_string()).await
    }

    #[test]
    fn exposes_openai_compatible_object_schema() {
        let definition = EditTool.definition();
        let parameters = definition.function.parameters;

        assert_eq!(parameters["type"], "object");
        assert_eq!(parameters["required"], json!(["path"]));
        assert_eq!(parameters["additionalProperties"], false);
        assert!(parameters.get("oneOf").is_none());
        assert!(parameters.get("anyOf").is_none());
        assert!(parameters.get("allOf").is_none());
        for property in ["path", "old_string", "new_string", "content"] {
            assert!(parameters["properties"].get(property).is_some());
        }
    }

    #[tokio::test]
    async fn rejects_incomplete_and_mixed_edit_forms() {
        let root = tempdir().unwrap();
        let registry = registry(root.path());

        for arguments in [
            json!({"path": "note.txt"}),
            json!({"path": "note.txt", "old_string": "before"}),
            json!({"path": "note.txt", "content": "content", "old_string": "before", "new_string": "after"}),
        ] {
            let result = execute(&registry, arguments).await;
            assert!(result.is_error);
            assert!(result.content.contains("invalid edit arguments"));
        }
        assert!(!root.path().join("note.txt").exists());
    }

    #[tokio::test]
    async fn replaces_one_exact_occurrence_and_returns_unified_diff() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("note.txt"), "before\nkeep\n").unwrap();
        let registry = registry(root.path());

        let result = execute(
            &registry,
            json!({"path": "note.txt", "old_string": "before", "new_string": "after"}),
        )
        .await;

        assert!(!result.is_error, "{}", result.content);
        assert!(result.content.contains("--- a/note.txt"));
        assert!(result.content.contains("+++ b/note.txt"));
        assert!(result.content.contains("-before"));
        assert!(result.content.contains("+after"));
        assert_eq!(
            fs::read_to_string(root.path().join("note.txt")).unwrap(),
            "after\nkeep\n"
        );
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn creates_and_overwrites_whole_files() {
        let root = tempdir().unwrap();
        let registry = registry(root.path());

        let created = execute(&registry, json!({"path": "new.txt", "content": "first\n"})).await;
        let overwritten =
            execute(&registry, json!({"path": "new.txt", "content": "second\n"})).await;

        assert!(!created.is_error, "{}", created.content);
        assert!(created.content.contains("--- /dev/null"));
        assert!(created.content.contains("+++ b/new.txt"));
        assert!(!overwritten.is_error, "{}", overwritten.content);
        assert_eq!(
            fs::read_to_string(root.path().join("new.txt")).unwrap(),
            "second\n"
        );
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn missing_and_ambiguous_replacements_leave_file_unchanged() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("note.txt"), "same same\n").unwrap();
        let registry = registry(root.path());

        let missing = execute(
            &registry,
            json!({"path": "note.txt", "old_string": "missing", "new_string": "new"}),
        )
        .await;
        let ambiguous = execute(
            &registry,
            json!({"path": "note.txt", "old_string": "same", "new_string": "new"}),
        )
        .await;

        assert!(missing.is_error);
        assert!(missing.content.contains("not found"));
        assert!(ambiguous.is_error);
        assert!(ambiguous.content.contains("found 2 occurrences"));
        assert_eq!(
            fs::read_to_string(root.path().join("note.txt")).unwrap(),
            "same same\n"
        );
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn no_op_does_not_rewrite_file() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("note.txt"), "same\n").unwrap();
        let registry = registry(root.path());

        let result = execute(
            &registry,
            json!({"path": "note.txt", "old_string": "same", "new_string": "same"}),
        )
        .await;

        assert_eq!(result, ToolResult::success("No changes: note.txt"));
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn concurrent_changes_and_new_file_conflicts_preserve_targets() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("existing.txt"), "actual").unwrap();
        let existing = writable_path(&ToolContext::new(root.path()), "existing.txt").unwrap();

        let conflict = write_atomically(&existing, Some("expected"), "updated")
            .await
            .unwrap_err();
        assert!(conflict.to_string().contains("changed during editing"));
        assert_eq!(
            fs::read_to_string(root.path().join("existing.txt")).unwrap(),
            "actual"
        );

        let context = ToolContext::new(root.path());
        let new = writable_path(&context, "new.txt").unwrap();
        fs::write(root.path().join("new.txt"), "competitor").unwrap();
        let conflict = write_atomically(&new, None, "updated").await.unwrap_err();
        assert!(
            conflict
                .to_string()
                .contains("file appeared during editing")
        );
        assert_eq!(
            fs::read_to_string(root.path().join("new.txt")).unwrap(),
            "competitor"
        );
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
    }

    #[tokio::test]
    async fn rejects_oversized_full_write_without_creating_file() {
        let root = tempdir().unwrap();
        let registry = registry(root.path());

        let result = execute(
            &registry,
            json!({"path": "large.txt", "content": "x".repeat(MAX_FILE_BYTES + 1)}),
        )
        .await;

        assert!(result.is_error);
        assert!(result.content.contains("10 MiB"));
        assert!(!root.path().join("large.txt").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn preserves_existing_file_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempdir().unwrap();
        let file = root.path().join("note.txt");
        fs::write(&file, "before").unwrap();
        let mut permissions = fs::metadata(&file).unwrap().permissions();
        permissions.set_mode(0o640);
        fs::set_permissions(&file, permissions).unwrap();
        let registry = registry(root.path());

        let result = execute(&registry, json!({"path": "note.txt", "content": "after"})).await;

        assert!(!result.is_error, "{}", result.content);
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }
}
