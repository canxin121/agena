//! Serializable, backend-neutral resource policy for sandboxed subprocesses.
//!
//! A snapshot captures the complete principal, including all independent
//! ceilings, and resolves path aliases in the parent. It carries no credentials
//! and grants nothing on its own: launch paths still require normal approval.

use super::protected_paths::ProtectedPaths;
use super::*;
use agena_domain::{
    NetworkEgressConfig, NetworkPeerConfig, NetworkPermissionConfig, NetworkPortConfig,
    NetworkProtocol, NetworkRuleConfig,
};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

/// Serializable snapshot of an execution principal's path, network, and persisted policies for a sandboxed subprocess.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxPermissionSnapshot {
    pub blocked: bool,
    pub workspace_root: PathBuf,
    #[serde(default)]
    protected_paths: ProtectedPaths,
    /// The base policy followed by every independent authority ceiling.
    pub path_layers: Vec<SandboxPathPolicy>,
    pub network_layers: Vec<NetworkPermissionConfig>,
    /// Effective persisted decisions, ordered from global to session scope.
    #[serde(default)]
    pub persisted_rules: Vec<SandboxPersistedRule>,
}

/// A persisted permission decision included in a [`SandboxPermissionSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxPersistedRule {
    pub action: PermissionAction,
    pub mode: PermissionMode,
}

/// Access selector for a [`SandboxPathRule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxPathAccess {
    /// Matches read access only.
    Read,
    /// Matches write access only.
    Write,
    /// Matches both read and write access.
    Any,
}

impl SandboxPathAccess {
    fn matches(self, access: AccessKind) -> bool {
        matches!(
            (self, access),
            (Self::Any, _) | (Self::Read, AccessKind::Read) | (Self::Write, AccessKind::Write)
        )
    }
}

impl From<AccessSelector> for SandboxPathAccess {
    fn from(value: AccessSelector) -> Self {
        match value {
            AccessSelector::Read => Self::Read,
            AccessSelector::Write => Self::Write,
            AccessSelector::Any => Self::Any,
        }
    }
}

/// Serializable path policy layer captured from a [`PermissionPolicy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxPathPolicy {
    pub workspace_read_default: PermissionMode,
    pub workspace_write_default: PermissionMode,
    pub external_read_default: PermissionMode,
    pub external_write_default: PermissionMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_working_directories: Vec<agena_domain::SessionWorkingDirectory>,
    /// Preserves the configuration's last-matching-rule-wins ordering.
    pub rules: Vec<SandboxPathRule>,
}

/// A single ordered path rule within a [`SandboxPathPolicy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxPathRule {
    pub access: SandboxPathAccess,
    pub mode: PermissionMode,
    pub patterns: Vec<SandboxPathPattern>,
}

/// Normalized absolute or root-relative path pattern in a [`SandboxPathRule`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SandboxPathPattern {
    /// Pattern matched against normalized absolute paths.
    Absolute {
        pattern: String,
    },
    /// Relative matching preserves the special `.` spelling for the root.
    /// In particular `<workspace>/**` matches the same paths as the original
    /// permission policy rather than adopting a different glob dialect.
    Relative {
        root: PathBuf,
        pattern: String,
    },
}

/// Finer-grained read-only, writable, and denied boundaries projected inside approved launch roots.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxFilesystemRestrictions {
    /// Additional read-only boundaries inside an approved writable tree.
    pub readonly_paths: Vec<PathBuf>,
    /// More specific write overrides, always inside the original write grants.
    #[serde(default)]
    pub readwrite_paths: Vec<PathBuf>,
    /// Boundaries which must remain inaccessible even inside an allowed tree.
    pub denied_paths: Vec<PathBuf>,
    /// Host-owned subtrees to remove when partitioning broader grants.
    #[serde(default)]
    pub default_denied_paths: Vec<PathBuf>,
}

/// Complete statically granted filesystem scope for a native subprocess.
/// It contains no resource claims supplied by the model.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxFilesystemPolicy {
    pub readonly_paths: Vec<PathBuf>,
    pub readwrite_paths: Vec<PathBuf>,
    pub denied_paths: Vec<PathBuf>,
    /// Closed class/default boundaries inside broader grants. The launcher
    /// subtracts these from ancestor grants without masking explicit allowed
    /// descendants. They are not irreversible MXC deniedPaths rules.
    #[serde(default)]
    pub default_denied_paths: Vec<PathBuf>,
}

