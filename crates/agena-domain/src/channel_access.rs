//! Host-owned authorization for externally authenticated chat identities.
//! Provider metadata identifies the sender/scope; it never assigns Agena roles.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

/// A chat platform account owned by one binding.
///
/// The conversation kind is not part of the account: one account serves direct
/// chats, groups and broadcast channels at once, and each message carries its
/// own kind. Keeping the kind out of the account identity is what lets one
/// binding serve every room shape the adapter reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChannelAccount {
    pub tenant: String,
    pub account: String,
}

/// The chat transport identity: tenant plus account. No room shape here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChannelIdentity {
    pub tenant: String,
    pub account: String,
}

impl ChannelIdentity {
    /// Extracts the `ChannelAccount` corresponding to this transport identity.
    pub fn account(&self) -> ChannelAccount {
        ChannelAccount {
            tenant: self.tenant.clone(),
            account: self.account.clone(),
        }
    }
}
/// Verified ingress metadata attached to an incoming external chat message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChannelEnvelope {
    pub identity: ChannelIdentity,
    /// The shape of the room this specific message arrived in. It lives on the
    /// message, not on the account: one account serves direct chats, groups and
    /// broadcast channels at once.
    pub kind: crate::ConversationKind,
    /// The installed adapter verifies these facts with its platform. A user
    /// cannot obtain membership just by putting an ID/role in message text.
    pub actor_verified: bool,
    pub is_member: bool,
    pub addressed_to_bot: bool,
    pub verified_at_ms: i64,
}
/// Host-assigned membership role for an external chat participant.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ChannelRole {
    /// Explicitly denied access to this binding.
    Blocked,
    /// Standard admitted participant.
    #[default]
    Member,
    /// Elevated participant without membership-management authority.
    Operator,
    /// Can manage lower-ranked member assignments remotely.
    Administrator,
    /// Local binding owner with highest administrative rank.
    Owner,
}
impl ChannelRole {
    /// Returns the canonical snake_case role string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::Member => "member",
            Self::Operator => "operator",
            Self::Administrator => "administrator",
            Self::Owner => "owner",
        }
    }
    /// Returns `true` for roles permitted to manage lower-ranked members.
    pub fn can_manage(self) -> bool {
        matches!(self, Self::Administrator | Self::Owner)
    }
    /// Parses a canonical snake_case role string.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "blocked" => Some(Self::Blocked),
            "member" => Some(Self::Member),
            "operator" => Some(Self::Operator),
            "administrator" => Some(Self::Administrator),
            "owner" => Some(Self::Owner),
            _ => None,
        }
    }
}
/// Explicit local role assignment for one external chat actor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChannelMember {
    pub actor: String,
    pub role: ChannelRole,
    #[serde(default)]
    pub expires_at_ms: Option<i64>,
}
/// How one conversation's sessions are partitioned.
///
/// `PerConversation` is the default: a group is one session shared by all of
/// its members, a direct chat is one session per participant, and a channel is
/// one session per channel. Context is never merged across conversations or
/// across platform accounts.
///
/// `PerActor` additionally splits a single conversation by speaker. It is an
/// explicit opt-in for rooms whose members must not share a transcript.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChannelSessionMode {
    #[default]
    PerConversation,
    PerActor,
}
/// How threaded messages in a multi-party room map onto sessions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChannelThreadMode {
    /// Match the exact thread identifier reported by the adapter.
    #[default]
    Exact,
    /// Isolate each thread into its own session.
    PerThread,
}
/// Condition controlling when the bot responds to incoming channel messages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChannelTrigger {
    /// Respond only in direct messages or when explicitly mentioned.
    #[default]
    DirectOrMention,
    /// Respond to every admitted message in the room.
    EveryMessage,
}
/// Capability grant scoped to a channel binding or automated service session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ChannelGrant {
    /// Legacy binding and automated-report tools. Named permission profiles
    /// select tools through their execution rules.
    pub tools: BTreeSet<String>,
    /// Fine-grained MCP server -> exact remote tool names. The generic MCP
    /// gateway and connection-management tools are never directly grantable.
    pub mcp_tools: BTreeMap<String, BTreeSet<String>>,
    pub private_memory: bool,
    pub source_workspace: bool,
    /// No network by default, including loopback/private targets. Explicit
    /// Literal IP or IP:port grants intersect the source session's permission cap.
    pub network_hosts: BTreeSet<String>,
}

