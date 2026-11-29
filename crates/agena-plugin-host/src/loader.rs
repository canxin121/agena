//! Loader for one configured plugin.

use serde_json::Value as JsonValue;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::config::{ConfiguredPlugin, PluginPackage, PluginSignature};
use crate::error::{HostError, TransportError};
use crate::host::{HostHandle, LoadedPlugin};
use crate::registry::validate_tool_definition;
use crate::sdk::rpc::method;
use crate::sdk::{PluginKey, PluginManifest};
use crate::transport::{
    PluginTransport, cdylib::CdylibTransport, http::HttpTransport, inproc::InProcessTransport,
    quiescent::QuiescentTransport, stdio::scoped::ScopedStdioTransport,
};

const TRANSPORT_INITIALIZATION_TIMEOUT: Duration = Duration::from_secs(30);
const TRANSPORT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
static NATIVE_LOADERS: agena_async::BlockingPool = agena_async::BlockingPool::new(2);
#[cfg(feature = "wasm")]
static WASM_LOADERS: agena_async::BlockingPool = agena_async::BlockingPool::new(2);

pub(crate) async fn close_transport_for_plugin(
    plugin_id: &str,
    transport: &dyn PluginTransport,
) -> Result<(), HostError> {
    match tokio::time::timeout(TRANSPORT_SHUTDOWN_TIMEOUT, transport.close()).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(HostError::Load {
            plugin: plugin_id.to_owned(),
            message: agena_failure::diagnostic::format_error_chain_with_context(
                "failed to close plugin transport",
                &error,
            ),
        }),
        Err(error) => Err(HostError::Load {
            plugin: plugin_id.to_owned(),
            message: agena_failure::diagnostic::format_error_chain_with_context(
                "timed out while closing plugin transport after 5 seconds",
                &error,
            ),
        }),
    }
}