/// Error returned when compiling or validating sandbox filesystem or network policies.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SandboxPolicyError {
    #[error("sandbox execution principal is blocked")]
    Blocked,
    #[error("native MXC network policy cannot be compiled: {0}")]
    Network(String),
    #[error("sandbox path must be absolute: {path:?}")]
    RelativePath { path: PathBuf },
    #[error("sandbox policy denies {access} access to {path:?}")]
    Denied { path: PathBuf, access: &'static str },
    #[error(
        "sandbox write access also permits reading {path:?}; approve read access before launching"
    )]
    ReadApprovalRequired { path: PathBuf },
    #[error(
        "sandbox cannot safely express path rule `{pattern}` within the requested paths: {reason}"
    )]
    Unsupported { pattern: String, reason: String },
}

impl SandboxPermissionSnapshot {
    pub(crate) fn from_policies<'a>(
        blocked: bool,
        workspace_root: &Path,
        paths: impl Iterator<Item = &'a PermissionPolicy>,
        network: impl Iterator<Item = &'a NetworkPermissionPolicy>,
    ) -> Self {
        let workspace_root = if workspace_root.as_os_str().is_empty() {
            PathBuf::new()
        } else {
            PathBuf::from(normalize_path_string(workspace_root))
        };
        let managed = if workspace_root.as_os_str().is_empty() {
            None
        } else {
            Some(agena_storage_layout::StorageLayout::current().workspace_dir(&workspace_root))
        };
        let mut paths = paths.peekable();
        Self {
            blocked,
            protected_paths: ProtectedPaths::for_workspace(
                &workspace_root,
                &agena_storage_layout::StorageLayout::current(),
                paths.peek().copied(),
            ),
            path_layers: paths
                .map(|policy| SandboxPathPolicy {
                    workspace_read_default: policy.workspace_read_default,
                    workspace_write_default: policy.workspace_write_default,
                    external_read_default: policy.external_read_default,
                    external_write_default: policy.external_write_default,
                    additional_working_directories: policy.additional_working_directories.clone(),
                    rules: policy
                        .rules
                        .iter()
                        .map(|rule| {
                            let RuleMatcher::PathPattern(pattern) = &rule.matcher;
                            let relative = |root: Option<&Path>, pattern: &WildcardPattern| {
                                root.map(|root| SandboxPathPattern::Relative {
                                    root: PathBuf::from(normalize_path_string(root)),
                                    pattern: pattern.pattern.clone(),
                                })
                                .into_iter()
                                .collect()
                            };
                            let patterns = match pattern {
                                PathPattern::Workspace(pattern) => relative(
                                    (!workspace_root.as_os_str().is_empty())
                                        .then_some(workspace_root.as_path()),
                                    pattern,
                                ),
                                PathPattern::ManagedWorkspace(pattern) => {
                                    relative(managed.as_deref(), pattern)
                                }
                                PathPattern::Absolute(pattern) => {
                                    vec![SandboxPathPattern::Absolute {
                                        pattern: pattern.pattern.clone(),
                                    }]
                                }
                                PathPattern::AbsoluteAny(patterns) => patterns
                                    .iter()
                                    .map(|pattern| SandboxPathPattern::Absolute {
                                        pattern: pattern.pattern.clone(),
                                    })
                                    .collect(),
                            };
                            SandboxPathRule {
                                access: rule.selector.into(),
                                mode: rule.mode,
                                patterns,
                            }
                        })
                        .collect(),
                })
                .collect(),
            network_layers: network.map(|policy| policy.config.clone()).collect(),
            workspace_root,
            persisted_rules: Vec::new(),
        }
    }

    /// The host supplies already scope-ordered, non-revoked decisions. This
    /// never replaces the static policy or removes an authority ceiling.
    pub fn with_persisted_rules(mut self, rules: Vec<SandboxPersistedRule>) -> Self {
        self.persisted_rules = rules;
        self
    }

    /// Host storage boundaries must also constrain dependencies added by the
    /// launcher after the configured filesystem grants have been lowered.
    pub fn private_storage_roots(&self) -> Vec<PathBuf> {
        self.protected_paths.private_roots().cloned().collect()
    }

    /// Advertise only registered roots for which the current session has read authority.
    pub fn authorized_additional_working_directories(&self) -> Vec<PathBuf> {
        self.path_layers
            .first()
            .into_iter()
            .flat_map(|layer| &layer.additional_working_directories)
            .filter(|entry| {
                matches!(
                    self.authorize_path_access(AccessKind::Read, &entry.path),
                    PermissionDecision::Allow
                )
            })
            .map(|entry| entry.path.clone())
            .collect()
    }

    /// Return the workspace root (when readable) followed by all readable additional working directories.
    pub fn authorized_working_directories(&self) -> Vec<PathBuf> {
        let mut directories = self.authorized_additional_working_directories();
        if matches!(
            self.authorize_path_access(AccessKind::Read, &self.workspace_root),
            PermissionDecision::Allow
        ) {
            directories.insert(0, self.workspace_root.clone());
        }
        directories
    }

    /// Return `true` when `target` is blocked, relative, or covered by a host-protected storage boundary.
    pub fn is_protected_path(&self, access: AccessKind, target: &Path) -> bool {
        self.blocked
            || !target.is_absolute()
            || self.protected_paths.check(access, target).is_some()
    }

    /// Evaluate read or write access to an absolute `target` path across all layers and persisted rules.
    pub fn authorize_path_access(&self, access: AccessKind, target: &Path) -> PermissionDecision {
        if self.blocked {
            return denied("execution principal is blocked");
        }
        if !target.is_absolute() {
            return denied("sandbox path access requires an absolute path");
        }
        if let Some(denial) = self.protected_paths.check(access, target) {
            return denial;
        }
        let mut decision = PermissionDecision::Allow;
        for layer in &self.path_layers {
            decision = intersect(decision, layer.check(access, &self.workspace_root, target));
        }
        let target = normalize_path_string(target);
        self.apply_persisted(decision, |action| {
            matches!(action,
                PermissionAction::PathAccess { access_kind, workspace_root, target_path }
                    if access_kind == access_name(access)
                        && path_identity::equal(Path::new(workspace_root), &self.workspace_root)
                        && path_identity::equal(Path::new(target_path), Path::new(&target))
            )
        })
    }

    /// Evaluate outbound network access against the compiled native network policy.
    pub fn authorize_network_connect(&self, target: &NetworkTarget) -> PermissionDecision {
        let config = match self.native_network_policy(None) {
            Ok(config) => config,
            Err(error) => return denied(error.to_string()),
        };
        match NetworkPermissionPolicy::from_config(&config) {
            Ok(policy) => policy.check_connect(target),
            Err(error) => denied(format!("invalid native network policy: {error}")),
        }
    }

    /// DNS names carry no authority. Every concrete result is checked against
    /// every native IP policy and the same persisted decisions as literal IPs.
    pub fn authorize_resolved_network_address(
        &self,
        original: &NetworkTarget,
        resolved: &NetworkTarget,
    ) -> PermissionDecision {
        if original.port() != resolved.port() {
            return denied("resolved network address changed the approved port");
        }
        let Some(address) = numeric_host(resolved.host()) else {
            return denied("resolved network target must be a numeric IP address");
        };
        if numeric_host(original.host()).is_some_and(|original| original != address) {
            return denied("resolved network address changed the literal IP identity");
        }
        let host = if address.is_ipv6() {
            format!("[{address}]")
        } else {
            address.to_string()
        };
        let endpoint = original
            .port()
            .map_or_else(|| host.clone(), |port| format!("{host}:{port}"));
        let endpoint = match super::network::target_protocol(original) {
            NetworkProtocol::Udp => format!("udp://{endpoint}"),
            NetworkProtocol::Icmp => format!("icmp://{endpoint}"),
            NetworkProtocol::Tcp => format!("tcp://{endpoint}"),
            NetworkProtocol::Any => endpoint,
        };
        let numeric = match endpoint.parse::<NetworkTarget>() {
            Ok(target) => target,
            Err(error) => return denied(format!("invalid numeric network identity: {error}")),
        };
        let decision = self.authorize_network_connect(&numeric);
        self.apply_persisted(decision, |action| matches!(action,
            PermissionAction::NetworkAccess { target, host, port }
                if target == original.original() && host == original.host() && *port == original.port()
        ))
    }

    /// Compile independent ceilings and the optional invocation scope with AND
    /// semantics. Persisted denials are native deny rules, never proxy checks.
    pub fn native_network_policy(
        &self,
        scope: Option<&NetworkPermissionConfig>,
    ) -> Result<NetworkPermissionConfig, SandboxPolicyError> {
        if self.blocked {
            return Err(SandboxPolicyError::Blocked);
        }
        let mut layers = self.network_layers.clone();
        if let Some(scope) = scope {
            layers.push(scope.clone());
        }
        if layers.is_empty() {
            layers.push(NetworkPermissionConfig::offline());
        }
        let mut result =
            super::network::intersect_policies(&layers).map_err(SandboxPolicyError::Network)?;
        let mut persisted = Vec::new();
        let mut seen = std::collections::HashSet::new();
        // The snapshot is ordered from global to session scope. Validate the
        // final decision for each action, including modes that cannot be
        // represented natively; an obsolete Ask/Auto must not disappear.
        for rule in self.persisted_rules.iter().rev() {
            let PermissionAction::NetworkAccess { target, host, port } = &rule.action else {
                continue;
            };
            if !seen.insert((target.as_str(), host.as_str(), *port)) {
                continue;
            }
            agena_domain::validate_persisted_network_decision(
                &rule.action,
                rule.mode,
                std::env::consts::OS,
            ).map_err(|reason| SandboxPolicyError::Network(format!(
                "stored network decision is incompatible with native MXC: {reason}; replace or remove this saved decision before retrying"
            )))?;
            if rule.mode != PermissionMode::Deny {
                // Remembered allows never broaden the configured policy.
                continue;
            }
            let address = numeric_host(host).ok_or_else(|| {
                SandboxPolicyError::Network(
                    "stored network decision must use a numeric IP address".into(),
                )
            })?;
            let target = target.parse::<NetworkTarget>().map_err(|error| {
                SandboxPolicyError::Network(format!("stored network target is invalid: {error}"))
            })?;
            let protocol = super::network::target_protocol(&target);
            persisted.push(NetworkRuleConfig {
                to: Some(vec![NetworkPeerConfig {
                    cidr: format!("{address}/{}", if address.is_ipv4() { 32 } else { 128 }),
                    except: vec![],
                }]),
                ports: (protocol != NetworkProtocol::Any || port.is_some()).then(|| {
                    vec![NetworkPortConfig {
                        protocol: Some(protocol),
                        port: *port,
                        end_port: None,
                    }]
                }),
            });
        }
        if !persisted.is_empty() {
            result
                .egress
                .get_or_insert_with(NetworkEgressConfig::default)
                .deny
                .get_or_insert_with(Vec::new)
                .extend(persisted);
        }
        result
            .validate_for_platform(std::env::consts::OS)
            .map_err(SandboxPolicyError::Network)?;
        Ok(result)
    }

    fn apply_persisted(
        &self,
        base: PermissionDecision,
        matches: impl Fn(&PermissionAction) -> bool,
    ) -> PermissionDecision {
        let static_allows = matches!(base, PermissionDecision::Allow);
        let static_denies = matches!(base, PermissionDecision::Deny { .. });
        let mut decision = base;
        for rule in &self.persisted_rules {
            if !matches(&rule.action)
                || (static_allows
                    && matches!(rule.mode, PermissionMode::Ask | PermissionMode::Auto))
                || (static_denies && rule.mode != PermissionMode::Deny)
            {
                continue;
            }
            decision = decide_from_mode(rule.mode, "matched persisted sandbox permission rule");
        }
        decision
    }

    /// Authorize concrete worker I/O against this invocation's approved roots.
    /// Approval at a root covers inherited Ask/Auto policy, while a narrower
    /// rule still creates its own denial/read-only boundary.
    pub fn check_granted_path(
        &self,
        access: AccessKind,
        target: &Path,
        reads: &[PathBuf],
        writes: &[PathBuf],
    ) -> PermissionDecision {
        let grants: Vec<&PathBuf> = match access {
            AccessKind::Read => reads.iter().chain(writes).collect(),
            AccessKind::Write => writes.iter().collect(),
        };
        if !target.is_absolute() || !grants.iter().any(|grant| within(target, grant)) {
            return denied("path is outside this invocation's approved sandbox roots");
        }
        let decision = self.authorize_path_access(access, target);
        if matches!(decision, PermissionDecision::Deny { .. }) {
            return decision;
        }
        match self.filesystem_restrictions(reads, writes) {
            Err(error) => denied(error.to_string()),
            Ok(restrictions) => {
                if restrictions
                    .denied_paths
                    .iter()
                    .any(|path| within(target, path))
                    || (access == AccessKind::Write
                        && matches!(
                            writes
                                .iter()
                                .chain(&restrictions.readwrite_paths)
                                .map(|path| (path, true))
                                .chain(restrictions.readonly_paths.iter().map(|path| (path, false)))
                                .filter(|(path, _)| within(target, path))
                                .max_by_key(|(path, allowed)| (
                                    path.components().count(),
                                    !*allowed
                                )),
                            Some((_, false))
                        ))
                {
                    denied("a more specific sandbox path rule restricts this access")
                } else {
                    PermissionDecision::Allow
                }
            }
        }
    }

    /// Project finer restrictions inside launch grants. The arguments are
    /// canonical absolute paths whose access has already been approved by the
    /// normal tool pipeline. No default policy is converted into a new grant.
    ///
    /// Literal paths and complete subtrees can be represented on all MXC
    /// backends. Filename globs cannot: enumerating existing files would miss
    /// files created after launch, so such a rule returns `Unsupported`.
    pub fn filesystem_restrictions(
        &self,
        reads: &[PathBuf],
        writes: &[PathBuf],
    ) -> Result<SandboxFilesystemRestrictions, SandboxPolicyError> {
        if self.blocked {
            return Err(SandboxPolicyError::Blocked);
        }
        let reads = normalized_paths(reads)?;
        let writes = normalized_paths(writes)?;
        let all_reads: Vec<_> = reads.iter().chain(&writes).cloned().collect();
        for (paths, access) in [(&all_reads, AccessKind::Read), (&writes, AccessKind::Write)] {
            for path in paths {
                if matches!(
                    self.authorize_path_access(access, path),
                    PermissionDecision::Deny { .. }
                ) {
                    return Err(SandboxPolicyError::Denied {
                        path: path.clone(),
                        access: access_name(access),
                    });
                }
            }
        }
        for path in &writes {
            if !matches!(
                self.authorize_path_access(AccessKind::Read, path),
                PermissionDecision::Allow
            ) && !reads.iter().any(|read| within(path, read))
            {
                return Err(SandboxPolicyError::ReadApprovalRequired { path: path.clone() });
            }
        }
        let mut restrictions = SandboxFilesystemRestrictions::default();
        for layer in &self.path_layers {
            for (access, grants) in [(AccessKind::Read, &all_reads), (AccessKind::Write, &writes)] {
                for grant in grants {
                    // Existing regular-file grants have no descendants. A
                    // directory (or future directory) must not turn a literal
                    // allow at its root into permission for denied children.
                    if grant.is_file() {
                        continue;
                    }
                    let mode = layer.subtree_default(access, &self.workspace_root, grant);
                    if mode == PermissionMode::Deny
                        || (mode != PermissionMode::Allow
                            && matches!(
                                layer.check(access, &self.workspace_root, grant),
                                PermissionDecision::Allow
                            ))
                    {
                        return Err(SandboxPolicyError::Unsupported {
                            pattern: grant.to_string_lossy().into_owned(),
                            reason: "a literal directory grant does not approve its more restrictive descendant default; grant a subtree explicitly".into(),
                        });
                    }
                }
            }
            for (index, rule) in layer.rules.iter().enumerate() {
                if rule.mode == PermissionMode::Allow || !rule.access.matches(AccessKind::Read) {
                    continue;
                }
                for pattern in &rule.patterns {
                    let grants = &all_reads;
                    let global_deny = rule.mode == PermissionMode::Deny;
                    if grants.is_empty() && !global_deny {
                        continue;
                    }
                    // Explicit read denials also cover platform runtime
                    // baselines and inherited ACL access outside grants.
                    let global_roots = [pattern.filesystem_root()];
                    let boundary =
                        pattern.boundary(if global_deny { &global_roots } else { grants })?;
                    let Some((path, recursive)) = boundary else {
                        continue;
                    };
                    let mode = if recursive {
                        layer.rules[index + 1..]
                            .iter()
                            .rfind(|later| {
                                later.access.matches(AccessKind::Read)
                                    && later
                                        .patterns
                                        .iter()
                                        .any(|pattern| pattern.covers_subtree(&path))
                            })
                            .map_or(rule.mode, |later| later.mode)
                    } else {
                        rule.mode
                    };
                    if mode != PermissionMode::Allow {
                        self.add_read_boundary(
                            &mut restrictions,
                            mode,
                            &path,
                            recursive,
                            grants,
                            global_deny,
                        )?;
                    }
                }
            }
            // A grant outside a workspace can contain that workspace (or a stricter
            // read-only working directory), whose class defaults must still be enforced.
            for (root, dir_access) in layer.working_directories(&self.workspace_root) {
                let read_mode = super::working_directory_class_mode(
                    AccessKind::Read,
                    dir_access,
                    layer.workspace_read_default,
                    layer.workspace_write_default,
                );
                if read_mode != PermissionMode::Allow
                    && all_reads
                        .iter()
                        .any(|grant| !path_identity::equal(root, grant) && within(root, grant))
                {
                    self.add_read_boundary(
                        &mut restrictions,
                        read_mode,
                        root,
                        true,
                        &all_reads,
                        false,
                    )?;
                }
                let write_mode = super::working_directory_class_mode(
                    AccessKind::Write,
                    dir_access,
                    layer.workspace_read_default,
                    layer.workspace_write_default,
                );
                if write_mode != PermissionMode::Allow
                    && writes
                        .iter()
                        .any(|grant| !path_identity::equal(root, grant) && within(root, grant))
                {
                    let normalized_root = PathBuf::from(normalize_path_string(root));
                    if !restrictions
                        .readonly_paths
                        .iter()
                        .any(|existing| path_identity::equal(existing, &normalized_root))
                    {
                        restrictions.readonly_paths.push(normalized_root);
                    }
                }
            }
        }
        for rule in &self.persisted_rules {
            let PermissionAction::PathAccess {
                access_kind,
                workspace_root,
                target_path,
            } = &rule.action
            else {
                continue;
            };
            if !path_identity::equal(Path::new(workspace_root), &self.workspace_root) {
                continue;
            }
            if access_kind != "read" {
                continue;
            }
            let grants = &all_reads;
            let path = PathBuf::from(normalize_path_string(Path::new(target_path)));
            let global_deny = rule.mode == PermissionMode::Deny;
            if rule.mode != PermissionMode::Allow
                && (global_deny || grants.iter().any(|grant| within(&path, grant)))
            {
                self.add_read_boundary(
                    &mut restrictions,
                    rule.mode,
                    &path,
                    false,
                    grants,
                    global_deny,
                )?;
            }
        }
        restrictions.denied_paths.sort();
        restrictions.denied_paths.dedup();
        (restrictions.readonly_paths, restrictions.readwrite_paths) =
            self.scoped_write_boundaries(&all_reads, &writes, &restrictions.denied_paths)?;
        restrictions.default_denied_paths = self
            .protected_paths
            .private_roots()
            .filter(|path| all_reads.iter().any(|grant| within(path, grant)))
            .cloned()
            .collect();
        // A broad grant can contain the instance's workspaces parent. Reopen
        // only the current workspace state, at most with the original grant.
        if let Some(state) = self.protected_paths.own_state().filter(|state| {
            state.is_dir()
                && restrictions
                    .default_denied_paths
                    .iter()
                    .any(|path| within(state, path))
                && !restrictions
                    .denied_paths
                    .iter()
                    .any(|path| within(state, path))
        }) && self.scoped_access_allowed(AccessKind::Read, state, &all_reads)?
        {
            if writes.iter().any(|grant| within(state, grant))
                && self.scoped_access_allowed(AccessKind::Write, state, &writes)?
            {
                restrictions.readwrite_paths.push(state.to_path_buf());
            } else {
                restrictions.readonly_paths.push(state.to_path_buf());
            }
        }
        Ok(restrictions)
    }

    fn add_read_boundary(
        &self,
        result: &mut SandboxFilesystemRestrictions,
        rule_mode: PermissionMode,
        path: &Path,
        recursive: bool,
        grants: &[PathBuf],
        global_deny: bool,
    ) -> Result<(), SandboxPolicyError> {
        if !global_deny
            && !grants
                .iter()
                .any(|grant| within(path, grant) || within(grant, path))
        {
            return Ok(());
        }
        // A launch grant approves Ask/Auto at its own root and inherited
        // policy. A more specific descendant rule is a separate boundary.
        if rule_mode != PermissionMode::Deny && grants.iter().any(|grant| within(grant, path)) {
            return Ok(());
        }
        let decision = self.authorize_path_access(AccessKind::Read, path);
        // A subtree cannot be proven safe by probing a synthetic filename:
        // another rule may allow that one name while denying the rest.
        let restricted = recursive || !matches!(decision, PermissionDecision::Allow);
        if !restricted {
            return Ok(());
        }
        // A denied parent with an explicit child grant has different overlap
        // semantics across OS backends. Refuse that ambiguous launch.
        if grants.iter().any(|grant| within(grant, path)) {
            return Err(SandboxPolicyError::Unsupported {
                pattern: path.to_string_lossy().into_owned(),
                reason: "an approved path overlaps a stricter ancestor or whole-tree restriction"
                    .into(),
            });
        }
        result.denied_paths.push(path.to_path_buf());
        Ok(())
    }
}