const CHANNEL_MCP_TOOLS: &[&str] = &["agena.mcp.tools.call", "agena.mcp.tools.search"];
const CHANNEL_MEMORY_TOOLS: &[&str] = &[
    "agena.memory.list",
    "agena.memory.get",
    "agena.memory.search",
    "agena.memory.write",
    "agena.memory.delete",
    "agena.companion.manage",
];

// These plugins manage resources beyond the conversation's execution scope.
// Only the scoped entry points above and the legacy explicit Bot grant can
// be exposed to ordinary channel members.
fn is_channel_management_tool(canonical: &str) -> bool {
    let mut parts = canonical.splitn(3, '.');
    parts.next() == Some("agena")
        && matches!(
            parts.next(),
            Some(
                "auth"
                    | "bot"
                    | "companion"
                    | "config"
                    | "cron"
                    | "desktop"
                    | "marketplace"
                    | "mcp"
                    | "memory"
                    | "monitor"
                    | "oauth"
                    | "permission"
                    | "permissions"
                    | "plugin"
                    | "plugins"
                    | "provider"
                    | "runtime"
                    | "secret"
                    | "secrets"
                    | "session"
                    | "settings"
            )
        )
}

impl ChannelGrant {
    /// Returns `true` if `server`/`tool` is explicitly allowlisted in `mcp_tools`.
    pub fn allows_mcp_tool(&self, server: &str, tool: &str) -> bool {
        self.mcp_tools
            .get(server)
            .is_some_and(|tools| tools.contains(tool))
    }

    /// Returns `true` if this grant enables any tools, memory, workspace, or network access.
    pub fn has_effects(&self) -> bool {
        !self.tools.is_empty()
            || !self.mcp_tools.is_empty()
            || self.private_memory
            || self.source_workspace
            || !self.network_hosts.is_empty()
    }
    /// Validates tool IDs, MCP server/tool entries, and literal network destinations.
    pub fn validate(&self) -> Result<(), String> {
        if self.tools.len() > 64 || self.network_hosts.len() > 32 || self.mcp_tools.len() > 16 {
            return Err("channel grant exceeds tool/network bounds".into());
        }
        for tool in &self.tools {
            if tool.len() > 160
                || tool.split('.').count() < 3
                || !tool
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            {
                return Err("channel tools require exact canonical IDs; wildcards and aliases are not accepted".into());
            }
            if tool != "agena.bot.sessions" && is_channel_management_tool(tool) {
                return Err(format!(
                    "{tool} cannot be granted directly to a channel; use the scoped capability controls"
                ));
            }
        }
        for (server, tools) in &self.mcp_tools {
            if !valid_channel_id(server)
                || server.contains('*')
                || tools.is_empty()
                || tools.len() > 32
                || tools
                    .iter()
                    .any(|tool| !valid_channel_id(tool) || tool.contains('*'))
            {
                return Err("MCP grants require exact server/tool identities, at most 16 servers and 32 tools per server".into());
            }
        }
        for host in &self.network_hosts {
            network_grant_rule(host)?;
        }
        Ok(())
    }
    fn scoped_tools(&self) -> impl Iterator<Item = &'static str> {
        (!self.mcp_tools.is_empty())
            .then_some(CHANNEL_MCP_TOOLS)
            .into_iter()
            .chain(self.private_memory.then_some(CHANNEL_MEMORY_TOOLS))
            .flatten()
            .copied()
    }

    /// Returns the union of directly granted tools and scoped MCP/memory entry-point tools.
    pub fn allowed_tools(&self) -> BTreeSet<String> {
        self.tools
            .iter()
            .cloned()
            .chain(self.scoped_tools().map(str::to_owned))
            .collect()
    }
}
/// Host-owned access policy governing one external chat channel binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChannelAccessPolicy {
    pub identity: ChannelIdentity,
    /// Room shapes this binding may serve. Empty means every shape the adapter
    /// reports. The shape of any individual message is still decided per
    /// message, and `Direct` keeps its stricter session rules wherever it
    /// appears.
    #[serde(default)]
    pub kinds: BTreeSet<crate::ConversationKind>,
    #[serde(default)]
    pub session_mode: ChannelSessionMode,
    #[serde(default)]
    pub thread_mode: ChannelThreadMode,
    #[serde(default)]
    pub trigger: ChannelTrigger,
    /// Explicit local assignments override the open-member option, including
    /// a Blocked entry. Remote platform administrator claims are ignored.
    pub members: Vec<ChannelMember>,
    /// Locally trusted actors who may use the source session's capabilities.
    /// Roles alone never grant this access. These actors use separate
    /// per-speaker conversations, even when ordinary members share a room.
    #[serde(default)]
    pub administrator_actors: BTreeSet<String>,
    /// Unlisted platform members can only get chat-only Member access. This
    /// option never confers the binding capability grant.
    #[serde(default)]
    pub allow_unlisted_chat: bool,
    /// Capabilities available to every admitted member of this binding.
    ///
    /// Ordinary members share one grant and may share a transcript. Locally
    /// trusted source administrators have isolated per-speaker transcripts.
    #[serde(default)]
    pub grant: ChannelGrant,
    #[serde(default = "daily")]
    /// 0 removes the per-member daily cap.
    pub per_user_daily_limit: u32,
    /// Explicit automated posts use a separate service session, never borrow
    /// a human owner's private chat or memories.
    #[serde(default)]
    pub allow_automated_reports: bool,
    #[serde(default)]
    pub service_grant: ChannelGrant,
}
fn daily() -> u32 {
    50
}
/// Returns `true` if `value` is a non-empty, non-reserved channel identifier without whitespace or control characters.
pub fn valid_channel_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
        && !matches!(value, "*" | "@service" | "@shared" | "@unattributed")
}
impl ChannelAccessPolicy {
    /// Source access requires both an explicit local grant and a current
    /// administrative membership. Platform labels and role promotions
    /// cannot create a new source administrator.
    pub fn is_source_administrator(&self, actor: &str, now: i64) -> bool {
        self.administrator_actors.contains(actor)
            && self
                .member(actor, now)
                .is_ok_and(|(role, _)| role.can_manage())
    }

