//! Session-authorized filesystem operations (`$.fs`) shared by Claude Code Mods
//! and sandboxed Cordis Node.js `node:fs` shims. Every path access is checked
//! against Agena's `HostClient::require_path_permission` before any I/O occurs.

use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};

use agena_plugin_sdk::{
    HostClient,
    host_api::{PathPermissionQuery, current_host_callback_context},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::Deserialize;
use serde_json::{Value, json};

const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_READDIR_ENTRIES: usize = 1024;

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum FsOp {
    ReadText {
        path: String,
    },
    ReadBytes {
        path: String,
    },
    WriteText {
        path: String,
        content: String,
        #[serde(default)]
        append: bool,
    },
    WriteBytes {
        path: String,
        base64: String,
        #[serde(default)]
        append: bool,
    },
    Stat {
        path: String,
        #[serde(default)]
        nofollow: bool,
    },
    Readdir {
        path: String,
    },
    Exists {
        path: String,
    },
    Mkdir {
        path: String,
        #[serde(default)]
        recursive: bool,
    },
    Remove {
        path: String,
        #[serde(default)]
        recursive: bool,
        #[serde(default)]
        force: bool,
    },
    Realpath {
        path: String,
    },
}

fn resolve_target_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("path must be a non-empty UTF-8 string without NUL bytes".into());
    }
    let path = Path::new(trimmed);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        let workspace = current_host_callback_context()
            .and_then(|ctx| ctx.workspace_root)
            .filter(|root| !root.is_empty())
            .ok_or_else(|| "relative path requires an active workspace root".to_owned())?;
        PathBuf::from(workspace).join(path)
    };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err("path escapes root directory".into());
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    Ok(normalized)
}

fn canonical_check_path(path: &Path) -> PathBuf {
    if let Ok(actual) = fs::canonicalize(path) {
        return actual;
    }
    if let Some(parent) = path.parent()
        && let Ok(canonical_parent) = fs::canonicalize(parent)
        && let Some(name) = path.file_name()
    {
        return canonical_parent.join(name);
    }
    path.to_path_buf()
}