impl SandboxPathPolicy {
    fn working_directories<'a>(
        &'a self,
        workspace: &'a Path,
    ) -> impl Iterator<Item = (&'a Path, agena_domain::SessionWorkingDirectoryAccess)> {
        (!workspace.as_os_str().is_empty())
            .then_some((
                workspace,
                agena_domain::SessionWorkingDirectoryAccess::Inherit,
            ))
            .into_iter()
            .chain(
                self.additional_working_directories
                    .iter()
                    .map(|entry| (entry.path.as_path(), entry.access)),
            )
    }

    fn containing_workspace<'a>(
        &'a self,
        workspace: &'a Path,
        target: &Path,
    ) -> Option<(&'a Path, agena_domain::SessionWorkingDirectoryAccess)> {
        self.working_directories(workspace)
            .filter(|(root, _)| within(target, root))
            .max_by_key(|(root, _)| root.components().count())
    }

    fn subtree_default(
        &self,
        access: AccessKind,
        workspace_root: &Path,
        target: &Path,
    ) -> PermissionMode {
        if let Some(rule) = self.rules.iter().rev().find(|rule| {
            rule.access.matches(access)
                && rule
                    .patterns
                    .iter()
                    .any(|pattern| pattern.covers_subtree(target))
        }) {
            return rule.mode;
        }
        match self.containing_workspace(workspace_root, target) {
            Some((_, dir_access)) => super::working_directory_class_mode(
                access,
                dir_access,
                self.workspace_read_default,
                self.workspace_write_default,
            ),
            None => match access {
                AccessKind::Read => self.external_read_default,
                AccessKind::Write => self.external_write_default,
            },
        }
    }

    fn check(
        &self,
        access: AccessKind,
        workspace_root: &Path,
        target: &Path,
    ) -> PermissionDecision {
        for rule in self.rules.iter().rev() {
            if rule.access.matches(access)
                && rule.patterns.iter().any(|pattern| pattern.matches(target))
            {
                return decide_from_mode(rule.mode, "matched sandbox path rule");
            }
        }
        let mode = match self.containing_workspace(workspace_root, target) {
            Some((_, dir_access)) => super::working_directory_class_mode(
                access,
                dir_access,
                self.workspace_read_default,
                self.workspace_write_default,
            ),
            None => match access {
                AccessKind::Read => self.external_read_default,
                AccessKind::Write => self.external_write_default,
            },
        };
        decide_from_mode(mode, "matched sandbox path class default")
    }
}