    /// Returns the effective session partitioning mode for `actor` at timestamp `now`.
    pub fn session_mode_for(&self, actor: &str, now: i64) -> ChannelSessionMode {
        if self.is_source_administrator(actor, now) {
            ChannelSessionMode::PerActor
        } else {
            self.session_mode
        }
    }

    /// True when this binding may serve the given room shape.
    pub fn serves(&self, kind: crate::ConversationKind) -> bool {
        self.kinds.is_empty() || self.kinds.contains(&kind)
    }

    /// True when this binding is limited to one-to-one conversations.
    pub fn direct_only(&self) -> bool {
        !self.kinds.is_empty()
            && self
                .kinds
                .iter()
                .all(|kind| *kind == crate::ConversationKind::Direct)
    }

    /// Validates policy invariants including owner presence, member IDs, and grant safety.
    pub fn validate(&self, now: i64) -> Result<(), String> {
        if !valid_channel_id(&self.identity.tenant) || !valid_channel_id(&self.identity.account) {
            return Err("channel tenant and account must be exact stable IDs".into());
        }
        if self.members.is_empty() || self.members.len() > 128 || self.per_user_daily_limit > 1000 {
            return Err(
                "channel policy needs 1–128 assignments and a daily user limit of 0–1000 (0 means no limit)".into(),
            );
        }
        if self.administrator_actors.len() > 128
            || self
                .administrator_actors
                .iter()
                .any(|actor| !valid_channel_id(actor))
        {
            return Err("source administrators require at most 128 exact member IDs".into());
        }
        let mut seen = BTreeSet::new();
        let mut owner = false;
        for m in &self.members {
            if !valid_channel_id(&m.actor) || !seen.insert(&m.actor) {
                return Err("channel member IDs must be valid and unique".into());
            }
            if m.role == ChannelRole::Owner && m.expires_at_ms.is_none_or(|expiry| expiry > now) {
                owner = true;
            }
        }
        if !owner {
            return Err("channel policy needs at least one unexpired local owner".into());
        }
        // A direct-only binding keeps the strict one-partner rules. A binding
        // that also serves groups may use per-thread and open-member options,
        // which stay gated per message by `serves`/`admits_direct`.
        if self.kinds.contains(&crate::ConversationKind::Direct)
            && (self.thread_mode != ChannelThreadMode::Exact || self.allow_unlisted_chat)
        {
            return Err(
                "direct messages require exact-thread sessions and explicit participants".into(),
            );
        }
        self.grant.validate()?;
        self.service_grant.validate()?;
        if self.service_grant.private_memory {
            return Err("automated report sessions cannot use human private memories".into());
        }
        if !self.allow_automated_reports && self.service_grant.has_effects() {
            return Err("service capabilities require explicit automated-report consent".into());
        }
        Ok(())
    }
    /// Resolves `actor`'s current role and optional expiry at timestamp `now`.
    pub fn member(
        &self,
        actor: &str,
        now: i64,
    ) -> Result<(ChannelRole, Option<i64>), &'static str> {
        if !valid_channel_id(actor) {
            return Err("invalid_or_reserved_sender_identity");
        }
        if let Some(m) = self.members.iter().find(|m| m.actor == actor) {
            if m.role == ChannelRole::Blocked {
                return Err("member_blocked");
            }
            if m.expires_at_ms.is_some_and(|expiry| now >= expiry) {
                return Err("membership_expired");
            }
            return Ok((m.role, m.expires_at_ms));
        }
        if self.allow_unlisted_chat {
            Ok((ChannelRole::Member, None))
        } else {
            Err("member_not_authorized")
        }
    }
    /// Applies a remote role update requested by `actor` for `target`, enforcing anti-escalation rules.
    pub fn remote_assignment(
        &self,
        actor: &str,
        target: &str,
        new_role: ChannelRole,
        now: i64,
    ) -> Result<Self, &'static str> {
        let (role, _) = self.member(actor, now)?;
        if !role.can_manage() {
            return Err("members_manage_denied");
        }
        if !valid_channel_id(target) || actor == target || new_role >= role {
            return Err("role_escalation_denied");
        }
        if self
            .members
            .iter()
            .find(|m| m.actor == target)
            .is_some_and(|m| m.role >= role)
        {
            return Err("peer_or_higher_role_denied");
        }
        let mut next = self.clone();
        // Remote membership changes can revoke source access but cannot
        // recreate it through a later role promotion.
        next.administrator_actors.remove(target);
        if let Some(member) = next.members.iter_mut().find(|m| m.actor == target) {
            member.role = new_role;
        } else {
            if next.members.len() >= 128 {
                return Err("member_capacity_reached");
            }
            next.members.push(ChannelMember {
                actor: target.into(),
                role: new_role,
                expires_at_ms: None,
            });
        }
        Ok(next)
    }
}

