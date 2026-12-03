//! Worker protocol and bounded retrieval over an authorized source snapshot.

use std::{collections::VecDeque, path::Path};

use agena_memory_index::{MemoryIndex, RevisionedMemoryDocument};
use agena_plugin_host::sdk::host_api::HostProcessResources;
use agena_plugin_support::worker as native;
use agena_storage::{MemoryRepository, NewMemory};

use super::*;

const MAX_WORKSPACE_CACHES: usize = 16;
const MEMORY_CACHE_PREFIX: &str = "agena-native-worker-memory-index-";

type WorkspaceGate = Arc<tokio::sync::Mutex<WorkspaceWorker>>;

#[derive(Default)]
pub(super) struct WorkspaceWorkers {
    workspaces: std::sync::Mutex<VecDeque<(PathBuf, WorkspaceGate)>>,
}

#[derive(Default)]
struct WorkspaceWorker {
    native_cache: Option<tempfile::TempDir>,
}

impl WorkspaceWorkers {
    fn workspace(&self, root: &Path) -> SdkResult<WorkspaceGate> {
        let mut entries = self.workspaces.lock().map_err(PluginError::internal)?;
        let entry = entries
            .iter()
            .position(|(path, _)| path == root)
            .and_then(|position| entries.remove(position))
            .unwrap_or_else(|| (root.to_path_buf(), Arc::default()));
        let worker = entry.1.clone();
        entries.push_front(entry);
        // Preserve gates for in-flight calls, even during overlapping eviction.
        let mut evicted = Vec::new();
        while entries.len() > MAX_WORKSPACE_CACHES {
            let Some(position) = entries
                .iter()
                .rposition(|(_, worker)| Arc::strong_count(worker) == 1)
            else {
                break;
            };
            evicted.extend(entries.remove(position));
        }
        drop(entries);
        if !evicted.is_empty() {
            // A retired Tantivy directory can contain many segment files.
            drop(tokio::task::spawn_blocking(move || drop(evicted)));
        }
        Ok(worker)
    }
}

