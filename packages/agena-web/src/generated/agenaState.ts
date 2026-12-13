// AUTO-GENERATED FILE - DO NOT EDIT.
//
// TypeScript mirror of Agena's backend state types. Regenerate with:
//
// cargo run -p agena-web-types > packages/agena-web/src/generated/agenaState.ts
//
// Source of truth: crates/agena-domain, crates/agena-api, crates/agena-notification.
// Regenerate this file whenever the backend state definitions change. Literal arrays carry the order of the Rust JSON schema.

/** JSON payload carried opaquely through the wire contract. */
export type JsonValue = unknown

/** The single derived processing state of a session. */
export const SESSION_STATE_KINDS = ['creating', 'ready', 'running', 'awaiting_interaction', 'failed'] as const
export type SessionStateKind = (typeof SESSION_STATE_KINDS)[number]

/** Kinds whose session is executing model work. */
export const SESSION_STATE_BUSY_KINDS = ['running'] as const

/** Kinds that always need user attention. */
export const SESSION_STATE_ATTENTION_KINDS = ['awaiting_interaction', 'failed'] as const

/** Kinds whose session terminally failed. */
export const SESSION_STATE_FAILED_KINDS = ['failed'] as const

/** Visibility/readiness status of a persisted session. */
export const SESSION_LIFECYCLE_STATES = ['creating', 'ready', 'failed'] as const
export type SessionLifecycleState = (typeof SESSION_LIFECYCLE_STATES)[number]

/** Persistent state of a session's execution workflow. */
export const WORKFLOW_STATES = ['quiescent', 'tool_pending', 'awaiting_interaction'] as const
export type WorkflowState = (typeof WORKFLOW_STATES)[number]

/** Active phase of a session execution. */
export const EXECUTION_PHASES = ['starting', 'preparing_model', 'streaming_model', 'executing_tools', 'awaiting_interaction', 'cancelling'] as const
export type ExecutionPhase = (typeof EXECUTION_PHASES)[number]

/** Lifecycle status of an agent. */
export const AGENT_STATUSES = ['created', 'running', 'completed', 'failed', 'cancelled', 'timed_out', 'interrupted'] as const
export type AgentStatus = (typeof AGENT_STATUSES)[number]

/** Statuses where an agent can no longer progress. */
export const AGENT_TERMINAL_STATUSES = ['completed', 'failed', 'cancelled', 'timed_out', 'interrupted'] as const

/** Domain meaning of a session's immutable parent edge. */
export const SESSION_RELATION_KINDS = ['root', 'child', 'fork', 'rewind', 'subagent'] as const
export type SessionRelationKind = (typeof SESSION_RELATION_KINDS)[number]

/** Execution state of a message, operation part, or interactive request. */
export const EXECUTION_STATUSES = ['pending', 'in_progress', 'completed', 'failed', 'cancelled', 'policy_denied', 'user_declined', 'capability_unavailable', 'tool_unavailable'] as const
export type ExecutionStatus = (typeof EXECUTION_STATUSES)[number]

/** Statuses where an operation part is still in flight. */
export const PART_EXECUTION_ACTIVE_STATUSES = ['pending', 'in_progress'] as const

/** Statuses where an operation part reached a terminal outcome. */
export const PART_EXECUTION_TERMINAL_STATUSES = ['completed', 'failed', 'cancelled', 'policy_denied', 'user_declined', 'capability_unavailable', 'tool_unavailable'] as const

/** Severity of a notification. */
export const NOTIFICATION_SEVERITIES = ['info', 'success', 'warning', 'error'] as const
export type NotificationSeverity = (typeof NOTIFICATION_SEVERITIES)[number]

/** Source of a notification. */
export const NOTIFICATION_SOURCES = ['runtime', 'app', 'plugin', 'background', 'frontend'] as const
export type NotificationSource = (typeof NOTIFICATION_SOURCES)[number]

/** Surface a notification is rendered on. */
export const NOTIFICATION_SURFACES = ['banner', 'toast', 'composer_chip', 'composer_footer', 'status_line', 'terminal_title', 'terminal_progress', 'terminal_bell', 'history_search', 'permission_dialog', 'input_prompt', 'settings', 'plan_panel', 'log'] as const
export type NotificationSurface = (typeof NOTIFICATION_SURFACES)[number]