/// The isolation facts of one channel conversation.
///
/// This is stored with the session: which binding, which external conversation
/// and thread, and which private directories belong to it. It deliberately
/// carries no speaker identity and no capabilities — a group conversation has
/// many speakers, and each message brings its own authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionChannelScope {
    pub binding_id: String,
    pub identity: ChannelAccount,
    pub resource: String,
    pub thread: Option<String>,
    pub kind: crate::ConversationKind,
    pub memory_workspace_root: PathBuf,
    pub private_paths: BTreeSet<PathBuf>,
}

impl SessionChannelScope {
    /// Returns the conversation shape (`Direct`, `Group`, or `Broadcast`) of this scope.
    pub fn conversation_kind(&self) -> crate::ConversationKind {
        self.kind
    }

    /// Resolve the directories this conversation may touch through the
    /// permission fence. Capabilities are added separately, per execution.
    pub fn permission_fence(&self, granted_paths: &BTreeSet<PathBuf>) -> crate::PermissionConfig {
        permission_fence(&self.private_paths, granted_paths, &BTreeSet::new())
    }
}

/// The authority of one message's speaker, valid for that execution only.
///
/// Workers, agents and forks inherit the authority of the execution that
/// spawned them, never the authority of another speaker in the same room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChannelAuthority {
    pub binding_id: String,
    /// Host-owned platform and user-group identity for this execution.
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub group_ids: Vec<String>,
    #[serde(default)]
    pub profile_ids: Vec<String>,
    /// Fingerprint of the selected global access-control configuration.
    #[serde(default)]
    pub profile_fingerprint: String,
    #[serde(default)]
    #[schemars(with = "serde_json::Value")]
    pub permission_overlay: crate::PermissionConfig,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub permission_complete: bool,
    pub epoch: i64,
    pub actor: String,
    pub role: ChannelRole,
    pub identity: ChannelIdentity,
    pub resource: String,
    pub kind: crate::ConversationKind,
    pub thread: Option<String>,
    pub session_mode: ChannelSessionMode,
    pub grant: ChannelGrant,
    /// Host-derived source access, checked against the live local policy.
    #[serde(default)]
    pub source_admin: bool,
    /// 0 means no expiry. Finite membership expiries still bound the token.
    pub expires_at_ms: i64,
    pub memory_workspace_root: PathBuf,
    /// Original Bot workspace; consulted only when the live grant permits it.
    #[serde(default)]
    pub source_workspace_root: Option<PathBuf>,
    pub private_paths: BTreeSet<PathBuf>,
    #[serde(default)]
    pub revoked: bool,
}
impl ChannelAuthority {
    /// Build the per-execution authority for one speaker in a scope.
    pub fn for_speaker(
        scope: &SessionChannelScope,
        epoch: i64,
        actor: impl Into<String>,
        role: ChannelRole,
        grant: ChannelGrant,
        session_mode: ChannelSessionMode,
        expires_at_ms: i64,
    ) -> Self {
        Self {
            binding_id: scope.binding_id.clone(),
            platform: String::new(),
            group_ids: Vec::new(),
            profile_ids: Vec::new(),
            profile_fingerprint: String::new(),
            permission_overlay: Default::default(),
            permission_complete: false,
            epoch,
            actor: actor.into(),
            role,
            identity: ChannelIdentity {
                tenant: scope.identity.tenant.clone(),
                account: scope.identity.account.clone(),
            },
            resource: scope.resource.clone(),
            kind: scope.kind,
            thread: scope.thread.clone(),
            session_mode,
            grant,
            source_admin: false,
            expires_at_ms,
            memory_workspace_root: scope.memory_workspace_root.clone(),
            source_workspace_root: None,
            private_paths: scope.private_paths.clone(),
            revoked: false,
        }
    }