async fn dispatch_transport_with_timeout(
    transport: &dyn PluginTransport,
    method: &str,
    params: serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value, TransportError> {
    tokio::time::timeout(timeout, transport.dispatch(method, params))
        .await
        .map_err(|error| {
            TransportError::timeout_error(
                format!(
                    "plugin transport method `{method}` did not complete within {}ms",
                    timeout.as_millis()
                ),
                &error,
            )
        })?
}

/// Static plugin registration entry.
pub struct StaticRegistration {
    pub builder: Box<dyn FnOnce() -> Arc<dyn PluginTransport> + Send + Sync>,
}

/// A verified plugin transport whose immutable manifest is known, but whose
/// `meta/init` hook has not run yet. Preparing every candidate first lets the
/// host resolve the complete dependency/service graph without exposing a
/// partially initialized plugin universe.
pub struct PreparedPlugin {
    pub kind: &'static str,
    pub configured_plugin: ConfiguredPlugin,
    pub manifest: PluginManifest,
    pub transport: Arc<dyn PluginTransport>,
    pub effect_scope: Arc<crate::effect_scope::PluginEffectScope>,
    pub trust_level: String,
    pub provenance: Vec<String>,
    agent_plugin: Option<Arc<crate::AgentPluginDescriptor>>,
}

impl PreparedPlugin {
    pub fn key(&self) -> PluginKey {
        PluginKey::new(self.manifest.namespace.clone(), self.manifest.name.clone())
            .expect("prepared plugin manifest key should be valid")
    }

    pub fn transport(&self) -> Arc<dyn PluginTransport> {
        Arc::clone(&self.transport)
    }

    pub fn effect_scope(&self) -> Arc<crate::effect_scope::PluginEffectScope> {
        Arc::clone(&self.effect_scope)
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn prepare_entry(
    plugin_id: &str,
    configured_plugin: &ConfiguredPlugin,
    static_registry: &mut std::collections::HashMap<PluginKey, StaticRegistration>,
    host_handle: Arc<HostHandle>,
    workspace_root: &Path,
    env_lookup: &(dyn Fn(&str) -> Option<String> + Send + Sync),
    host_config: &crate::config::PluginHostConfig,
) -> Result<PreparedPlugin, HostError> {
    let trusted_keys = &host_config.trusted_keys;
    let mut agent_plugin = None;
    let raw_transport: Arc<dyn PluginTransport> = match &configured_plugin.package {
        PluginPackage::Static { .. } => {
            let plugin_key: PluginKey = plugin_id.parse().map_err(|err| HostError::Load {
                plugin: plugin_id.to_string(),
                message: format!("invalid plugin id `{plugin_id}`: {err}"),
            })?;
            let registration =
                static_registry
                    .remove(&plugin_key)
                    .ok_or_else(|| HostError::Load {
                        plugin: plugin_id.to_string(),
                        message: format!("no static plugin registered with id `{plugin_id}`"),
                    })?;
            (registration.builder)()
        }

        PluginPackage::AgentPlugin {
            path,
            environment,
            user_config_env,
            bridge,
            enable_hooks,
            js_runtime,
            source,
        } => {
            let resolved = if path.is_absolute() {
                path.clone()
            } else {
                workspace_root.join(path)
            };
            let load_error = |message| HostError::Load {
                plugin: plugin_id.to_owned(),
                message,
            };
            let key: PluginKey = plugin_id
                .parse()
                .map_err(|error| load_error(format!("invalid plugin id: {error}")))?;
            let (environment, user_config_env, bridge, persisted_settings) = (
                environment.clone(),
                user_config_env.clone(),
                bridge.clone(),
                configured_plugin.settings.clone(),
            );
            let key_for_load = key.clone();
            let enable_hooks = *enable_hooks;
            let resolved_js_runtime = host_config.resolve_js_runtime(*js_runtime);
            let ecosystem = source.as_ref().map(|source| source.ecosystem).or_else(|| {
                use agena_plugin_sdk::configuration::{AgentPluginEcosystem, AgentPluginRuntime};
                match &bridge.as_ref()?.runtime {
                    AgentPluginRuntime::Codex { .. } => Some(AgentPluginEcosystem::Codex),
                    AgentPluginRuntime::ClaudeCode { .. } => Some(AgentPluginEcosystem::Claude),
                    AgentPluginRuntime::DeepseekHarness { .. } => {
                        Some(AgentPluginEcosystem::DeepSeek)
                    }
                }
            });
            let (package, adapter) = NATIVE_LOADERS
                .run(move || {
                    let path = crate::agent_plugin::resolve_agent_plugin_path(
                        &resolved,
                        bridge.as_deref(),
                    )?;
                    let mut package = crate::agent_plugin::load_agent_plugin_config_with_runtime(
                        &path,
                        Some(&key_for_load),
                        &persisted_settings,
                        &environment,
                        &user_config_env,
                        enable_hooks,
                        ecosystem,
                        resolved_js_runtime,
                    )?;
                    let adapter = crate::agent_plugin::AgentPluginAdapter::new(
                        &key_for_load,
                        &mut package,
                        &environment,
                        &user_config_env,
                        enable_hooks,
                    )?;
                    Ok::<_, String>((package, adapter))
                })
                .await
                .map_err(|error| load_error(format!("Agent Plugin load worker failed: {error}")))?
                .map_err(load_error)?;
            for message in &package.diagnostics {
                host_handle.log_store().append(
                    &key,
                    "warn",
                    "agent_plugin",
                    message.clone(),
                    JsonValue::Null,
                );
            }
            agent_plugin = Some(Arc::new(package));
            Arc::new(InProcessTransport::new(adapter))
        }

        PluginPackage::Cdylib {
            path,
            sha256,
            signature,
            ..
        } => {
            let resolved = if path.is_absolute() {
                path.clone()
            } else {
                workspace_root.join(path)
            };
            #[cfg(not(feature = "signing"))]
            {
                if sha256.is_some() || signature.is_some() {
                    return Err(HostError::Load {
                        plugin: plugin_id.to_string(),
                        message:
                            "plugin signing fields are set but the `signing` feature is disabled"
                                .into(),
                    });
                }
                let _ = (sha256, signature, trusted_keys);
            }
            #[cfg(feature = "signing")]
            let (sha256, signature, trusted_keys) =
                (sha256.clone(), signature.clone(), trusted_keys.clone());
            let t = NATIVE_LOADERS
                .run(move || {
                    #[cfg(feature = "signing")]
                    {
                        if let Some(expected) = sha256 {
                            verify_sha256(&resolved, &expected)?;
                        }
                        if let Some(sig) = signature {
                            verify_signature(&resolved, &sig, &trusted_keys)?;
                        }
                    }
                    CdylibTransport::load(&resolved)
                        .map_err(|error| agena_failure::diagnostic::format_error_chain(&error))
                })
                .await
                .map_err(|error| HostError::Load {
                    plugin: plugin_id.to_owned(),
                    message: format!("native plugin load worker failed: {error}"),
                })?
                .map_err(|message| HostError::Load {
                    plugin: plugin_id.to_owned(),
                    message,
                })?;
            Arc::new(t)
        }
        PluginPackage::Stdio { .. } => {
            let t = ScopedStdioTransport::spawn(
                plugin_id,
                configured_plugin,
                workspace_root,
                &host_handle,
            )
            .await
            .map_err(|e| HostError::Load {
                plugin: plugin_id.to_string(),
                message: agena_failure::diagnostic::format_error_chain(&e),
            })?;
            Arc::new(t)
        }
        PluginPackage::Http { url, auth, .. } => {
            let t = HttpTransport::new(
                url.clone(),
                auth.clone(),
                env_lookup,
                host_handle.callback_url(plugin_id).is_some(),
            );
            Arc::new(t)
        }
        #[cfg(feature = "wasm")]
        PluginPackage::Wasm { path, sha256, .. } => {
            let resolved = if path.is_absolute() {
                path.clone()
            } else {
                workspace_root.join(path)
            };
            let sha256 = sha256.clone();
            let t = WASM_LOADERS
                .run(move || {
                    if let Some(expected) = sha256 {
                        verify_sha256(&resolved, &expected)?;
                    }
                    crate::transport::wasm::WasmTransport::load(&resolved)
                        .map_err(|error| agena_failure::diagnostic::format_error_chain(&error))
                })
                .await
                .map_err(|error| HostError::Load {
                    plugin: plugin_id.to_owned(),
                    message: format!("Wasm plugin load worker failed: {error}"),
                })?
                .map_err(|message| HostError::Load {
                    plugin: plugin_id.to_owned(),
                    message,
                })?;
            Arc::new(t)
        }
        #[cfg(not(feature = "wasm"))]
        PluginPackage::Wasm { .. } => {
            return Err(HostError::Load {
                plugin: plugin_id.to_string(),
                message: "wasm transport requires the `wasm` feature".into(),
            });
        }
    };
    let transport = QuiescentTransport::wrap(raw_transport);
    let plugin_key: PluginKey = plugin_id.parse().map_err(|err| HostError::Load {
        plugin: plugin_id.to_string(),
        message: format!("invalid plugin id `{plugin_id}`: {err}"),
    })?;
    let effect_scope = host_handle.begin_plugin_instance(plugin_key.clone());

    let preparation = prepare_transport(
        plugin_id,
        &plugin_key,
        configured_plugin,
        &host_handle,
        Arc::clone(&effect_scope),
        trusted_keys,
        Arc::clone(&transport),
    )
    .await;

    match preparation {
        Ok(mut prepared) => {
            if let Some(package) = &agent_plugin {
                prepared
                    .provenance
                    .push(format!("format:{}", package.format.as_str()));
            }
            prepared.agent_plugin = agent_plugin;
            Ok(prepared)
        }
        Err(primary_error) => {
            // A stdio transport owns a child process and does not kill it merely
            // because the final Arc is dropped. Failed preparation must close
            // every transport explicitly before the host proceeds.
            let cleanup = close_transport_for_plugin(plugin_id, transport.as_ref()).await;
            host_handle
                .dispose_plugin_resources_for_scope(&plugin_key, &effect_scope)
                .await;
            match cleanup {
                Ok(()) => Err(primary_error),
                Err(cleanup_error) => Err(primary_error.with_cleanup_error(
                    "failed to clean up the plugin transport after preparation failed",
                    &cleanup_error,
                )),
            }
        }
    }
}

async fn prepare_transport(
    plugin_id: &str,
    plugin_key: &PluginKey,
    configured_plugin: &ConfiguredPlugin,
    host_handle: &Arc<HostHandle>,
    effect_scope: Arc<crate::effect_scope::PluginEffectScope>,
    trusted_keys: &std::collections::BTreeMap<String, String>,
    transport: Arc<dyn PluginTransport>,
) -> Result<PreparedPlugin, HostError> {
    transport
        .bind_host(Arc::clone(host_handle), Arc::clone(&effect_scope))
        .await
        .map_err(|e| HostError::Load {
            plugin: plugin_id.to_string(),
            message: agena_failure::diagnostic::format_error_chain(&e),
        })?;

    let prefetched_manifest_value = dispatch_transport_with_timeout(
        transport.as_ref(),
        method::META_MANIFEST,
        serde_json::Value::Object(Default::default()),
        TRANSPORT_INITIALIZATION_TIMEOUT,
    )
    .await
    .map_err(|error| HostError::Init {
        plugin: plugin_id.to_string(),
        message: match error {
            TransportError::Timeout(diagnostic) => {
                format!("meta/manifest timed out: {diagnostic}")
            }
            error => agena_failure::diagnostic::format_error_chain(&error),
        },
    })?;
    let prefetched_manifest: PluginManifest = serde_json::from_value(prefetched_manifest_value)
        .map_err(|e| HostError::Init {
            plugin: plugin_id.to_string(),
            message: agena_failure::diagnostic::format_error_chain(&e),
        })?;
    validate_manifest(plugin_id, plugin_key, &prefetched_manifest, "meta/manifest")?;
    validate_manifest_settings(
        plugin_id,
        plugin_key,
        &prefetched_manifest,
        configured_plugin,
    )
    .await?;
    host_handle.set_plugin_manifest_name(plugin_key.clone(), prefetched_manifest.name.clone());

    let trust_level = plugin_trust_level(configured_plugin, trusted_keys);
    let provenance = plugin_provenance(configured_plugin, trusted_keys);

    Ok(PreparedPlugin {
        kind: configured_plugin.kind_str(),
        configured_plugin: configured_plugin.clone(),
        manifest: prefetched_manifest,
        transport,
        effect_scope,
        trust_level,
        provenance,
        agent_plugin: None,
    })
}

pub async fn activate_entry(
    prepared: PreparedPlugin,
    host_handle: &Arc<HostHandle>,
    agena_version: &str,
    workspace_root: &Path,
) -> Result<LoadedPlugin, HostError> {
    let plugin_id = prepared.key().to_string();
    let plugin_key = prepared.key();
    let outcome = prepared
        .transport
        .initialize(crate::transport::initialization::PluginInitialization {
            host: Arc::downgrade(host_handle),
            plugin_id: plugin_key.clone(),
            manifest: prepared.manifest.clone(),
            agena_version: agena_version.to_owned(),
            workspace_root: workspace_root.to_path_buf(),
            settings: prepared.configured_plugin.settings().clone(),
        })
        .await
        .map_err(|error| HostError::Init {
            plugin: plugin_id.clone(),
            message: agena_failure::diagnostic::format_error_chain(&error),
        })?;
    let mut plugin = LoadedPlugin::new_with_scope(
        prepared.kind,
        prepared.configured_plugin,
        prepared.transport,
        prepared.effect_scope,
        outcome.manifest,
        prepared.trust_level,
        prepared.provenance,
    );
    plugin.agent_plugin = prepared.agent_plugin;
    plugin
        .initialize_web_assets()
        .await
        .map_err(|error| HostError::Init {
            plugin: plugin_id,
            message: error.to_string(),
        })?;
    Ok(plugin)
}

#[allow(clippy::too_many_arguments)]
pub async fn load_entry(
    plugin_id: &str,
    configured_plugin: &ConfiguredPlugin,
    static_registry: &mut std::collections::HashMap<PluginKey, StaticRegistration>,
    host_handle: Arc<HostHandle>,
    agena_version: &str,
    workspace_root: &Path,
    env_lookup: &(dyn Fn(&str) -> Option<String> + Send + Sync),
    host_config: &crate::config::PluginHostConfig,
) -> Result<LoadedPlugin, HostError> {
    let prepared = prepare_entry(
        plugin_id,
        configured_plugin,
        static_registry,
        Arc::clone(&host_handle),
        workspace_root,
        env_lookup,
        host_config,
    )
    .await?;
    let transport = prepared.transport();
    let activation = activate_entry(prepared, &host_handle, agena_version, workspace_root).await;
    match activation {
        Ok(plugin) => Ok(plugin),
        Err(primary_error) => {
            match close_transport_for_plugin(plugin_id, transport.as_ref()).await {
                Ok(()) => Err(primary_error),
                Err(cleanup_error) => Err(primary_error.with_cleanup_error(
                    "failed to clean up the plugin transport after activation failed",
                    &cleanup_error,
                )),
            }
        }
    }
}

fn plugin_trust_level(
    configured_plugin: &ConfiguredPlugin,
    trusted_keys: &std::collections::BTreeMap<String, String>,
) -> String {
    match &configured_plugin.package {
        PluginPackage::Static { .. } => "static".to_string(),
        PluginPackage::AgentPlugin { .. } => "unverified".to_string(),
        PluginPackage::Cdylib {
            signature, sha256, ..
        } => {
            if has_trusted_signature(signature.as_ref(), trusted_keys) {
                "verified".to_string()
            } else if sha256.is_some() {
                "checksummed".to_string()
            } else {
                "unverified".to_string()
            }
        }
        PluginPackage::Stdio { sha256, .. } => {
            if sha256.is_some() {
                "checksummed".to_string()
            } else {
                "unverified".to_string()
            }
        }
        PluginPackage::Http { .. } => "remote".to_string(),
        PluginPackage::Wasm { sha256, .. } => {
            if sha256.is_some() {
                "checksummed".to_string()
            } else {
                "unverified".to_string()
            }
        }
    }
}

fn plugin_provenance(
    configured_plugin: &ConfiguredPlugin,
    trusted_keys: &std::collections::BTreeMap<String, String>,
) -> Vec<String> {
    let mut provenance = vec![format!("transport:{}", configured_plugin.kind_str())];
    match &configured_plugin.package {
        PluginPackage::Static { .. } => provenance.push("static registration".to_string()),
        PluginPackage::AgentPlugin { path, .. } => {
            provenance.push(format!("path:{}", path.display()));
        }
        PluginPackage::Cdylib {
            path,
            sha256,
            signature,
            ..
        } => {
            provenance.push(format!("path:{}", path.display()));
            if sha256.is_some() {
                provenance.push("sha256 configured".to_string());
            }
            if let Some(signature) = signature {
                provenance.push(format!("signature key:{}", signature.key_id));
                if trusted_keys.contains_key(&signature.key_id) {
                    provenance.push("signature key trusted".to_string());
                }
            }
        }
        PluginPackage::Stdio {
            command,
            sha256,
            cwd,
            ..
        } => {
            provenance.push(format!("command:{}", command));
            if let Some(cwd) = cwd {
                provenance.push(format!("cwd:{}", cwd.display()));
            }
            if sha256.is_some() {
                provenance.push("sha256 configured".to_string());
            }
        }
        PluginPackage::Http { url, .. } => {
            provenance.push(format!("url:{}", url));
        }
        PluginPackage::Wasm { path, sha256, .. } => {
            provenance.push(format!("path:{}", path.display()));
            if sha256.is_some() {
                provenance.push("sha256 configured".to_string());
            }
        }
    }
    provenance
}

fn has_trusted_signature(
    signature: Option<&PluginSignature>,
    trusted_keys: &std::collections::BTreeMap<String, String>,
) -> bool {
    signature.is_some_and(|signature| trusted_keys.contains_key(&signature.key_id))
}

const SUPPORTED_MANIFEST_SCHEMA_VERSION: u32 = 1;

#[allow(clippy::result_large_err)]
fn validate_manifest(
    plugin_id: &str,
    configured_key: &PluginKey,
    manifest: &PluginManifest,
    phase: &str,
) -> Result<(), HostError> {
    let fail = |message: String| HostError::Init {
        plugin: plugin_id.to_string(),
        message: format!("invalid manifest returned by `{phase}`: {message}"),
    };

    if configured_key.namespace() == "agena" && configured_key.name() == "tools" {
        return Err(fail(
            "agena.tools is a runtime protocol identity, not a plugin".into(),
        ));
    }

    if manifest.schema_version != SUPPORTED_MANIFEST_SCHEMA_VERSION {
        return Err(fail(format!(
            "unsupported schema version {}; expected {}",
            manifest.schema_version, SUPPORTED_MANIFEST_SCHEMA_VERSION
        )));
    }

    if manifest.namespace.trim() != manifest.namespace || manifest.name.trim() != manifest.name {
        return Err(fail(
            "plugin namespace and name must not contain leading or trailing whitespace".to_string(),
        ));
    }
    let manifest_key = PluginKey::new(manifest.namespace.clone(), manifest.name.clone())
        .map_err(|error| fail(format!("invalid plugin identity: {error}")))?;
    if &manifest_key != configured_key {
        return Err(fail(format!(
            "plugin identity `{manifest_key}` does not match configured id `{configured_key}`"
        )));
    }
    if manifest.version.trim().is_empty() || manifest.version.trim() != manifest.version {
        return Err(fail(
            "plugin version must be non-empty and must not contain leading or trailing whitespace"
                .to_string(),
        ));
    }

    let mut tool_names = BTreeSet::new();
    for definition in &manifest.tools {
        validate_tool_definition(configured_key, definition).map_err(&fail)?;
        if !tool_names.insert(definition.name.as_str()) {
            return Err(fail(format!("duplicate tool name `{}`", definition.name)));
        }
    }

    let validate_id = |id: &str,
                       label: &str,
                       seen: &mut BTreeSet<String>|
     -> Result<(), HostError> {
        if id.trim().is_empty() || id.trim() != id {
            return Err(fail(format!(
                "{label} id `{id}` must be non-empty and must not contain leading or trailing whitespace"
            )));
        }
        if !seen.insert(id.to_owned()) {
            return Err(fail(format!("duplicate {label} id `{id}`")));
        }
        Ok(())
    };

    let mut skill_names = BTreeSet::new();
    let mut skill_lookup_names = BTreeSet::new();
    for skill in &manifest.skills {
        validate_id(skill.name.as_str(), "skill", &mut skill_names)?;
        if skill.instructions.chars().count() > 131_072 {
            return Err(fail(format!(
                "skill '{}' instructions exceed the 131072-character manifest limit",
                skill.name
            )));
        }
        if skill.description.chars().count() > 8_192 {
            return Err(fail(format!(
                "skill '{}' description exceeds the 8192-character manifest limit",
                skill.name
            )));
        }
        let canonical = skill.name.to_ascii_lowercase();
        if !skill_lookup_names.insert(canonical) {
            return Err(fail(format!(
                "duplicate skill lookup name '{}'",
                skill.name
            )));
        }
        for alias in &skill.aliases {
            if alias.trim().is_empty() || alias.trim() != alias {
                return Err(fail(format!(
                    "skill '{}' alias '{alias}' must be non-empty and must not contain leading or trailing whitespace",
                    skill.name
                )));
            }
            if !skill_lookup_names.insert(alias.to_ascii_lowercase()) {
                return Err(fail(format!("duplicate skill lookup name '{alias}'")));
            }
        }
    }

    let mut command_ids = BTreeSet::new();
    for command in &manifest.commands {
        validate_id(command.id.as_str(), "command", &mut command_ids)?;
        command
            .validate()
            .map_err(|error| fail(format!("command `{}` is invalid: {error}", command.id)))?;
    }
    // Two declarations in one manifest may share a slash only when the session
    // kinds they serve do not overlap. Registration enforces this against the
    // whole host too, but a manifest-internal clash is the plugin author's
    // mistake and deserves an error that names both declarations.
    for (index, command) in manifest.commands.iter().enumerate() {
        // A command that dispatches to one of this manifest's tools borrows
        // that tool's scope: offering the slash where the tool itself is not
        // available would only produce a refused invocation.
        if let crate::sdk::CommandTarget::Tool { tool } = &command.target
            && let Some(definition) = manifest
                .tools
                .iter()
                .find(|candidate| candidate.name.as_str() == tool)
            && !command.applies_to.remove(definition.applies_to).is_empty()
        {
            return Err(fail(format!(
                "command `{}` is offered to a session kind its tool `{tool}` does not serve",
                command.id
            )));
        }
        for other in manifest.commands.iter().skip(index + 1) {
            if let Some(name) = command.conflicting_name(other) {
                return Err(fail(format!(
                    "commands `{}` and `{}` both answer to `/{name}` for an overlapping session kind",
                    command.id, other.id
                )));
            }
        }
    }

    manifest
        .services
        .validate()
        .map_err(|error| fail(format!("plugin service declarations are invalid: {error}")))?;

    let mut display_ids = BTreeSet::new();
    for contribution in &manifest.surface.display {
        validate_id(
            contribution.id.as_str(),
            "display contribution",
            &mut display_ids,
        )?;
    }
    let mut theme_ids = BTreeSet::new();
    for theme in &manifest.surface.terminal.themes {
        validate_id(theme.id.as_str(), "theme", &mut theme_ids)?;
    }

    Ok(())
}

#[allow(clippy::result_large_err)]
async fn validate_manifest_settings(
    plugin_id: &str,
    plugin_key: &PluginKey,
    manifest: &PluginManifest,
    configured_plugin: &ConfiguredPlugin,
) -> Result<(), HostError> {
    let settings_value = configured_plugin.settings();
    if settings_value.is_null() {
        return Ok(());
    }
    let Some(settings) = manifest.settings.as_ref() else {
        return Err(HostError::Config(format!(
            "plugin `{plugin_id}` supplied settings but does not declare a settings contract"
        )));
    };
    let user_config_env = match &configured_plugin.package {
        PluginPackage::AgentPlugin {
            user_config_env, ..
        } => Some(user_config_env.clone()),
        _ => None,
    };
    let key = plugin_key.clone();
    let contract = settings.clone();
    let persisted = settings_value.clone();
    let hydrated = NATIVE_LOADERS
        .run(move || {
            crate::agent_plugin::user_config::hydrate_settings_for_validation(
                &key,
                &contract,
                &persisted,
                user_config_env.as_ref(),
            )
        })
        .await
        .map_err(|error| {
            HostError::Config(format!(
                "plugin `{plugin_id}` settings validation worker failed: {error}"
            ))
        })?;
    settings.validate_value(&hydrated).map_err(|message| {
        HostError::Config(format!(
            "plugin `{plugin_id}` settings do not match manifest settings contract: {message}"
        ))
    })
}

pub async fn shutdown_transport(transport: Arc<dyn PluginTransport>) -> Result<(), TransportError> {
    let primary = match tokio::time::timeout(
        TRANSPORT_SHUTDOWN_TIMEOUT.saturating_mul(2),
        transport.shutdown(),
    )
    .await
    {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(error)) => error,
        Err(error) => TransportError::timeout_error(
            format!(
                "plugin transport shutdown did not complete within {}ms",
                TRANSPORT_SHUTDOWN_TIMEOUT.saturating_mul(2).as_millis()
            ),
            &error,
        ),
    };
    // QuiescentTransport::close reaches the underlying transport before
    // waiting for accepted requests. A graceful timeout must still cancel
    // pending I/O and terminate a stdio child retained by the loaded host.
    match tokio::time::timeout(TRANSPORT_SHUTDOWN_TIMEOUT, transport.close()).await {
        Ok(Ok(())) => Err(primary),
        Ok(Err(error)) => Err(TransportError::Io(format!(
            "{primary}; forced transport cleanup also failed: {error}"
        ))),
        Err(error) => Err(TransportError::Io(format!(
            "{primary}; forced transport cleanup timed out: {error}"
        ))),
    }
}

/// Verify the sha256 of a file against an expected hex digest. Used by both
/// the wasm transport (for safety) and the signing helpers.
#[cfg(any(feature = "wasm", feature = "signing"))]
pub fn verify_sha256(path: &std::path::Path, expected_hex: &str) -> Result<(), String> {
    use std::io::Read;

    use sha2::{Digest, Sha256};
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("read `{}`: {e}", path.display()))?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 8192];
    loop {
        let count = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(format!("read `{}`: {error}", path.display())),
        };
        digest.update(&buffer[..count]);
    }
    let got = hex::encode(digest.finalize());
    if got.eq_ignore_ascii_case(expected_hex) {
        Ok(())
    } else {
        Err(format!(
            "sha256 mismatch for `{}`: expected {}, got {}",
            path.display(),
            expected_hex,
            got
        ))
    }
}