/** Control action of a notification. */
export const NOTIFICATION_CONTROLS = ['dismiss', 'copy', 'pin'] as const
export type NotificationControl = (typeof NOTIFICATION_CONTROLS)[number]

/** State carried by a status notification. */
export const NOTIFICATION_STATES = ['idle', 'running', 'awaiting', 'blocked', 'finished', 'failed', 'cancelled'] as const
export type NotificationState = (typeof NOTIFICATION_STATES)[number]

/** State carried by a run notification. */
export const RUN_NOTIFICATION_STATES = ['queued', 'running', 'paused', 'awaiting_input', 'blocked', 'finished', 'failed', 'cancelled'] as const
export type RunNotificationState = (typeof RUN_NOTIFICATION_STATES)[number]

/** An active execution inside a session. */
export type ActiveExecutionResource = {
  execution_id: string
  phase: ExecutionPhase
}

export type AdapterDescription = {
  kind: AdapterKind
  channel_context_version?: number | null
  config_schema: JsonValue
  description: string
  idempotent_send: boolean
  minimum_poll_seconds: number
  title: string
}

export type AdapterKind = 'channel' | 'event_source'

export type AssistantMemory = {
  body: string
  description: string
  metadata: MemoryMetadata
  name: string
  sha256: string
  truncated: boolean
}

export type AssistantPatch = {
  cooldown_seconds?: number | null
  daily_limit?: number | null
  memory_enabled?: boolean | null
  proactive_enabled?: boolean | null
  quiet_enabled?: boolean | null
  quiet_end_minute?: number | null
  quiet_start_minute?: number | null
  timezone?: string | null
}

export type AssistantPreferences = {
  cooldown_seconds: number
  daily_limit: number
  memory_enabled: boolean
  proactive_enabled: boolean
  quiet_enabled: boolean
  quiet_end_minute: number
  quiet_start_minute: number
  timezone: string
}

export type AssistantProfile = {
  preferences: AssistantPreferences
  revision: number
  updated_at_ms: number
  workspace_id?: number | null
}

/** The verified identity of a message's sender, and the authority it implies. */
export type AuthorKind = {
  kind: 'instance_operator'
} | {
  kind: 'channel_member'
  role: ChannelRole
} | {
  kind: 'system'
  source: SystemAuthorKind
}

export type BindingState = 'disabled' | 'enabled' | 'paused' | 'expired' | 'faulted'

export type BotPromptSelection = {
  ids: string[]
  publish_to_channels?: boolean
}

export type ChannelAccessAudit = {
  actor: string
  after: ChannelAccessPolicy
  at_ms: number
  before?: ChannelAccessPolicy
  binding_id: string
  epoch: number
  request_key: string
  revision: number
}

/** Host-owned access policy governing one external chat channel binding. */
export type ChannelAccessPolicy = {
  administrator_actors?: string[]
  allow_automated_reports?: boolean
  allow_unlisted_chat?: boolean
  grant?: ChannelGrant
  identity: ChannelIdentity
  kinds?: ConversationKind[]
  members: ChannelMember[]
  per_user_daily_limit?: number
  service_grant?: ChannelGrant
  session_mode?: ChannelSessionMode
  thread_mode?: ChannelThreadMode
  trigger?: ChannelTrigger
}

/** The authority of one message's speaker, valid for that execution only. Workers, agents and forks inherit the authority of the execution that spawned them, never the authority of another speaker in the same room. */
export type ChannelAuthority = {
  kind: ConversationKind
  actor: string
  binding_id: string
  epoch: number
  expires_at_ms: number
  grant: ChannelGrant
  group_ids?: string[]
  identity: ChannelIdentity
  memory_workspace_root: string
  permission_complete?: boolean
  permission_overlay?: JsonValue
  platform?: string
  private_paths: string[]
  profile_fingerprint?: string
  profile_ids?: string[]
  resource: string
  revoked?: boolean
  role: ChannelRole
  session_mode: ChannelSessionMode
  source_admin?: boolean
  source_workspace_root?: string | null
  thread?: string | null
}

/** Verified ingress metadata attached to an incoming external chat message. */
export type ChannelEnvelope = {
  kind: ConversationKind
  actor_verified: boolean
  addressed_to_bot: boolean
  identity: ChannelIdentity
  is_member: boolean
  verified_at_ms: number
}