impl SandboxPathPattern {
    fn filesystem_root(&self) -> PathBuf {
        let path = match self {
            Self::Absolute { pattern } => Path::new(pattern),
            Self::Relative { root, .. } => root.as_path(),
        };
        path.ancestors().last().unwrap_or(path).to_path_buf()
    }

    fn covers_subtree(&self, path: &Path) -> bool {
        let pattern = match self {
            Self::Absolute { pattern } | Self::Relative { pattern, .. } => pattern,
        };
        if !pattern.ends_with('*') {
            return false;
        }
        self.boundary(&[path.to_path_buf()])
            .ok()
            .flatten()
            .is_some_and(|(root, recursive)| recursive && within(path, &root))
    }

    fn matches(&self, target: &Path) -> bool {
        let absolute = normalize_path_string(target);
        match self {
            Self::Absolute { pattern } => WildcardPattern::new(pattern).matches_path(&absolute),
            Self::Relative { root, pattern } => {
                let root = normalize_path_string(root);
                relative_path_norm(Path::new(&absolute), Path::new(&root))
                    .is_some_and(|relative| WildcardPattern::new(pattern).matches_path(&relative))
            }
        }
    }

    fn boundary(&self, grants: &[PathBuf]) -> Result<Option<(PathBuf, bool)>, SandboxPolicyError> {
        let (root, pattern) = match self {
            Self::Absolute { pattern } => (None, pattern.as_str()),
            Self::Relative { root, pattern } => (Some(root.as_path()), pattern.as_str()),
        };
        let path_for = |pattern: &str| -> PathBuf {
            let path = match root {
                Some(root) if pattern.is_empty() || pattern == "." => root.to_path_buf(),
                Some(root) => root.join(pattern),
                None => PathBuf::from(pattern),
            };
            PathBuf::from(normalize_path_string(&path))
        };
        if !pattern.contains(['*', '?']) {
            let path = path_for(pattern);
            return Ok(grants
                .iter()
                .any(|grant| within(&path, grant) || within(grant, &path))
                .then_some((path, false)));
        }
        // `*` in Agena matches directory separators, so only a complete
        // trailing subtree has a portable filesystem-policy representation.
        let without_stars = pattern.trim_end_matches('*');
        if !without_stars.contains(['*', '?'])
            && (without_stars.ends_with('/') || (without_stars.is_empty() && root.is_some()))
        {
            // Absolute root prefixes must retain their separator: "/" must
            // not become a relative empty path and "C:/" must not become C:.
            let path = path_for(if root.is_some() {
                without_stars.trim_end_matches('/')
            } else {
                without_stars
            });
            return Ok(grants
                .iter()
                .any(|grant| within(&path, grant) || within(grant, &path))
                .then_some((path, true)));
        }
        let prefix = pattern.split(['*', '?']).next().unwrap_or_default();
        let parent = prefix.rsplit_once('/').map_or("", |(parent, _)| parent);
        let affected = if root.is_none() && parent.is_empty() {
            PathBuf::from(std::path::MAIN_SEPARATOR_STR)
        } else {
            path_for(parent)
        };
        if grants
            .iter()
            .any(|grant| within(&affected, grant) || within(grant, &affected))
        {
            return Err(SandboxPolicyError::Unsupported {
                pattern: match root { Some(root) => root.join(pattern).to_string_lossy().into_owned(), None => pattern.into() },
                reason: "wildcard restrictions require enforcement for future files, not an enumeration of existing matches".into(),
            });
        }
        Ok(None)
    }
}