/// Verify an ed25519 signature over the file bytes against a trusted key.
#[cfg(feature = "signing")]
pub fn verify_signature(
    path: &std::path::Path,
    sig: &crate::config::PluginSignature,
    trusted_keys: &std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read `{}`: {e}", path.display()))?;
    verify_signature_bytes(&bytes, sig, trusted_keys).map_err(|e| {
        format!(
            "signature verification failed for `{}`: {e}",
            path.display()
        )
    })
}

/// Verify an ed25519 signature against in-memory bytes. Used by the marketplace
/// after a download but before the artifact lands on disk.
#[cfg(feature = "signing")]
pub fn verify_signature_bytes(
    bytes: &[u8],
    sig: &crate::config::PluginSignature,
    trusted_keys: &std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    use ed25519_dalek::{Signature, VerifyingKey};
    let key_hex = trusted_keys
        .get(&sig.key_id)
        .ok_or_else(|| format!("unknown trusted key id `{}`", sig.key_id))?;
    let key_bytes = hex::decode(key_hex)
        .map_err(|e| format!("trusted key `{}` is not valid hex: {e}", sig.key_id))?;
    let key_array: [u8; 32] = key_bytes
        .try_into()
        .map_err(|_| format!("trusted key `{}` must be 32 bytes", sig.key_id))?;
    let verifier = VerifyingKey::from_bytes(&key_array)
        .map_err(|e| format!("invalid ed25519 public key `{}`: {e}", sig.key_id))?;
    let sig_bytes =
        hex::decode(&sig.signature).map_err(|e| format!("signature is not valid hex: {e}"))?;
    let sig_array: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "signature must be 64 bytes".to_string())?;
    let signature = Signature::from_bytes(&sig_array);
    // Reject small-order public keys and signature points: a relaxed Ed25519
    // verification can accept arbitrary bytes under a weak trusted key.
    verifier.verify_strict(bytes, &signature).map_err(|error| {
        agena_failure::diagnostic::format_error_chain_with_context(
            "ed25519 plugin signature verification failed",
            &error,
        )
    })
}