    /// The conversation scope this authority belongs to.
    pub fn scope(&self) -> SessionChannelScope {
        SessionChannelScope {
            binding_id: self.binding_id.clone(),
            identity: self.identity.account(),
            resource: self.resource.clone(),
            thread: self.thread.clone(),
            kind: self.kind,
            memory_workspace_root: self.memory_workspace_root.clone(),
            private_paths: self.private_paths.clone(),
        }
    }

    /// Returns `true` when this authority is neither revoked nor expired at `now`.
    pub fn active_at(&self, now: i64) -> bool {
        !self.revoked && (self.expires_at_ms == 0 || now < self.expires_at_ms)
    }

    /// Returns `true` when tool permissions are governed by resolved access-control profiles.
    pub fn uses_profile_tool_permissions(&self) -> bool {
        !self.profile_ids.is_empty() && valid_channel_id(&self.actor)
    }

    /// Check the conversation's execution scope. The executor still applies
    /// the effective tool rules and permission ceilings to every invocation.
    pub fn allows_tool(&self, canonical: &str, now: i64) -> bool {
        self.actor != "@shared"
            && self.active_at(now)
            && (self.source_admin
                || self.grant.scoped_tools().any(|tool| tool == canonical)
                || if self.uses_profile_tool_permissions() {
                    !is_channel_management_tool(canonical)
                } else {
                    self.grant.tools.contains(canonical)
                })
    }
    /// Returns `true` if `server`/`tool` is permitted for this speaker at timestamp `now`.
    pub fn allows_mcp_tool(&self, server: &str, tool: &str, now: i64) -> bool {
        self.actor != "@shared"
            && self.active_at(now)
            && (self.source_admin || self.grant.allows_mcp_tool(server, tool))
    }
    /// Returns `true` if this speaker may access private memory.
    pub fn allows_private_memory(&self) -> bool {
        self.actor != "@shared" && (self.source_admin || self.grant.private_memory)
    }
    /// Builds the effective path and network permission fence for this execution.
    pub fn permission_fence(&self) -> crate::PermissionConfig {
        if self.source_admin {
            return crate::PermissionConfig::default();
        }
        let granted_paths = if self.grant.source_workspace {
            self.source_workspace_root.iter().cloned().collect()
        } else {
            BTreeSet::new()
        };
        permission_fence(
            &self.private_paths,
            &granted_paths,
            &self.grant.network_hosts,
        )
    }
}