/** Capability grant scoped to a channel binding or automated service session. */
export type ChannelGrant = {
  mcp_tools?: Record<string, string[]>
  network_hosts?: string[]
  private_memory?: boolean
  source_workspace?: boolean
  tools?: string[]
}

/** The chat transport identity: tenant plus account. No room shape here. */
export type ChannelIdentity = {
  account: string
  tenant: string
}

/** Explicit local role assignment for one external chat actor. */
export type ChannelMember = {
  actor: string
  expires_at_ms?: number | null
  role: ChannelRole
}

export type ChannelOutputRoute = {
  kind?: ConversationKind
  actor: string
  epoch: number
  identity: ChannelIdentity
  resource: string
  session_id?: number | null
  thread?: string | null
}

export type ChannelParticipant = {
  actor: string
  display_name?: string | null
  first_seen_at_ms: number
  last_seen_at_ms: number
}

/** Host-assigned membership role for an external chat participant. */
export type ChannelRole = 'blocked' | 'member' | 'operator' | 'administrator' | 'owner'

/** How one conversation's sessions are partitioned. `PerConversation` is the default: a group is one session shared by all of its members, a direct chat is one session per participant, and a channel is one session per channel. Context is never merged across conversations or across platform accounts. `PerActor` additionally splits a single conversation by speaker. It is an explicit opt-in for rooms whose members must not share a transcript. */
export type ChannelSessionMode = 'per_conversation' | 'per_actor'

export type ChannelSessionRecord = {
  authority: ChannelAuthority
  binding_id: string
  created_at_ms: number
  scope_key: string
  session_id: number
}

/** How threaded messages in a multi-party room map onto sessions. */
export type ChannelThreadMode = 'exact' | 'per_thread'

/** Condition controlling when the bot responds to incoming channel messages. */
export type ChannelTrigger = 'direct_or_mention' | 'every_message'

/** A chat platform supplied by an installed adapter plugin. One binding owns a whole platform account: every group, private chat and channel that account can see. `id` is the adapter's canonical platform id (for example `telegram`), and `account` distinguishes multiple accounts of the same platform. */
export type ChatPlatform = {
  account: string
  id: string
}

export type ConversationCounts = {
  broadcast: number
  direct: number
  group: number
}

/** One externally visible conversation and the session it maps to. A room can be observed before any of its messages create a session. Its session fields stay `None` until a session exists. */
export type ConversationEntry = {
  kind: ConversationKind
  actor?: string | null
  created_at_ms?: number | null
  resource: string
  role?: ChannelRole
  room_title?: string | null
  session_id?: number | null
  thread?: string | null
  title?: string | null
}

/** The shape of the conversation a message was sent in. This is a property of the message, not of the binding: one platform account serves direct chats, multi-party rooms and broadcast channels at the same time. Three mutually exclusive values cover every adapter surveyed: - `Direct` — a one-to-one conversation (Telegram private, WeCom single, Weixin p2p, QQ c2c, DingTalk type 1, WhatsApp/Signal/iMessage/mail DM). - `Group` — a named, multi-party, interactive room. Group DMs (Slack MPIM, Discord group DM, QQ temporary C2C from a group) and interactive channels (Slack channel, Discord guild text, Feishu group) belong here because the assistant behaves identically: shared transcript, mention-gated trigger, several readers. - `Broadcast` — a one-to-many surface where posting is restricted to owners/admins (Telegram channel, WhatsApp newsletter, Discord announcement). The assistant may be unable to reply at all. Visibility (public vs private) is deliberately *not* a kind: only Slack and Discord private threads expose it, and no policy branches on it. Threads are a separate axis carried by the message's `thread` field, never folded into this enum. */
export type ConversationKind = 'direct' | 'group' | 'broadcast'

export type ExternalEvent = {
  actor: string
  actor_display_name?: string | null
  bot?: boolean
  channel?: ChannelEnvelope
  data?: JsonValue
  event_type: string
  id: string
  occurred_at_ms: number
  resource: string
  text: string
  thread?: string | null
}