#[cfg(test)]
mod command_name_validation_tests {
    use super::*;
    use agena_plugin_sdk::{
        ApplicableSessions, CommandDefinition, CommandDocs, CommandTarget, SettingsContract,
    };

    fn command(
        id: &str,
        slash: &str,
        aliases: &[&str],
        applies_to: ApplicableSessions,
    ) -> CommandDefinition {
        CommandDefinition {
            id: id.to_string(),
            title: id.to_string(),
            group: "Test".to_string(),
            category: None,
            slash: Some(slash.to_string()),
            aliases: aliases.iter().map(|alias| (*alias).to_string()).collect(),
            applies_to,
            docs: CommandDocs::default(),
            input: SettingsContract::empty_object("No input", ""),
            target: CommandTarget::Client {
                action: "help".to_string(),
            },
        }
    }

    fn manifest_with(commands: Vec<CommandDefinition>) -> PluginManifest {
        let mut manifest = PluginManifest::new("test", "scope", "1.0.0");
        manifest.commands = commands;
        manifest
    }

    fn key() -> PluginKey {
        "test.scope".parse().unwrap()
    }

    fn validate(commands: Vec<CommandDefinition>) -> Result<(), HostError> {
        validate_manifest("test.scope", &key(), &manifest_with(commands), "manifest")
    }

