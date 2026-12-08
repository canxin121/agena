use std::{collections::HashMap, fs, path::PathBuf, time::SystemTime};

#[derive(Debug, Clone, PartialEq, Eq)]
/// A path stamp tracked by the file watcher.
pub struct WatchPathStamp {
    pub exists: bool,
    pub modified: Option<SystemTime>,
}

/// Captures filesystem modification stamps for each path in `paths`.
pub fn capture_watch_path_stamps(paths: &[PathBuf]) -> HashMap<PathBuf, WatchPathStamp> {
    paths
        .iter()
        .cloned()
        .map(|path| {
            let stamp = match fs::metadata(&path) {
                Ok(metadata) => {
                    let modified = match metadata.modified() {
                        Ok(modified) => Some(modified),
                        Err(error) => {
                            tracing::warn!(
                                path = %path.display(),
                                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                    "failed to read a watched path's modification time",
                                    &error,
                                ),
                                "watched path modification time is unavailable"
                            );
                            None
                        }
                    };
                    WatchPathStamp {
                        exists: true,
                        modified,
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => WatchPathStamp {
                    exists: false,
                    modified: None,
                },
                Err(error) => {
                    tracing::warn!(
                        path = %path.display(),
                        diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                            "failed to inspect a watched path",
                            &error,
                        ),
                        "watched path metadata is unavailable"
                    );
                    WatchPathStamp {
                        exists: false,
                        modified: None,
                    }
                }
            };
            (path, stamp)
        })
        .collect()
}

/// Returns the sorted list of paths whose stamps differ between `previous` and `current`.
pub fn diff_watch_path_stamps(
    previous: &HashMap<PathBuf, WatchPathStamp>,
    current: &HashMap<PathBuf, WatchPathStamp>,
) -> Vec<PathBuf> {
    let mut changed = current
        .iter()
        .filter_map(|(path, stamp)| (previous.get(path) != Some(stamp)).then_some(path.clone()))
        .collect::<Vec<_>>();

    changed.extend(
        previous
            .keys()
            .filter(|path| !current.contains_key(*path))
            .cloned(),
    );
    changed.sort();
    changed.dedup();
    changed
}