/// Shared fence construction: private paths stay reachable, everything outside
/// is denied, and only explicitly granted network destinations open.
fn permission_fence(
    private_paths: &BTreeSet<PathBuf>,
    granted_paths: &BTreeSet<PathBuf>,
    network_hosts: &BTreeSet<String>,
) -> crate::PermissionConfig {
    use crate::{NetworkPermissionConfig, PathAccessModes, PathPermissionConfig, PermissionMode};
    let deny = PermissionMode::Deny;
    let allow = PermissionMode::Allow;
    let mut rules = indexmap::IndexMap::new();
    for path in private_paths.iter().chain(granted_paths.iter()) {
        let path = path.to_string_lossy().into_owned();
        let modes = PathAccessModes {
            read: Some(allow),
            write: Some(allow),
        };
        rules.insert(path.clone(), modes.clone());
        rules.insert(format!("{path}/**"), modes);
    }
    let mut network = NetworkPermissionConfig::offline();
    // Invalid grants cannot broaden access even if a caller skipped validate().
    network.egress.as_mut().expect("offline egress").allow = Some(
        network_hosts
            .iter()
            .filter_map(|host| network_grant_rule(host).ok())
            .collect(),
    );
    crate::PermissionConfig {
        path: Some(PathPermissionConfig {
            workspace: Some(PathAccessModes {
                read: Some(allow),
                write: Some(allow),
            }),
            external: Some(PathAccessModes {
                read: Some(deny),
                write: Some(deny),
            }),
            rules,
        }),
        network: Some(network),
        ..Default::default()
    }
}

fn network_grant_rule(value: &str) -> Result<crate::NetworkRuleConfig, String> {
    use std::net::{IpAddr, SocketAddr};

    let (address, port) = if let Ok(address) = value.parse::<IpAddr>() {
        (address, None)
    } else if let Ok(socket) = value.parse::<SocketAddr>() {
        if socket.port() == 0 {
            return Err("network grants require a port between 1 and 65535".into());
        }
        (socket.ip(), Some(socket.port()))
    } else {
        return Err("network grants require a literal IP or IP:port; native MXC cannot enforce hostname grants".into());
    };
    let address = match address {
        IpAddr::V6(address) => address
            .to_ipv4_mapped()
            .map_or(IpAddr::V6(address), IpAddr::V4),
        address => address,
    };
    Ok(crate::NetworkRuleConfig {
        to: Some(vec![crate::NetworkPeerConfig {
            cidr: format!("{address}/{}", if address.is_ipv4() { 32 } else { 128 }),
            except: Vec::new(),
        }]),
        ports: port.map(|port| {
            vec![crate::NetworkPortConfig {
                protocol: Some(crate::NetworkProtocol::Tcp),
                port: Some(port),
                end_port: None,
            }]
        }),
    })
}

#[allow(dead_code)]
fn _assert_permission_fence_shape(_: &crate::PermissionConfig) {}