    #[test]
    fn a_tool_backed_command_cannot_outreach_its_tool() {
        let mut manifest = manifest_with(Vec::new());
        // `bot.sessions` serves the Bot only; a `/sessions` command offered to
        // projects would only ever be refused at invocation.
        let tool: agena_plugin_sdk::ToolDefinition =
            serde_json::from_value(serde_json::json!({"name": "sessions", "applies_to": "bot"}))
                .unwrap();
        manifest.tools = vec![tool];
        let mut wider = command("sessions", "/sessions", &[], ApplicableSessions::all());
        wider.target = CommandTarget::Tool {
            tool: "sessions".to_string(),
        };
        manifest.commands = vec![wider];
        let error = validate_manifest("test.scope", &key(), &manifest, "manifest").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("its tool `sessions` does not serve"),
            "{error}"
        );

        // The same command narrowed to the Bot is exactly right.
        manifest.commands[0].applies_to = ApplicableSessions::bot();
        validate_manifest("test.scope", &key(), &manifest, "manifest").unwrap();
    }

    #[test]
    fn one_manifest_may_share_a_slash_across_disjoint_session_kinds() {
        validate(vec![
            command("new", "/new", &[], ApplicableSessions::project()),
            command("new-bot", "/new", &[], ApplicableSessions::bot()),
        ])
        .unwrap();
    }

    #[test]
    fn one_manifest_refuses_a_slash_two_declarations_both_serve() {
        let error = validate(vec![
            command("first", "/status", &[], ApplicableSessions::all()),
            command("second", "/status", &[], ApplicableSessions::project()),
        ])
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("first"), "{message}");
        assert!(message.contains("second"), "{message}");
        assert!(message.contains("/status"), "{message}");
    }
}