/** Single semantic block inside an `InlineDocument`. */
export type InlineBlock = {
  id: string
  program: UiProgram
  type: 'panel'
} | {
  id: string
  text: string
  type: 'paragraph'
} | {
  id: string
  text: string
  title?: string
  tone?: InlineTone
  type: 'callout'
} | {
  id: string
  items: InlineStep[]
  title?: string
  type: 'steps'
} | {
  columns: string[]
  id: string
  rows: InlineComparisonRow[]
  title?: string
  type: 'comparison'
} | {
  id: string
  items: InlineMetric[]
  title?: string
  type: 'metrics'
} | {
  columns: string[]
  id: string
  rows: string[][]
  title?: string
  type: 'table'
} | {
  id: string
  text: string
  title: string
  type: 'details'
} | {
  chart_type: InlineChartType
  id: string
  labels: string[]
  series: InlineSeries[]
  title: string
  type: 'chart'
  x_label?: string
  y_label?: string
}

/** Supported visualization types for an `InlineBlock::Chart`. */
export type InlineChartType = 'line' | 'bar' | 'area' | 'pie'

/** One labeled row inside an `InlineBlock::Comparison`. */
export type InlineComparisonRow = {
  label: string
  values: string[]
}

/** Icon identifier displayed alongside an `InlineStep`. */
export type InlineIcon = 'number' | 'shield' | 'layers' | 'sparkles' | 'link' | 'check' | 'search' | 'code'

/** Single key/value metric card inside an `InlineBlock::Metrics`. */
export type InlineMetric = {
  detail?: string
  label: string
  value: string
}

/** Named numeric data series inside an `InlineBlock::Chart`. */
export type InlineSeries = {
  name: string
  values: (number | null)[]
}

/** One step entry inside an `InlineBlock::Steps`. */
export type InlineStep = {
  icon?: InlineIcon
  label?: string
  text: string
  title: string
}

/** Visual tone of an `InlineBlock::Callout`. */
export type InlineTone = 'note' | 'tip' | 'warning'

export type IntegrationBinding = {
  activated_at_ms?: number | null
  admitted: number
  channel_session_id?: number | null
  created_at_ms: number
  cursor: JsonValue
  day: string
  day_admitted: number
  epoch: number
  id: string
  last_error?: string | null
  next_poll_ms: number
  owner_bot_id?: JsonValue
  permission_fingerprint?: string
  poll_failures: number
  provider_fingerprint: string
  request_key: string
  revision: number
  source_session_id: number
  spec: IntegrationSpec
  state: BindingState
  updated_at_ms: number
  workspace_id?: number | null
}

export type IntegrationControlAction = 'enable' | 'pause' | 'poll_now' | 'review'

export type IntegrationDelivery = {
  attempts: number
  binding_id: string
  created_at_ms: number
  error?: string | null
  id: string
  next_attempt_ms: number
  remote_id?: string | null
  route?: ChannelOutputRoute
  state: string
  text: string
}

export type IntegrationEvent = {
  binding_id: string
  epoch: number
  event: ExternalEvent
  execution_generation?: number | null
  execution_id?: string | null
  note?: string | null
  received_at_ms: number
  session_id?: number | null
  state: string
}

export type IntegrationMode = 'channel' | 'notify' | 'session'

export type IntegrationProvider = {
  adapter: AdapterDescription
  fingerprint: string
  plugin_id: string
}

export type IntegrationSpec = {
  actors?: string[]
  channel_policy?: ChannelAccessPolicy
  config: JsonValue
  daily_limit: number
  event_types: string[]
  expires_at_ms: number
  instruction: string
  max_execution_seconds: number
  mode: IntegrationMode
  poll_seconds: number
  provider: string
  resource: string
  thread?: string | null
  title: string
  total_limit: number
  use_source_permissions?: boolean
}

/** A local, authenticated Agena surface. Reaching one requires the instance token, so every author arriving through one is an instance operator. */
export type LocalSurface = 'web' | 'tui' | 'cli' | 'api'

/** Semantic category of a persisted Markdown memory note. */
export type MemoryKind = 'fact' | 'preference' | 'episode' | 'procedure' | 'task'