impl From<&ChannelAuthority> for SessionChannelScope {
    fn from(value: &ChannelAuthority) -> Self {
        value.scope()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_network_grants_are_literal_native_destinations() {
        let grant = ChannelGrant {
            network_hosts: BTreeSet::from(["192.0.2.7".to_owned(), "[2001:db8::7]:443".to_owned()]),
            ..Default::default()
        };
        grant.validate().unwrap();
        let fence = permission_fence(&BTreeSet::new(), &BTreeSet::new(), &grant.network_hosts);
        let network = fence.network.unwrap();
        network.validate().unwrap();
        let rules = network.egress.unwrap().allow.unwrap();
        assert_eq!(rules[0].to.as_ref().unwrap()[0].cidr, "192.0.2.7/32");
        assert!(rules[0].ports.is_none());
        assert_eq!(rules[1].to.as_ref().unwrap()[0].cidr, "2001:db8::7/128");
        let port = &rules[1].ports.as_ref().unwrap()[0];
        assert_eq!(port.protocol, Some(crate::NetworkProtocol::Tcp));
        assert_eq!(port.port, Some(443));
    }

    #[test]
    fn unsupported_channel_network_grants_are_rejected_and_never_authorize() {
        for value in [
            "example.com",
            "example.com:443",
            "https://192.0.2.7",
            "192.0.2.7:0",
        ] {
            let grant = ChannelGrant {
                network_hosts: BTreeSet::from([value.to_owned()]),
                ..Default::default()
            };
            assert!(grant.validate().is_err(), "{value}");
            let fence = permission_fence(&BTreeSet::new(), &BTreeSet::new(), &grant.network_hosts);
            assert_eq!(
                fence.network,
                Some(crate::NetworkPermissionConfig::offline())
            );
        }
    }

    fn policy() -> ChannelAccessPolicy {
        ChannelAccessPolicy {
            administrator_actors: Default::default(),
            identity: ChannelIdentity {
                tenant: "tenant-a".into(),
                account: "bot-a".into(),
            },
            kinds: BTreeSet::from([crate::ConversationKind::Group]),
            session_mode: Default::default(),
            thread_mode: Default::default(),
            trigger: Default::default(),
            members: vec![
                ChannelMember {
                    actor: "owner".into(),
                    role: ChannelRole::Owner,
                    expires_at_ms: None,
                },
                ChannelMember {
                    actor: "admin".into(),
                    role: ChannelRole::Administrator,
                    expires_at_ms: None,
                },
                ChannelMember {
                    actor: "member".into(),
                    role: ChannelRole::Member,
                    expires_at_ms: None,
                },
            ],
            allow_unlisted_chat: false,
            grant: Default::default(),
            per_user_daily_limit: 50,
            allow_automated_reports: false,
            service_grant: Default::default(),
        }
    }
    #[test]
    fn source_administrators_require_local_grants_and_isolated_sessions() {
        let mut p = policy();
        assert!(!p.is_source_administrator("admin", 1));
        p.administrator_actors.insert("admin".into());
        p.administrator_actors.insert("member".into());
        assert!(p.is_source_administrator("admin", 1));
        assert!(!p.is_source_administrator("member", 1));
        assert_eq!(p.session_mode_for("admin", 1), ChannelSessionMode::PerActor);
        assert_eq!(
            p.session_mode_for("member", 1),
            ChannelSessionMode::PerConversation
        );
        p.members
            .iter_mut()
            .find(|m| m.actor == "admin")
            .unwrap()
            .expires_at_ms = Some(10);
        assert!(!p.is_source_administrator("admin", 10));

        let mut p = policy();
        p.administrator_actors.insert("admin".into());
        let revoked = p
            .remote_assignment("owner", "admin", ChannelRole::Member, 1)
            .unwrap();
        let promoted = revoked
            .remote_assignment("owner", "admin", ChannelRole::Administrator, 1)
            .unwrap();
        assert!(!promoted.is_source_administrator("admin", 1));
    }

    #[test]
    fn source_authority_allows_catalog_and_mcp_but_expires_and_defaults_to_restricted() {
        let scope = SessionChannelScope {
            binding_id: "binding".into(),
            identity: policy().identity.account(),
            resource: "group".into(),
            thread: None,
            kind: crate::ConversationKind::Group,
            memory_workspace_root: PathBuf::from("/private/admin"),
            private_paths: BTreeSet::from([PathBuf::from("/private/admin")]),
        };
        let mut authority = ChannelAuthority::for_speaker(
            &scope,
            1,
            "admin",
            ChannelRole::Administrator,
            ChannelGrant::default(),
            ChannelSessionMode::PerActor,
            100,
        );
        assert!(!authority.allows_tool("agena.fs.read", 1));
        assert!(!authority.allows_mcp_tool("server", "tool", 1));
        authority.source_admin = true;
        assert!(authority.allows_tool("agena.fs.read", 1));
        assert!(authority.allows_mcp_tool("server", "tool", 1));
        assert!(authority.allows_private_memory());
        assert!(authority.permission_fence().is_empty());
        assert!(!authority.allows_tool("agena.fs.read", 100));
        assert!(!authority.allows_mcp_tool("server", "tool", 100));
        authority.revoked = true;
        assert!(!authority.allows_tool("agena.fs.read", 1));
        let mut legacy = serde_json::to_value(&authority).unwrap();
        legacy.as_object_mut().unwrap().remove("source_admin");
        let legacy: ChannelAuthority = serde_json::from_value(legacy).unwrap();
        assert!(!legacy.source_admin);
        let mut legacy = serde_json::to_value(policy()).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("administrator_actors");
        let legacy: ChannelAccessPolicy = serde_json::from_value(legacy).unwrap();
        assert!(legacy.administrator_actors.is_empty());
    }

    #[test]
    fn admins_cannot_promote_self_or_peer_or_grant_owner() {
        let p = policy();
        assert!(p.validate(1).is_ok());
        assert!(
            p.remote_assignment("admin", "admin", ChannelRole::Owner, 1)
                .is_err()
        );
        assert!(
            p.remote_assignment("admin", "owner", ChannelRole::Blocked, 1)
                .is_err()
        );
        assert!(
            p.remote_assignment("admin", "member", ChannelRole::Administrator, 1)
                .is_err()
        );
        assert!(
            p.remote_assignment("member", "stranger", ChannelRole::Member, 1)
                .is_err()
        );
        assert!(
            p.remote_assignment("admin", "member", ChannelRole::Operator, 1)
                .is_ok()
        );
    }
    #[test]
    fn deny_beats_public_membership_and_unlisted_chat_never_adds_capability() {
        let mut p = policy();
        p.allow_unlisted_chat = true;
        p.grant = ChannelGrant {
            private_memory: true,
            ..Default::default()
        };
        // Unlisted speakers are admitted, but the binding grant is what the
        // session actually receives; admission alone never widens a grant.
        assert!(p.member("unlisted", 1).is_ok());
        p.members.push(ChannelMember {
            actor: "blocked".into(),
            role: ChannelRole::Blocked,
            expires_at_ms: None,
        });
        assert!(p.member("blocked", 1).is_err());
    }
    #[test]
    fn one_grant_per_binding_keeps_shared_rooms_safe() {
        // Roles no longer carry capabilities, so two speakers in one group
        // cannot hold different tools. `validate` accepts a privileged grant
        // because every admitted member shares it.
        let mut p = policy();
        p.grant = ChannelGrant {
            tools: BTreeSet::from(["agena.agent.spawn".into()]),
            ..Default::default()
        };
        assert!(p.validate(1).is_ok());
        p.session_mode = ChannelSessionMode::PerActor;
        assert!(p.validate(1).is_ok());
    }
    #[test]
    fn native_subagents_need_exact_tools_and_no_implicit_background_grant() {
        let grant = ChannelGrant {
            tools: BTreeSet::from(["agena.agent.spawn".into(), "agena.agent.cancel".into()]),
            ..Default::default()
        };
        assert!(grant.validate().is_ok());
        assert_eq!(grant.allowed_tools(), grant.tools);
        assert!(ChannelGrant::default().allowed_tools().is_empty());
        assert!(
            serde_json::from_value::<ChannelGrant>(serde_json::json!({"background_work":true}))
                .is_err()
        );
    }
    #[test]
    fn bot_session_management_can_be_explicitly_granted_to_shared_channels() {
        let mut p = policy();
        assert!(!p.grant.allowed_tools().contains("agena.bot.sessions"));
        p.grant.tools.insert("agena.bot.sessions".into());
        assert!(p.validate(1).is_ok());
        assert!(p.grant.allowed_tools().contains("agena.bot.sessions"));
        p.session_mode = ChannelSessionMode::PerActor;
        assert!(p.validate(1).is_ok());
        p.grant.tools.insert("agena.bot.connections".into());
        assert!(p.validate(1).is_err());
    }

    #[test]
    fn role_labels_do_not_grant_machine_permissions() {
        let p = policy();
        for actor in ["owner", "admin", "member"] {
            assert!(p.member(actor, 1).is_ok());
        }
        assert!(!p.grant.has_effects());
        let grant = ChannelGrant {
            tools: BTreeSet::from(["agena.bot.connections".into()]),
            ..Default::default()
        };
        assert!(grant.validate().is_err());
    }
}

#[cfg(test)]
mod mcp_grant_tests {
    use super::*;
    #[test]
    fn gateway_does_not_grant_unlisted_mcp_tools_or_connection_management() {
        for tool in [
            "agena.mcp.tools.call",
            "agena.mcp.connections.create",
            "agena.mcp.connections.update",
            "agena.mcp.connections.list",
            "agena.mcp.connections.reconnect",
        ] {
            assert!(
                ChannelGrant {
                    tools: BTreeSet::from([tool.into()]),
                    ..Default::default()
                }
                .validate()
                .is_err()
            );
        }
        let grant = ChannelGrant {
            mcp_tools: BTreeMap::from([("docs".into(), BTreeSet::from(["search".into()]))]),
            ..Default::default()
        };
        assert!(grant.validate().is_ok());
        assert!(grant.has_effects());
        assert!(grant.allowed_tools().contains("agena.mcp.tools.call"));
        assert!(grant.allows_mcp_tool("docs", "search"));
        assert!(!grant.allows_mcp_tool("docs", "delete"));
        assert!(!grant.allows_mcp_tool("other", "search"));
    }
}