fn numeric_host(host: &str) -> Option<IpAddr> {
    let address = host.trim_matches(['[', ']']).parse::<IpAddr>().ok()?;
    Some(match address {
        IpAddr::V6(address) => address
            .to_ipv4_mapped()
            .map_or(IpAddr::V6(address), IpAddr::V4),
        address => address,
    })
}

fn normalized_paths(paths: &[PathBuf]) -> Result<Vec<PathBuf>, SandboxPolicyError> {
    paths
        .iter()
        .map(|path| {
            if !path.is_absolute() {
                return Err(SandboxPolicyError::RelativePath { path: path.clone() });
            }
            Ok(PathBuf::from(normalize_path_string(path)))
        })
        .collect()
}

fn within(path: &Path, root: &Path) -> bool {
    if root.as_os_str().is_empty() {
        return false;
    }
    let path = PathBuf::from(normalize_path_string(path));
    let root = PathBuf::from(normalize_path_string(root));
    path_identity::within(&path, &root)
}

fn access_name(access: AccessKind) -> &'static str {
    match access {
        AccessKind::Read => "read",
        AccessKind::Write => "write",
    }
}

fn denied(reason: impl Into<String>) -> PermissionDecision {
    PermissionDecision::Deny {
        reason: reason.into(),
    }
}

fn intersect(left: PermissionDecision, right: PermissionDecision) -> PermissionDecision {
    match (&left, &right) {
        (PermissionDecision::Deny { .. }, _) => left,
        (_, PermissionDecision::Deny { .. }) => right,
        (PermissionDecision::Ask { .. }, _) => left,
        (_, PermissionDecision::Ask { .. }) => right,
        (PermissionDecision::Auto { .. }, _) => left,
        (_, PermissionDecision::Auto { .. }) => right,
        _ => PermissionDecision::Allow,
    }
}

#[cfg(test)]
mod tests;

mod configured;
mod scoped;