/** Host-owned frontmatter metadata tracked for a Markdown memory note. */
export type MemoryMetadata = {
  kind: MemoryKind
  created_at_ms: number
  id: string
  importance: number
  origin: MemoryOrigin
  provenance_verified: boolean
  revision: number
  scope: MemoryScope
  source?: MemorySource
  source_suppressed: boolean
  status: MemoryStatus
  superseded_by?: string | null
  supersedes?: string[]
  updated_at_ms: number
}

/** Who last changed these bytes; only intact Derived records may be auto-updated. */
export type MemoryOrigin = 'external' | 'explicit' | 'derived'

/** Scope remains inside its owning project or instance storage boundary. */
export type MemoryScope = {
  kind: 'workspace'
} | {
  kind: 'global'
} | {
  kind: 'session'
  instance_id: string
  session_id: number
}

/** Supplied by the runtime from its authenticated callback/event context. */
export type MemorySource = {
  call_id?: string | null
  entry_id?: number | null
  instance_id: string
  session_id: number
  task_id?: string | null
}

/** Lifecycle status of a memory note. */
export type MemoryStatus = 'active' | 'archived' | 'superseded'

/** Where a message came from: a local surface, or an installed chat platform. */
export type Platform = {
  surface: LocalSurface
  transport: 'local'
} | {
  platform: ChatPlatform
  transport: 'chat'
}

export type PlatformAccount = {
  account: string
  binding_id: string
  conversations: ConversationEntry[]
  last_error?: string | null
  selector: string
  state: BindingState
  tenant: string
}

export type PlatformEntry = {
  accounts: PlatformAccount[]
  conversation_count: number
  conversation_counts: ConversationCounts
  platform: string
  title?: string | null
}

export type Reminder = {
  created_at_ms: number
  delivered: number
  delivery_text?: string | null
  id: string
  last_error?: string | null
  next_due_ms: number
  occurrence: number
  origin_message_id: number
  request_key: string
  reserved_at_ms?: number
  reserved_day?: string | null
  retry_at_ms: number
  revision: number
  source_session_id: number
  spec: ReminderSpec
  state: ReminderState
  updated_at_ms: number
  workspace_id?: number | null
}

export type ReminderControlAction = 'pause' | 'resume' | 'cancel'

export type ReminderKind = 'reminder' | 'check_in'

export type ReminderSpec = {
  kind?: ReminderKind
  after_seconds?: number | null
  at?: string | null
  occurrences?: number
  repeat_seconds?: number | null
  text: string
}

export type ReminderState = 'active' | 'paused' | 'delivering' | 'completed' | 'cancelled'

/** A system-produced author. These never carry external authority. */
export type SystemAuthorKind = 'automation_report' | 'shared_chat' | 'subagent' | 'integration' | 'bot'

/** Declarative state mutation or clipboard copy step triggered by a button action. */
export type UiAction = {
  key: string
  type: 'set'
  value: JsonValue
} | {
  key: string
  type: 'toggle'
} | {
  type: 'reset'
} | {
  text: JsonValue
  type: 'copy'
}

/** Component kind of a `UiNode`. */
export type UiKind = 'stack' | 'row' | 'grid' | 'card' | 'text' | 'heading' | 'metric' | 'badge' | 'divider' | 'tabs' | 'select' | 'checkbox' | 'switch' | 'slider' | 'number' | 'input' | 'button' | 'progress' | 'chart' | 'table' | 'tasks' | 'timeline' | 'callout' | 'details'

/** One node in a `UiProgram` tree. */
export type UiNode = {
  kind: UiKind
  action?: string | null
  bind?: string | null
  children?: string[]
  id: string
  props?: Record<string, JsonValue>
  visible?: JsonValue
}

/** Selectable option for choice-based UI state fields. */
export type UiOption = {
  label: string
  value: string
}

/** Declarative, data-only UI program with local state, computed expressions, and actions. */
export type UiProgram = {
  actions?: Record<string, UiAction[]>
  computed?: Record<string, JsonValue>
  data?: Record<string, JsonValue>
  nodes: UiNode[]
  root: string
  state?: Record<string, UiStateField>
}

/** Schema and bounds for one local state variable in a `UiProgram`. */
export type UiStateField = {
  kind: UiStateKind
  initial: JsonValue
  max?: number | null
  max_length?: number
  min?: number | null
  options?: UiOption[]
  step?: number | null
}

