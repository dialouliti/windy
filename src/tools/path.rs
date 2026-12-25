use std::{
    io,
    path::{Path, PathBuf},
};

use tokio::io::AsyncReadExt;

use super::{ToolContext, ToolError};

pub(crate) const MAX_FILE_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct ResolvedPath {
    root: PathBuf,
    pub(crate) path: PathBuf,
    pub(crate) existed: bool,
}

impl ResolvedPath {
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn relative(&self) -> String {
        let relative = self.path.strip_prefix(&self.root).unwrap_or(&self.path);
        if relative.as_os_str().is_empty() {
            ".".to_string()
        } else {
            relative.display().to_string()
        }
    }
}

pub(crate) fn existing_file(context: &ToolContext, raw: &str) -> Result<ResolvedPath, ToolError> {
    let resolved = existing_path(context, raw)?;
    if !resolved.path.is_file() {
        return Err(ToolError::execution(format!(
            "path is not a regular file: {raw}"
        )));
    }
    Ok(resolved)
}

pub(crate) fn existing_search_path(
    context: &ToolContext,
    raw: &str,
) -> Result<ResolvedPath, ToolError> {
    existing_path(context, raw)
}

pub(crate) fn writable_path(context: &ToolContext, raw: &str) -> Result<ResolvedPath, ToolError> {
    if raw.is_empty() {
        return Err(ToolError::execution("path must not be empty"));
    }
    let root = canonical_root(context)?;
    let candidate = candidate(&root, raw);
    match candidate.canonicalize() {
        Ok(path) => {
            ensure_within(&root, &path, raw)?;
            Ok(ResolvedPath {
                root,
                path,
                existed: true,
            })
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = candidate.parent().ok_or_else(|| {
                ToolError::execution(format!("path has no parent directory: {raw}"))
            })?;
            let parent = parent.canonicalize().map_err(|error| {
                ToolError::execution(format!(
                    "failed to resolve parent directory for {raw}: {error}"
                ))
            })?;
            ensure_within(&root, &parent, raw)?;
            let file_name = candidate
                .file_name()
                .ok_or_else(|| ToolError::execution(format!("path is not a file: {raw}")))?;
            Ok(ResolvedPath {
                root,
                path: parent.join(file_name),
                existed: false,
            })
        }
        Err(error) => Err(ToolError::execution(format!(
            "failed to resolve path {raw}: {error}"
        ))),
    }
}

pub(crate) async fn read_utf8(path: &Path) -> Result<String, ToolError> {
    let metadata = tokio::fs::metadata(path).await.map_err(|error| {
        ToolError::execution(format!("failed to stat {}: {error}", path.display()))
    })?;
    if !metadata.is_file() {
        return Err(ToolError::execution(format!(
            "path is not a regular file: {}",
            path.display()
        )));
    }
    if metadata.len() > MAX_FILE_BYTES as u64 {
        return Err(file_too_large(path));
    }

    let file = tokio::fs::File::open(path).await.map_err(|error| {
        ToolError::execution(format!("failed to open {}: {error}", path.display()))
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| {
            ToolError::execution(format!("failed to read {}: {error}", path.display()))
        })?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(file_too_large(path));
    }
    String::from_utf8(bytes)
        .map_err(|_| ToolError::execution(format!("file is not valid UTF-8: {}", path.display())))
}

fn existing_path(context: &ToolContext, raw: &str) -> Result<ResolvedPath, ToolError> {
    if raw.is_empty() {
        return Err(ToolError::execution("path must not be empty"));
    }
    let root = canonical_root(context)?;
    let path = candidate(&root, raw)
        .canonicalize()
        .map_err(|error| ToolError::execution(format!("failed to resolve path {raw}: {error}")))?;
    ensure_within(&root, &path, raw)?;
    Ok(ResolvedPath {
        root,
        path,
        existed: true,
    })
}

fn canonical_root(context: &ToolContext) -> Result<PathBuf, ToolError> {
    context.cwd().canonicalize().map_err(|error| {
        ToolError::execution(format!(
            "failed to resolve working directory {}: {error}",
            context.cwd().display()
        ))
    })
}

fn candidate(root: &Path, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

fn ensure_within(root: &Path, path: &Path, raw: &str) -> Result<(), ToolError> {
    if path.starts_with(root) {
        Ok(())
    } else {
        Err(ToolError::execution(format!(
            "path escapes working directory: {raw}"
        )))
    }
}

fn file_too_large(path: &Path) -> ToolError {
    ToolError::execution(format!("file exceeds the 10 MiB limit: {}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn resolves_relative_absolute_and_new_paths_inside_root() {
        let base = tempdir().unwrap();
        let root = base.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("existing.txt"), "text").unwrap();
        let context = ToolContext::new(&root);

        let relative = existing_file(&context, "existing.txt").unwrap();
        let absolute =
            existing_file(&context, root.join("existing.txt").to_str().unwrap()).unwrap();
        let new = writable_path(&context, "new.txt").unwrap();

        assert_eq!(
            relative.path,
            root.join("existing.txt").canonicalize().unwrap()
        );
        assert_eq!(absolute.path, relative.path);
        assert_eq!(relative.relative(), "existing.txt");
        assert_eq!(new.path, root.canonicalize().unwrap().join("new.txt"));
        assert!(!new.existed);
    }

    #[test]
    fn rejects_escape_missing_parent_and_non_file() {
        let base = tempdir().unwrap();
        let root = base.path().join("root");
        let outside = base.path().join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "secret").unwrap();
        let context = ToolContext::new(&root);

        let traversal = existing_file(&context, "../outside/secret.txt").unwrap_err();
        let absolute =
            existing_file(&context, outside.join("secret.txt").to_str().unwrap()).unwrap_err();
        let missing_parent = writable_path(&context, "missing/file.txt").unwrap_err();
        let directory = existing_file(&context, ".").unwrap_err();

        assert!(traversal.to_string().contains("escapes working directory"));
        assert!(absolute.to_string().contains("escapes working directory"));
        assert!(missing_parent.to_string().contains("parent directory"));
        assert!(directory.to_string().contains("not a regular file"));
    }

    #[cfg(unix)]
    #[test]
    fn confines_symlinks_and_writes_to_canonical_target() {
        use std::os::unix::fs::symlink;

        let base = tempdir().unwrap();
        let root = base.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("target.txt"), "inside").unwrap();
        fs::write(base.path().join("outside.txt"), "outside").unwrap();
        symlink(root.join("target.txt"), root.join("inside-link")).unwrap();
        symlink(base.path().join("outside.txt"), root.join("outside-link")).unwrap();
        let context = ToolContext::new(&root);

        let inside = writable_path(&context, "inside-link").unwrap();
        let outside = existing_file(&context, "outside-link").unwrap_err();

        assert_eq!(inside.path, root.join("target.txt").canonicalize().unwrap());
        assert!(inside.existed);
        assert!(outside.to_string().contains("escapes working directory"));
    }
}