impl MemoryPlugin {
    pub(super) async fn run_store_operation<T: serde::de::DeserializeOwned>(
        &self,
        workspace: &Path,
        operation: MemoryWorkerOperation,
        interactive: bool,
    ) -> SdkResult<T> {
        let store = MemoryStore::for_workspace(workspace);
        let has_query = operation.has_search_query();
        let mutation = operation.is_mutation();
        let mut worker = if matches!(operation, MemoryWorkerOperation::Search { .. }) || mutation {
            Some(self.workers.workspace(store.dir())?.lock_owned().await)
        } else {
            None
        };
        let request = MemoryWorkerRequest {
            directory: store.dir().to_path_buf(),
            operation,
        };
        let value = if agena_plugin_support::sandbox_operations::enabled() {
            let host = self
                .host
                .get()
                .ok_or_else(|| PluginError::internal("memory permission host is unavailable"))?;
            let resources = HostProcessResources {
                reads: vec![store.dir().to_string_lossy().into_owned()],
                writes: if mutation {
                    vec![store.dir().to_string_lossy().into_owned()]
                } else {
                    Vec::new()
                },
                ..Default::default()
            };
            if has_query {
                let worker = worker.as_mut().expect("search holds its workspace gate");
                if worker.native_cache.is_none() {
                    worker.native_cache = Some(
                        run_memory_blocking(|| {
                            tempfile::Builder::new()
                                .prefix(MEMORY_CACHE_PREFIX)
                                .tempdir()
                                .map_err(|error| PluginError::internal_error(&error))
                        })
                        .await?,
                    );
                }
                let cache = worker
                    .native_cache
                    .as_ref()
                    .expect("search cache was created");
                crate::sandbox_worker::execute_with_cache(
                    host.as_ref(),
                    "memory.store",
                    memory_worker_value(request)?,
                    resources,
                    cache.path(),
                )
                .await?
            } else {
                native::execute_bundled_worker(
                    host.as_ref(),
                    "memory.store",
                    memory_worker_value(request)?,
                    resources,
                )
                .await?
            }
        } else {
            let read_access = self.permissions.read_filter(interactive)?;
            let write_access = self.permissions.write_filter(false)?;
            let can_read = read_access.predicate();
            let can_write = write_access.predicate();
            let index = has_query.then(|| MemoryIndex::for_workspace(workspace));
            let result = run_memory_blocking(move || {
                // The task owns its gate until it finishes, including after a
                // caller drops the future while synchronous I/O is in flight.
                let _worker = worker;
                execute_memory_request(
                    request,
                    &|path| can_read.allows(path),
                    &|path| can_write.allows(path),
                    index,
                )
            })
            .await;
            read_access.finish(write_access.finish(result))?
        };
        serde_json::from_value(value).map_err(|error| PluginError::internal_error(&error))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MemoryWorkerRequest {
    pub(super) directory: PathBuf,
    pub(super) operation: MemoryWorkerOperation,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum MemoryWorkerOperation {
    Recover,
    Get {
        name: String,
        session_id: Option<i64>,
        instance_id: Option<String>,
        offset: usize,
        limit: usize,
    },
    List {
        limit: usize,
        offset: usize,
        include_history: bool,
        session_id: Option<i64>,
        context: MemoryContext,
    },
    Search {
        query: String,
        limit: usize,
        interactive: bool,
        include_history: bool,
        session_id: Option<i64>,
        context: MemoryContext,
    },
    Write {
        name: String,
        content: String,
        description: String,
        kind: MemoryKind,
        expected: Option<String>,
        options: MemoryWriteOptions,
        session_id: Option<i64>,
        instance_id: Option<String>,
    },
    Delete {
        name: String,
        expected: String,
        session_id: Option<i64>,
        instance_id: Option<String>,
    },
}

impl MemoryWorkerOperation {
    fn is_mutation(&self) -> bool {
        matches!(
            self,
            Self::Recover | Self::Write { .. } | Self::Delete { .. }
        )
    }

    fn has_search_query(&self) -> bool {
        matches!(self, Self::Search { query, .. } if !query.trim().is_empty())
    }
}

fn memory_worker_value(value: impl Serialize) -> SdkResult<serde_json::Value> {
    serde_json::to_value(value).map_err(|error| PluginError::internal_error(&error))
}

pub(super) fn execute_memory_request(
    request: MemoryWorkerRequest,
    can_read: &dyn Fn(&std::path::Path) -> bool,
    can_write: &dyn Fn(&std::path::Path) -> bool,
    index: Option<MemoryIndex>,
) -> SdkResult<serde_json::Value> {
    let store = MemoryStore::at(request.directory);
    match request.operation {
        MemoryWorkerOperation::Recover => memory_worker_value(
            store
                .recover_pending(|path| can_read(path) && can_write(path))
                .map_err(memory_error_to_plugin)?,
        ),
        MemoryWorkerOperation::Get {
            name,
            session_id,
            instance_id,
            offset,
            limit,
        } => {
            let result: SdkResult<ToolInvokeOutput> = (|| {
                let repository: &dyn MemoryRepository = &store;
                let entry = repository
                    .get(name.as_str())
                    .map_err(memory_error_to_plugin)?;
                require_model_record_read(&entry, session_id, instance_id.as_deref())?;
                let output = memory_record_output(&entry, offset, limit);
                let payload = serde_json::to_value(&output)
                    .map_err(|err| PluginError::internal_error(&err))?;
                Ok(ToolInvokeOutput::from_parts(
                    format!("Read memory · {}", output.name),
                    format!("Loaded {}", output.name),
                    format_memory_entry(&output),
                    Some(payload),
                    std::collections::BTreeMap::new(),
                    Vec::new(),
                ))
            })();
            memory_worker_value(result?)
        }
        MemoryWorkerOperation::List {
            limit,
            offset,
            include_history,
            session_id,
            context,
        } => {
            let result: SdkResult<ToolInvokeOutput> = (|| {
                let entries = store
                    .list_filtered(can_read)
                    .map_err(memory_error_to_plugin)?
                    .into_iter()
                    .filter(|entry| {
                        memory_record_is_visible(entry, session_id, &context, include_history)
                    })
                    .skip(offset)
                    .take(limit)
                    .collect::<Vec<_>>();
                let memories = entries
                    .iter()
                    .map(memory_navigation_output)
                    .collect::<Vec<_>>();
                let payload = serde_json::json!({
                    "limit": limit,
                    "offset": offset,
                    "include_history": include_history,
                    "memories": memories,
                });
                let text = format_memory_list(&entries);
                Ok(ToolInvokeOutput::from_parts(
                    "List memory",
                    format!("{} records", entries.len()),
                    text,
                    Some(payload),
                    std::collections::BTreeMap::new(),
                    Vec::new(),
                ))
            })();
            memory_worker_value(result?)
        }
        MemoryWorkerOperation::Search {
            query,
            limit,
            interactive,
            include_history,
            session_id,
            context,
        } => memory_worker_value(search_memory(
            &store,
            can_read,
            index,
            Search {
                query,
                limit,
                interactive,
                include_history,
                session_id,
                context,
            },
        )?),
        MemoryWorkerOperation::Write {
            name,
            content,
            description,
            kind,
            expected,
            options,
            session_id,
            instance_id,
        } => {
            let result: SdkResult<ToolInvokeOutput> = (|| {
                match store.get(&name) {
                    Ok(current) => {
                        require_record_context(&current, session_id, instance_id.as_deref())?
                    }
                    Err(MemoryError::NotFound(_)) => {}
                    Err(error) => return Err(memory_error_to_plugin(error)),
                }
                for replaced in &options.supersedes {
                    let current = store.get(&replaced.name).map_err(memory_error_to_plugin)?;
                    require_record_context(&current, session_id, instance_id.as_deref())?;
                }
                let entry = store
                    .save_with_options(
                        NewMemory {
                            name,
                            description,
                            kind,
                            body: content,
                        },
                        expected.as_deref(),
                        options,
                    )
                    .map_err(memory_error_to_plugin)?;
                let output = memory_record_output(&entry, 0, DEFAULT_MEMORY_GET_CHARS);
                let payload = serde_json::to_value(&output)
                    .map_err(|err| PluginError::internal_error(&err))?;
                Ok(ToolInvokeOutput::from_parts(
                    format!("Write memory · {}", memory_name(&entry)),
                    format!("Saved {}", memory_name(&entry)),
                    format!(
                        "Saved memory '{}'.\nRevision (sha256): {}{}",
                        memory_name(&entry),
                        entry.sha256,
                        body_page_note(&output)
                    ),
                    Some(payload),
                    std::collections::BTreeMap::new(),
                    Vec::new(),
                ))
            })();
            memory_worker_value(result?)
        }
        MemoryWorkerOperation::Delete {
            name,
            expected,
            session_id,
            instance_id,
        } => {
            let result: SdkResult<ToolInvokeOutput> = (|| {
                let current = store.get(&name).map_err(memory_error_to_plugin)?;
                require_record_context(&current, session_id, instance_id.as_deref())?;
                store
                    .forget_checked(name.as_str(), &expected)
                    .map_err(memory_error_to_plugin)?;
                Ok(ToolInvokeOutput::from_parts(
                    format!("Delete memory · {name}"),
                    format!("Deleted {name}"),
                    format!("Deleted memory '{}'.", name),
                    Some(
                        serde_json::json!({"name": name, "sha256": current.sha256, "deleted": true}),
                    ),
                    std::collections::BTreeMap::new(),
                    Vec::new(),
                ))
            })();
            memory_worker_value(result?)
        }
    }
}

/// The child receives the chosen memory directory and explicit business state,
/// never a runtime configuration, credential store, model client or live DB.
pub fn execute_worker(
    operation: &str,
    mut input: serde_json::Value,
) -> SdkResult<serde_json::Value> {
    if operation != "memory.store" {
        return Err(PluginError::invalid_params(format!(
            "unsupported memory worker operation: {operation}"
        )));
    }
    let snapshot = input
        .as_object_mut()
        .and_then(|object| object.remove("_agena_permission_snapshot"))
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            PluginError::from_kind(
                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied,
                "memory worker requires the host permission snapshot",
            )
        })?;
    let snapshot: agena_runtime_tools::authorization::SandboxPermissionSnapshot =
        serde_json::from_value(snapshot)
            .map_err(|error| PluginError::invalid_params_error(&error))?;
    let cache_directory = input
        .as_object_mut()
        .and_then(|object| object.remove("_agena_private_cache"))
        .map(serde_json::from_value::<PathBuf>)
        .transpose()
        .map_err(|error| PluginError::invalid_params_error(&error))?;
    let request: MemoryWorkerRequest =
        serde_json::from_value(input).map_err(|error| PluginError::invalid_params_error(&error))?;
    let can_read = |path: &std::path::Path| {
        matches!(
            snapshot.authorize_path_access(agena_domain::AccessKind::Read, path),
            agena_domain::PermissionDecision::Allow
        )
    };
    let can_write = |path: &std::path::Path| {
        matches!(
            snapshot.authorize_path_access(agena_domain::AccessKind::Write, path),
            agena_domain::PermissionDecision::Allow
        )
    };
    // Direct native-worker calls have no persistent private cache. The plugin
    // supplies one across invocations, with a sandbox grant for just this worker.
    let scratch = (request.operation.has_search_query() && cache_directory.is_none())
        .then(tempfile::tempdir)
        .transpose()
        .map_err(|error| PluginError::internal_error(&error))?;
    let index = request.operation.has_search_query().then(|| {
        let root = cache_directory.or_else(|| scratch.as_ref().map(|dir| dir.path().to_path_buf()));
        MemoryIndex::in_directory(root.expect("search has a private index directory"))
    });
    execute_memory_request(request, &can_read, &can_write, index)
}

struct Search {
    query: String,
    limit: usize,
    interactive: bool,
    include_history: bool,
    session_id: Option<i64>,
    context: MemoryContext,
}

fn search_memory(
    store: &MemoryStore,
    can_read: &dyn Fn(&Path) -> bool,
    index: Option<MemoryIndex>,
    request: Search,
) -> SdkResult<MemoryRecall> {
    let mut entries = store
        .list_filtered(can_read)
        .map_err(memory_error_to_plugin)?;
    let inactive_records = entries
        .iter()
        .filter(|entry| entry.metadata.status != MemoryStatus::Active)
        .count();
    let scoped_out_records = entries
        .iter()
        .filter(|entry| {
            !entry
                .metadata
                .scope
                .includes_context(request.session_id, request.context.instance_id.as_deref())
        })
        .count();
    entries.retain(|entry| {
        memory_record_is_visible(
            entry,
            request.session_id,
            &request.context,
            request.include_history,
        )
    });
    let core = if request.interactive {
        Vec::new()
    } else {
        core_indices(&entries)
    };
    if request.query.trim().is_empty() || entries.is_empty() {
        let mut selected = entries
            .into_iter()
            .enumerate()
            .filter(|(position, _)| core.contains(position))
            .collect::<BTreeMap<_, _>>();
        let items = core
            .into_iter()
            .map(|position| {
                let entry = selected.remove(&position).expect("ranked core entry");
                let metadata = entry.metadata.clone();
                let hit = memory_document_from_entry(entry).evidence("", 0.0, 1024);
                core_item(hit, metadata)
            })
            .collect();
        return Ok(MemoryRecall {
            items,
            indexed_records: 0,
            inactive_records,
            scoped_out_records,
        });
    }

    let (documents, metadata): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .map(|entry| {
            let metadata = entry.metadata.clone();
            let revision = format!("{}:{}", entry.sha256, metadata.kind.as_str());
            let document = memory_document_from_entry(entry);
            (RevisionedMemoryDocument { revision, document }, metadata)
        })
        .unzip();
    let index = index.ok_or_else(|| PluginError::internal("memory search index is unavailable"))?;
    let mut matches = index
        .search_snapshot(
            &request.query,
            request.limit.saturating_add(core.len()),
            &documents,
        )
        .map_err(|error| {
            PluginError::internal(agena_failure::diagnostic::format_error_chain_with_context(
                "memory search failed",
                &error,
            ))
        })?;
    let mut items = Vec::new();
    for position in core {
        let document = &documents[position].document;
        let hit = if let Some(position) = matches
            .iter()
            .position(|hit| hit.document.id == document.id)
        {
            matches.remove(position)
        } else {
            document.evidence("", 0.0, 1024)
        };
        items.push(core_item(hit, metadata[position].clone()));
    }
    let by_id = documents
        .iter()
        .zip(metadata)
        .map(|(entry, metadata)| (entry.document.id.as_str(), metadata))
        .collect::<BTreeMap<_, _>>();
    for hit in matches.into_iter().take(request.limit) {
        let metadata = by_id
            .get(hit.document.id.as_str())
            .ok_or_else(|| {
                PluginError::internal(
                    "memory index returned a record outside the authorized source generation",
                )
            })?
            .clone();
        items.push(RecalledMemory {
            hit,
            metadata,
            reason: "query_match".into(),
        });
    }
    Ok(MemoryRecall {
        items,
        indexed_records: documents.len(),
        inactive_records,
        scoped_out_records,
    })
}

fn core_indices(entries: &[MemoryRecord]) -> Vec<usize> {
    let mut core = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            let meta = &entry.metadata;
            meta.status == MemoryStatus::Active
                && (meta.kind == MemoryKind::Preference
                    || (meta.kind == MemoryKind::Task
                        && matches!(meta.scope, MemoryScope::Session { .. })))
        })
        .collect::<Vec<_>>();
    core.sort_by(|(_, left), (_, right)| {
        let l = &left.metadata;
        let r = &right.metadata;
        (r.kind == MemoryKind::Task)
            .cmp(&(l.kind == MemoryKind::Task))
            .then_with(|| r.importance.cmp(&l.importance))
            .then_with(|| r.updated_at_ms.cmp(&l.updated_at_ms))
            .then_with(|| left.file_name.cmp(&right.file_name))
    });
    core.into_iter()
        .take(MAX_CORE_MEMORIES)
        .map(|(position, _)| position)
        .collect()
}

fn core_item(hit: MemorySearchEvidence, metadata: MemoryMetadata) -> RecalledMemory {
    let reason = if metadata.kind == MemoryKind::Task {
        "current_task"
    } else {
        "core_preference"
    };
    RecalledMemory {
        hit,
        metadata,
        reason: reason.into(),
    }
}

async fn run_memory_blocking<T, F>(operation: F) -> SdkResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> SdkResult<T> + Send + 'static,
{
    let worker_permit = agena_plugin_support::BLOCKING_PLUGIN_WORKERS
        .acquire()
        .await
        .map_err(|error| {
            PluginError::internal(agena_failure::diagnostic::format_error_chain_with_context(
                "acquire a memory plugin worker",
                &error,
            ))
        })?;
    let worker = tokio::task::spawn_blocking(move || {
        let _worker_permit = worker_permit;
        operation()
    });
    let _abort = agena_async::AbortOnDrop::new(&worker);
    worker.await.map_err(|error| {
        PluginError::internal(agena_failure::diagnostic::format_error_chain_with_context(
            "memory plugin worker failed",
            &error,
        ))
    })?
}