/** Value type of a declared `UiStateField`. */
export type UiStateKind = 'boolean' | 'number' | 'text' | 'choice' | 'selection'

/** The sender of one message. `display_name` is presentation only and must never be consulted for authorization: a user can rename themselves on most platforms. */
export type MessageAuthor = {
  kind: AuthorKind
  channel_authority?: ChannelAuthority
  display_name?: string | null
  group_ids?: string[]
  id: string
}

/** Where a message physically arrived: platform, exact external conversation, and optional thread. `conversation` is the adapter's own stable identifier for the room. Together with the binding it selects exactly one session, so a group, a private chat and a channel never share a transcript. */
export type MessageOrigin = {
  kind: ConversationKind
  conversation: string
  platform: Platform
  thread?: string | null
}

export type BotSession = {
  bot_id: string
  name: string
  session_id: number
}

export type BotPersona = {
  instructions: string
  prompts?: BotPromptSelection
}

export type BotProfile = {
  agent_profile?: string | null
  archived: boolean
  avatar?: string | null
  created_at_ms: number
  id: string
  local_session_id?: number | null
  name: string
  persona: BotPersona
  revision: number
  updated_at_ms: number
}

export type BotList = {
  default_bot_id?: string | null
  items: BotProfile[]
}

export type BotCreate = {
  agent_profile?: string | null
  avatar?: string | null
  name: string
  persona?: BotPersona
  request_key: string
}

export type BotUpdate = {
  agent_profile?: string | null
  avatar?: string | null
  expected_revision: number
  name: string
  persona: BotPersona
  request_key: string
}

export type BotArchive = {
  expected_revision: number
  request_key: string
}

export type ChannelPolicyUpdate = {
  expected_revision: number
  policy: ChannelAccessPolicy
  request_key: string
}

export type IntegrationsSnapshot = {
  bindings: IntegrationBinding[]
  providers: IntegrationProvider[]
  source_session_id: number
  workspace_id?: number | null
}

export type IntegrationDetail = {
  access_audit: ChannelAccessAudit[]
  binding: IntegrationBinding
  channel_sessions: ChannelSessionRecord[]
  deliveries: IntegrationDelivery[]
  events: IntegrationEvent[]
}

/** Read-only inventory of every chat platform this instance serves. The shape mirrors how an operator thinks about the deployment: a platform (one adapter account), the conversations seen through it, and the sessions those conversations map to. Nothing here triggers work or sends a message. */
export type PlatformInventory = {
  platforms: PlatformEntry[]
}

export type ChannelParticipantPage = {
  next_after?: string | null
  participants: ChannelParticipant[]
}

export type CreateIntegration = {
  request_key: string
  spec: IntegrationSpec
}

export type IntegrationControl = {
  action: IntegrationControlAction
  expected_revision: number
  not_before_ms?: number | null
}

export type AssistantSnapshot = {
  memories: AssistantMemory[]
  memories_truncated: boolean
  now_ms: number
  profile: AssistantProfile
  reminders: Reminder[]
  source_session_id: number
}

export type AssistantUpdate = {
  expected_revision: number
  patch: AssistantPatch
  request_key: string
}

export type AssistantMemoryUpdate = {
  kind?: MemoryKind
  body?: string | null
  description?: string | null
  expected_sha256?: string | null
  name: string
}

export type ReminderControl = {
  action: ReminderControlAction
  expected_revision: number
}

/** Current processing state of a session. This is the single client-facing execution state. Durable session facts are derived from durable parts; the optional live execution and workflow payloads are attached by the application service when it has a full execution snapshot. */
export type SessionState = {
  kind: 'creating'
} | {
  kind: 'ready'
  data: {
    last_failure?: JsonValue
  }
} | {
  kind: 'running'
  data: {
    execution?: ActiveExecutionResource
    requests?: JsonValue[]
    workflow: WorkflowState
  }
} | {
  kind: 'awaiting_interaction'
  data: {
    execution?: ActiveExecutionResource
    requests?: JsonValue[]
    run_id?: number | null
  }
} | {
  kind: 'failed'
  data: {
    failure?: JsonValue
  }
}

/** Bounded, immutable semantic UI document embedded in an assistant reply. */
export type InlineDocument = {
  blocks: InlineBlock[]
  title?: string
  version: number
}