pub(crate) async fn execute(host: &dyn HostClient, op: FsOp) -> Result<Value, String> {
    let error = |err: agena_plugin_sdk::PluginError| err.failure.user.fallback;
    match op {
        FsOp::ReadText { path } => {
            let target = resolve_target_path(&path)?;
            let checked = canonical_check_path(&target);
            host.require_path_permission(PathPermissionQuery::read(checked.to_string_lossy()))
                .await
                .map_err(error)?;
            tokio::task::spawn_blocking(move || {
                let bytes = read_bounded(&checked)?;
                String::from_utf8(bytes).map_err(|_| "file is not valid UTF-8".to_owned())
            })
            .await
            .map_err(|e| e.to_string())?
            .map(Value::String)
        }
        FsOp::ReadBytes { path } => {
            let target = resolve_target_path(&path)?;
            let checked = canonical_check_path(&target);
            host.require_path_permission(PathPermissionQuery::read(checked.to_string_lossy()))
                .await
                .map_err(error)?;
            tokio::task::spawn_blocking(move || {
                let bytes = read_bounded(&checked)?;
                Ok::<_, String>(json!({
                    "base64": BASE64.encode(&bytes),
                    "bytes": bytes.len(),
                }))
            })
            .await
            .map_err(|e| e.to_string())?
        }
        FsOp::WriteText {
            path,
            content,
            append,
        } => {
            if content.len() > MAX_FILE_BYTES {
                return Err(format!("write exceeds {MAX_FILE_BYTES} byte limit"));
            }
            let target = resolve_target_path(&path)?;
            let checked = canonical_check_path(&target);
            host.require_path_permission(PathPermissionQuery::write(checked.to_string_lossy()))
                .await
                .map_err(error)?;
            let bytes = content.into_bytes();
            let len = bytes.len();
            tokio::task::spawn_blocking(move || write_bounded(&checked, &bytes, append))
                .await
                .map_err(|e| e.to_string())??;
            Ok(json!({ "bytes": len }))
        }
        FsOp::WriteBytes {
            path,
            base64,
            append,
        } => {
            let bytes = BASE64
                .decode(base64.as_bytes())
                .map_err(|e| format!("invalid base64 payload: {e}"))?;
            if bytes.len() > MAX_FILE_BYTES {
                return Err(format!("write exceeds {MAX_FILE_BYTES} byte limit"));
            }
            let target = resolve_target_path(&path)?;
            let checked = canonical_check_path(&target);
            host.require_path_permission(PathPermissionQuery::write(checked.to_string_lossy()))
                .await
                .map_err(error)?;
            let len = bytes.len();
            tokio::task::spawn_blocking(move || write_bounded(&checked, &bytes, append))
                .await
                .map_err(|e| e.to_string())??;
            Ok(json!({ "bytes": len }))
        }
        FsOp::Stat { path, nofollow } => {
            let target = resolve_target_path(&path)?;
            let checked = canonical_check_path(&target);
            host.require_path_permission(PathPermissionQuery::read(checked.to_string_lossy()))
                .await
                .map_err(error)?;
            tokio::task::spawn_blocking(move || {
                let meta = if nofollow {
                    fs::symlink_metadata(&target)
                } else {
                    fs::metadata(&checked)
                };
                match meta {
                    Ok(meta) => {
                        let mtime_ms = meta
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        Ok(json!({
                            "exists": true,
                            "isFile": meta.is_file(),
                            "isDirectory": meta.is_dir(),
                            "isSymbolicLink": meta.file_type().is_symlink(),
                            "size": meta.len(),
                            "mtimeMs": mtime_ms,
                        }))
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(json!({
                        "exists": false,
                        "isFile": false,
                        "isDirectory": false,
                        "isSymbolicLink": false,
                        "size": 0,
                        "mtimeMs": 0,
                    })),
                    Err(err) => Err(err.to_string()),
                }
            })
            .await
            .map_err(|e| e.to_string())?
        }
        FsOp::Exists { path } => {
            let target = resolve_target_path(&path)?;
            let checked = canonical_check_path(&target);
            host.require_path_permission(PathPermissionQuery::read(checked.to_string_lossy()))
                .await
                .map_err(error)?;
            let exists = tokio::task::spawn_blocking(move || checked.exists())
                .await
                .map_err(|e| e.to_string())?;
            Ok(Value::Bool(exists))
        }
        FsOp::Readdir { path } => {
            let target = resolve_target_path(&path)?;
            let checked = canonical_check_path(&target);
            host.require_path_permission(PathPermissionQuery::read(checked.to_string_lossy()))
                .await
                .map_err(error)?;
            tokio::task::spawn_blocking(move || {
                let mut entries = Vec::new();
                for entry in fs::read_dir(&checked).map_err(|e| e.to_string())? {
                    if entries.len() >= MAX_READDIR_ENTRIES {
                        break;
                    }
                    let entry = entry.map_err(|e| e.to_string())?;
                    let ft = entry.file_type().map_err(|e| e.to_string())?;
                    entries.push(json!({
                        "name": entry.file_name().to_string_lossy(),
                        "isFile": ft.is_file(),
                        "isDirectory": ft.is_dir(),
                        "isSymbolicLink": ft.is_symlink(),
                    }));
                }
                entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
                Ok::<_, String>(Value::Array(entries))
            })
            .await
            .map_err(|e| e.to_string())?
        }
        FsOp::Mkdir { path, recursive } => {
            let target = resolve_target_path(&path)?;
            let checked = canonical_check_path(&target);
            host.require_path_permission(PathPermissionQuery::write(checked.to_string_lossy()))
                .await
                .map_err(error)?;
            tokio::task::spawn_blocking(move || {
                if recursive {
                    fs::create_dir_all(&checked)
                } else {
                    fs::create_dir(&checked)
                }
                .map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| e.to_string())??;
            Ok(json!({ "ok": true }))
        }
        FsOp::Remove {
            path,
            recursive,
            force,
        } => {
            let target = resolve_target_path(&path)?;
            let checked = canonical_check_path(&target);
            host.require_path_permission(PathPermissionQuery::write(checked.to_string_lossy()))
                .await
                .map_err(error)?;
            tokio::task::spawn_blocking(move || {
                let meta = match fs::symlink_metadata(&checked) {
                    Ok(meta) => meta,
                    Err(err) if force && err.kind() == io::ErrorKind::NotFound => return Ok(()),
                    Err(err) => return Err(err.to_string()),
                };
                if meta.is_dir() {
                    if recursive {
                        fs::remove_dir_all(&checked).map_err(|e| e.to_string())
                    } else {
                        fs::remove_dir(&checked).map_err(|e| e.to_string())
                    }
                } else {
                    fs::remove_file(&checked).map_err(|e| e.to_string())
                }
            })
            .await
            .map_err(|e| e.to_string())??;
            Ok(json!({ "ok": true }))
        }
        FsOp::Realpath { path } => {
            let target = resolve_target_path(&path)?;
            let checked = canonical_check_path(&target);
            host.require_path_permission(PathPermissionQuery::read(checked.to_string_lossy()))
                .await
                .map_err(error)?;
            let resolved = tokio::task::spawn_blocking(move || {
                fs::canonicalize(&checked).map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| e.to_string())??;
            host.require_path_permission(PathPermissionQuery::read(resolved.to_string_lossy()))
                .await
                .map_err(error)?;
            Ok(Value::String(resolved.to_string_lossy().into_owned()))
        }
    }
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("target must be a regular file".into());
    }
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take((MAX_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(format!("file exceeds {MAX_FILE_BYTES} byte limit"));
    }
    Ok(bytes)
}

fn write_bounded(path: &Path, bytes: &[u8], append: bool) -> Result<(), String> {
    use std::io::Write as _;
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err("refusing to write through a symlink".into());
    }
    let mut options = fs::OpenOptions::new();
    options.create(true).write(true);
    if append {
        options.append(true);
    } else {
        options.truncate(true);
    }
    let mut file = options.open(path).map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())?;
    file.flush().map_err(|e| e.to_string())
}
