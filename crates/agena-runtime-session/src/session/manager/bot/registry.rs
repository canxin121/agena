//! Bot identities in their own table, and ownership projected onto sessions.
//!
//! Each Bot has one pinned local Web/TUI conversation and independently scoped
//! remote conversations. Legacy local roots keep their ownership and history.
//! The kernel owns the atomic local mapping; this module shares its lookup and
//! admission rules across HTTP, HostClient and the native clients.
use super::super::session_prompt::BotPromptLayer;
use super::*;
use crate::session::model::SessionExecutionContext;
use agena_assistant::bot::*;
use agena_domain::SessionOwner;
use agena_plugin_host::sdk::host_api::BotProfileRequest;
use agena_prompt_layers::{
    BOT_INSTRUCTIONS_ID, FragmentId, PromptLayer, PromptScope, ResolvedFragment,
};
use agena_storage::kernel::SessionConfiguration;
use agena_storage::{BotRecord, BotRepositoryError};
use caseless::Caseless;
use uuid::Uuid;

const MAX_BOTS: u64 = 256;
static BOT_AVATAR_WORKERS: agena_async::BlockingPool = agena_async::BlockingPool::new(2);

async fn prepare_avatar(avatar: &str) -> Result<String, AppError> {
    if avatar.len() > MAX_BOT_AVATAR_DATA_URL_BYTES {
        return Err(invalid("Bot avatar data URL must be at most 256 KiB"));
    }
    let avatar = avatar.to_owned();
    BOT_AVATAR_WORKERS
        .run(move || normalize_bot_avatar(&avatar))
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?
        .map_err(|error| invalid(&error.to_string()))
}

fn conflict(message: &'static str) -> AppError {
    AppError::BotConflict(message)
}

fn validate_key(key: &str) -> Result<(), AppError> {
    if key.is_empty() || key.len() > 160 || key.trim() != key || key.chars().any(char::is_control) {
        return Err(invalid(
            "request_key must contain 1..160 non-control bytes without surrounding whitespace",
        ));
    }
    Ok(())
}

/// The uniqueness key for active Bot names: trimmed and case-folded.
pub(super) fn folded_name(name: &str) -> String {
    name.trim().chars().default_case_fold().collect()
}

fn validate_name(name: &str, persona: &BotPersona) -> Result<String, AppError> {
    if name.chars().any(char::is_control) {
        return Err(invalid("Bot names cannot contain control characters"));
    }
    let name = name.trim();
    persona
        .validate(name)
        .map_err(|error| invalid(&error.to_string()))?;
    Ok(name.into())
}

fn repository_error(error: BotRepositoryError) -> AppError {
    match error {
        BotRepositoryError::Invalid(message) => invalid(&message),
        BotRepositoryError::NameTaken => conflict("an active Bot already has this name"),
        BotRepositoryError::Conflict => {
            conflict("stale Bot revision; reload the profile before editing")
        }
        BotRepositoryError::AgentProfileBusy => conflict(
            "finish running and queued Bot conversations before changing its agent profile",
        ),
        BotRepositoryError::NotFound => {
            AppError::BotNotFound("Bot was not found; select an existing Bot or create one".into())
        }
        BotRepositoryError::Capacity => {
            invalid("Bot registry limit is 256; archived histories also count")
        }
        BotRepositoryError::ReplayedInput => {
            conflict("request_key belongs to a different Bot operation payload")
        }
        BotRepositoryError::Backend(message) => AppError::Internal(message),
    }
}

fn profile(record: BotRecord) -> BotProfile {
    BotProfile {
        id: record.id,
        name: record.name,
        agent_profile: record.agent_profile,
        persona: BotPersona {
            instructions: record.instructions,
            prompts: (!record.prompt_ids.is_empty()).then_some(BotPromptSelection {
                ids: record.prompt_ids,
                publish_to_channels: record.publish_prompts,
            }),
        },
        avatar: record.avatar,
        revision: record.revision,
        archived: record.archived,
        local_session_id: None,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
    }
}

fn listed_profile(value: agena_storage::BotWithLocalSession) -> BotProfile {
    let mut value_profile = profile(value.record);
    value_profile.local_session_id = value.local_session_id;
    value_profile
}

fn record(profile: &BotProfile) -> BotRecord {
    let prompts = profile.persona.prompts.clone().unwrap_or_default();
    BotRecord {
        id: profile.id,
        name: profile.name.clone(),
        name_folded: folded_name(&profile.name),
        instructions: profile.persona.instructions.clone(),
        agent_profile: profile.agent_profile.clone(),
        prompt_ids: prompts.ids,
        publish_prompts: prompts.publish_to_channels,
        avatar: profile.avatar.clone(),
        revision: profile.revision,
        archived: profile.archived,
        created_at_ms: profile.created_at_ms,
        updated_at_ms: profile.updated_at_ms,
    }
}

fn is_main_bot_conversation(
    configuration: &SessionConfiguration,
    owner: &SessionOwner,
    profile: &BotProfile,
    source: i64,
) -> bool {
    !configuration.relation_kind.is_subagent()
        && configuration.conversation.is_none()
        && (!owner.surface.is_local() || profile.local_session_id == Some(source))
}

fn prompt_layer(ids: &[String]) -> Result<PromptLayer, AppError> {
    let order = ids
        .iter()
        .map(|id| FragmentId::parse(id))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| invalid(&error.to_string()))?;
    let layer = PromptLayer {
        order,
        ..Default::default()
    };
    layer
        .validate()
        .map_err(|error| invalid(&error.to_string()))?;
    Ok(layer)
}

impl SessionManager {
    fn bots(&self) -> &dyn agena_storage::BotRepository {
        self.kernel_runtime.bots.as_ref()
    }

    pub(in crate::session::manager) async fn inherited_bot_profile(
        &self,
        configuration: &SessionConfiguration,
    ) -> Result<Option<String>, AppError> {
        let Some(owner) = configuration.owner.as_ref().filter(|_| {
            configuration.profile.is_none() && !configuration.relation_kind.is_subagent()
        }) else {
            return Ok(None);
        };
        self.bots()
            .agent_profile(owner.bot)
            .await
            .map_err(repository_error)
    }

    fn validate_bot_agent_profile(&self, profile: &str) -> Result<Option<String>, AppError> {
        let name = profile.trim();
        if name.is_empty() {
            return Ok(None);
        }
        self.global_state
            .load()
            .config
            .validate_session_profile(Some(name), agena_domain::SessionRelationKind::Root)
            .map_err(AppError::Config)?;
        Ok(Some(name.to_owned()))
    }

    fn validate_bot_prompt_selection(
        &self,
        selection: Option<&BotPromptSelection>,
    ) -> Result<(), AppError> {
        let Some(selection) = selection.filter(|selection| !selection.ids.is_empty()) else {
            return Ok(());
        };
        let state = self.global_state.load();
        let prompts = &state.config.prompts;
        let library = prompts
            .library(PromptScope::Global)
            .map_err(|error| invalid(&error.to_string()))?;
        for id in prompt_layer(&selection.ids)?.order {
            if id.as_str() == BOT_INSTRUCTIONS_ID || crate::identity::is_builtin_prompt(&id) {
                continue;
            }
            if !library.contains_key(&id) && !prompts.global.inline.iter().any(|part| part.id == id)
            {
                return Err(invalid(&format!(
                    "Bot prompt `{id}` is missing from the global prompt library"
                )));
            }
        }
        Ok(())
    }

    pub(in crate::session::manager) async fn bot_prompt_layer(
        &self,
        context: &SessionExecutionContext,
    ) -> Result<Option<BotPromptLayer>, AppError> {
        let Some(owner) = context
            .owner
            .as_ref()
            .filter(|_| !context.relation_kind.is_subagent())
        else {
            return Ok(None);
        };
        let record = self.bots().get(owner.bot).await.map_err(repository_error)?;
        let mut layer = if owner.surface.is_local() || record.publish_prompts {
            prompt_layer(&record.prompt_ids)?
        } else {
            PromptLayer::default()
        };
        let instructions = if !record.archived
            && !record.instructions.trim().is_empty()
            && context.conversation.is_none()
            && (!owner.surface.is_local()
                || (context.scope_session_id.is_some()
                    && self.default_bot_conversation(owner.bot).await? == context.scope_session_id))
        {
            let id = FragmentId::parse(BOT_INSTRUCTIONS_ID)
                .expect("Bot instruction fragment ID is valid");
            if !layer.order.contains(&id) {
                layer.order.push(id.clone());
            }
            Some(ResolvedFragment::new(
                id,
                "Bot instructions",
                PromptScope::Bot,
                record.instructions,
            ))
        } else {
            layer.order.retain(|id| id.as_str() != BOT_INSTRUCTIONS_ID);
            None
        };
        Ok((!layer.order.is_empty()).then_some(BotPromptLayer {
            layer,
            instructions,
        }))
    }

    /// Short instance-wide gate for Bot creation and first-open.
    ///
    /// Serializes Bot identity request receipts. Local conversation uniqueness
    /// is enforced by the kernel transaction and does not depend on this gate.
    fn bot_creation_gate(&self) -> Arc<tokio::sync::Mutex<()>> {
        card_lock(format!(
            "bot-creation:{}",
            self.kernel_runtime.instance_state.path().display()
        ))
    }

    /// Ownership recorded on one conversation, read from its configuration.
    pub(super) async fn session_owner(&self, id: i64) -> Result<Option<SessionOwner>, AppError> {
        Ok(self
            .kernel()
            .reader
            .configuration(session_id(id)?)
            .await
            .map_err(kernel_error)?
            .owner
            .clone())
    }

    /// Resolve/create the canonical local root in one kernel transaction.
    async fn ensure_local_bot_conversation(&self, bot: Uuid, title: &str) -> Result<i64, AppError> {
        let current = self
            .kernel()
            .reader
            .local_bot_session(bot)
            .await
            .map_err(kernel_error)?;
        if let Some(session) = *current {
            self.sync_bot_session_external_agent(session, bot).await;
            return Ok(session.get());
        }
        // Retrying an uncertain commit uses this key; a later open gets a
        // fresh key so deleting the canonical root can create its replacement.
        let command = request_key("bot-conversation", &format!("{bot}:{}", Uuid::new_v4()));
        let created = persist(|| {
            self.kernel()
                .sessions
                .ensure_local_bot_session(command, bot, title.to_owned())
        })
        .await
        .map(|receipt| receipt.value.id)
        .map_err(kernel_error)?;
        self.sync_bot_session_external_agent(created, bot).await;
        Ok(created.get())
    }

    /// Synchronizes an empty, unlinked local Bot session's `external_agent` and
    /// initial ACP options with the Bot's currently bound `agent_profile`.
    async fn sync_bot_session_external_agent(&self, session: SessionId, bot: Uuid) {
        let Ok(snapshot) = self.kernel().reader.control_snapshot(session, 1).await else {
            return;
        };
        if snapshot.configuration.profile.is_some()
            || snapshot.summary.user_message_count > 0
            || snapshot.configuration.native_session_link().is_some()
        {
            return;
        }
        let Ok(bot_profile_name) = self.bots().agent_profile(bot).await else {
            return;
        };
        let global_state = self.global_state.load_full();
        let effective_name = global_state.config.effective_profile_name(
            bot_profile_name.as_deref(),
            snapshot.configuration.relation_kind,
        );
        let Ok(resolved) = global_state
            .config
            .resolve_session_profile(Some(effective_name), snapshot.configuration.relation_kind)
        else {
            return;
        };
        let change = match resolved.runtime {
            agena_domain::AgentRuntimeConfig::Acp { agent, options, .. } => {
                if snapshot.configuration.external_agent.as_ref() == Some(&agent)
                    && (options.is_empty()
                        || !snapshot.configuration.external_agent_selection.is_empty())
                {
                    return;
                }
                SessionConfigurationChange {
                    external_agent: Some(agent),
                    external_agent_selection: (!options.is_empty()
                        && snapshot.configuration.external_agent_selection.is_empty())
                    .then(|| agena_storage::kernel::ExternalAgentSelectionChange {
                        expected: snapshot.configuration.external_agent_selection.clone(),
                        selection: options,
                    }),
                    ..Default::default()
                }
            }
            agena_domain::AgentRuntimeConfig::Native => {
                if snapshot.configuration.external_agent.is_none() {
                    return;
                }
                SessionConfigurationChange {
                    clear_external_agent: true,
                    ..Default::default()
                }
            }
        };
        let _ = self
            .kernel()
            .sessions
            .configure(RequestId::new(), session, change)
            .await;
    }

    /// Read the pinned local root.
    pub(super) async fn default_bot_conversation(
        &self,
        bot: Uuid,
    ) -> Result<Option<i64>, AppError> {
        let local = self
            .kernel()
            .reader
            .local_bot_session(bot)
            .await
            .map_err(kernel_error)?;
        Ok(local.map(SessionId::get))
    }

    async fn profile_with_local_session(
        &self,
        mut profile: BotProfile,
    ) -> Result<BotProfile, AppError> {
        profile.local_session_id = self.default_bot_conversation(profile.id).await?;
        Ok(profile)
    }

    /// Replay a receipt for `key`, or refuse a reused key with new input.
    async fn replay(
        &self,
        key: &str,
        input: &impl Serialize,
    ) -> Result<Option<BotProfile>, AppError> {
        let input = serde_json::to_string(input)?;
        match self
            .bots()
            .receipt(key, &input)
            .await
            .map_err(repository_error)?
        {
            Some(result) => Ok(Some(
                self.profile_with_local_session(profile(
                    serde_json::from_str(&result).map_err(AppError::from)?,
                ))
                .await?,
            )),
            None => Ok(None),
        }
    }

    async fn remember(
        &self,
        key: &str,
        input: &impl Serialize,
        result: &BotProfile,
    ) -> Result<(), AppError> {
        let input = serde_json::to_string(input)?;
        let result = serde_json::to_string(&record(result))?;
        self.bots()
            .save_receipt(key, &input, &result)
            .await
            .map_err(repository_error)
    }

    /// The first active Bot, or `None` when every Bot is archived.
    async fn default_bot(&self) -> Result<Option<BotProfile>, AppError> {
        Ok(self
            .bots()
            .first_active()
            .await
            .map_err(repository_error)?
            .map(listed_profile))
    }

    async fn bot_or_not_found(&self, id: Uuid) -> Result<BotProfile, AppError> {
        let bot = self
            .bots()
            .get(id)
            .await
            .map(profile)
            .map_err(repository_error)?;
        self.profile_with_local_session(bot).await
    }

    /// Archive-state check shared by every write into a Bot conversation.
    /// `None` when `source` belongs to no Bot at all.
    pub(super) async fn bot_owner_of(
        &self,
        source: i64,
    ) -> Result<Option<(BotProfile, SessionOwner)>, AppError> {
        let Some(owner) = self.session_owner(source).await? else {
            return Ok(None);
        };
        let profile = self.bot_or_not_found(owner.bot).await?;
        Ok(Some((profile, owner)))
    }

    /// Lists all persisted bot profiles registered in this instance.
    pub fn list_bot_profiles(
        &self,
        include_archived: bool,
    ) -> futures_util::future::BoxFuture<'_, Result<BotList, AppError>> {
        Box::pin(self.list_bot_profiles_boxed(include_archived))
    }

    async fn list_bot_profiles_boxed(&self, include_archived: bool) -> Result<BotList, AppError> {
        let items: Vec<_> = self
            .bots()
            .list(include_archived)
            .await
            .map_err(repository_error)?
            .into_iter()
            .map(listed_profile)
            .collect();
        let default_bot_id = items.iter().find(|item| !item.archived).map(|item| item.id);
        Ok(BotList {
            items,
            default_bot_id,
        })
    }

    /// Fetches a single bot profile by ID.
    pub fn get_bot_profile(
        &self,
        id: Uuid,
    ) -> futures_util::future::BoxFuture<'_, Result<BotProfile, AppError>> {
        Box::pin(self.get_bot_profile_boxed(id))
    }

    async fn get_bot_profile_boxed(&self, id: Uuid) -> Result<BotProfile, AppError> {
        self.bot_or_not_found(id).await
    }

    /// Resolves the runtime execution context for a bot session.
    pub fn bot_context(
        &self,
        source: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<Value, AppError>> {
        Box::pin(self.bot_context_boxed(source))
    }

    async fn bot_context_boxed(&self, source: i64) -> Result<Value, AppError> {
        let configuration = self
            .kernel()
            .reader
            .configuration(session_id(source)?)
            .await
            .map_err(kernel_error)?;
        let Some(owner) = configuration.owner.as_ref() else {
            return Ok(json!({"enabled":false}));
        };
        let profile = self.bot_or_not_found(owner.bot).await?;
        if profile.archived {
            return Err(invalid("archived Bot history has no active identity"));
        }
        self.verify_channel_session(source).await?;
        let instructions = is_main_bot_conversation(&configuration, owner, &profile, source)
            .then_some(&profile.persona.instructions);
        Ok(json!({
            "enabled": true,
            "session_id": source,
            "role": "instance_operator_bot",
            "bot_id": profile.id,
            "id": profile.id,
            "name": profile.name,
            "revision": profile.revision,
            "instructions": instructions,
        }))
    }

    /// Dispatches a bot-profile lifecycle operation (create, update, archive, or bind).
    pub fn bot_profile_operation(
        &self,
        source: i64,
        call: i64,
        request: BotProfileRequest,
    ) -> futures_util::future::BoxFuture<'_, Result<Value, AppError>> {
        Box::pin(self.bot_profile_operation_boxed(source, call, request))
    }

    async fn bot_profile_operation_boxed(
        &self,
        source: i64,
        call: i64,
        request: BotProfileRequest,
    ) -> Result<Value, AppError> {
        self.live_tool(source, call)?;
        let configuration = self
            .kernel()
            .reader
            .configuration(session_id(source)?)
            .await
            .map_err(kernel_error)?;
        let Some(owner) = configuration.owner.as_ref() else {
            return Err(invalid("Use this tool from an active Bot conversation"));
        };
        let mut profile = self.bot_or_not_found(owner.bot).await?;
        if profile.archived || !is_main_bot_conversation(&configuration, owner, &profile, source) {
            return Err(invalid(
                "Use this tool from the active Bot's main conversation",
            ));
        }
        self.verify_channel_session(source).await?;
        if let BotProfileRequest::Update {
            expected_revision,
            user_quote,
            name,
            instructions,
        } = request
        {
            let message = self
                .require_current_user_quote(source, call, &user_quote)
                .await?;
            if name.is_none() && instructions.is_none() {
                return Err(invalid(
                    "Provide a name or additional system instructions to update",
                ));
            }
            let update = BotUpdate {
                request_key: format!("chat:{source}:{message}:profile"),
                expected_revision,
                agent_profile: None,
                name: name.unwrap_or(profile.name),
                persona: BotPersona {
                    instructions: instructions.unwrap_or(profile.persona.instructions),
                    prompts: None,
                },
                avatar: None,
            };
            profile = self.update_bot_profile(profile.id, update).await?;
        }
        Ok(json!({
            "id": profile.id,
            "name": profile.name,
            "instructions": profile.persona.instructions,
            "revision": profile.revision,
        }))
    }

    /// Creates and persists a new bot profile.
    pub fn create_bot_profile(
        &self,
        create: BotCreate,
    ) -> futures_util::future::BoxFuture<'_, Result<BotProfile, AppError>> {
        Box::pin(self.create_bot_profile_boxed(create))
    }

    async fn create_bot_profile_boxed(&self, create: BotCreate) -> Result<BotProfile, AppError> {
        validate_key(&create.request_key)?;
        let persona = create.persona.clone().unwrap_or_default();
        validate_name(&create.name, &persona)?;
        let key = format!("create:{}", create.request_key);
        // Creation is the one place where "is this request already done?" and
        // "insert it" must be one step: the unique name index makes concurrent
        // identical requests fail as name conflicts unless the loser can see
        // the winner's receipt. The gate covers only this short sequence.
        let _gate = self.bot_creation_gate().lock_owned().await;
        if let Some(profile) = self.replay(&key, &create).await? {
            return Ok(profile);
        }
        self.validate_bot_prompt_selection(persona.prompts.as_ref())?;
        if self.bots().count().await.map_err(repository_error)? >= MAX_BOTS {
            return Err(repository_error(BotRepositoryError::Capacity));
        }
        let name = validate_name(&create.name, &persona)?;
        let avatar = match create.avatar.as_deref() {
            Some(avatar) => Some(prepare_avatar(avatar).await?),
            None => None,
        };
        let now = chrono::Utc::now().timestamp_millis();
        let candidate = BotProfile {
            id: Uuid::new_v4(),
            name,
            persona,
            agent_profile: create
                .agent_profile
                .as_deref()
                .map(|name| self.validate_bot_agent_profile(name))
                .transpose()?
                .flatten(),
            avatar,
            revision: 1,
            archived: false,
            local_session_id: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        let created = self
            .bots()
            .create(&record(&candidate))
            .await
            .map_err(repository_error)?;
        let mut created = profile(created);
        // The Bot's first conversation is an ordinary local root owned by it.
        // Created after the identity row so a crash leaves an identity with no
        // conversation, which `ensure_named_bot_session` repairs on open.
        created.local_session_id = Some(
            self.ensure_local_bot_conversation(created.id, &created.name)
                .await?,
        );
        self.remember(&key, &create, &created).await?;
        Ok(created)
    }

    /// Updates an existing bot profile's configuration and metadata.
    pub fn update_bot_profile(
        &self,
        id: Uuid,
        update: BotUpdate,
    ) -> futures_util::future::BoxFuture<'_, Result<BotProfile, AppError>> {
        Box::pin(self.update_bot_profile_boxed(id, update))
    }

    async fn update_bot_profile_boxed(
        &self,
        id: Uuid,
        update: BotUpdate,
    ) -> Result<BotProfile, AppError> {
        validate_key(&update.request_key)?;
        let key = format!("update:{id}:{}", update.request_key);
        if let Some(profile) = self.replay(&key, &update).await? {
            return Ok(profile);
        }
        let current = self.bot_or_not_found(id).await?;
        if current.archived {
            return Err(conflict("archived Bot history is read-only"));
        }
        if current.revision != update.expected_revision {
            return Err(repository_error(BotRepositoryError::Conflict));
        }
        let name = validate_name(&update.name, &update.persona)?;
        self.validate_bot_prompt_selection(update.persona.prompts.as_ref())?;
        let agent_profile = match update.agent_profile.as_deref() {
            Some(name) => self.validate_bot_agent_profile(name)?,
            None => current.agent_profile.clone(),
        };
        let mut persona = update.persona.clone();
        if persona.prompts.is_none() {
            persona.prompts = current.persona.prompts.clone();
        }
        let avatar = match update.avatar.as_ref() {
            None => current.avatar.clone(),
            Some(None) => None,
            Some(Some(avatar)) => Some(prepare_avatar(avatar).await?),
        };
        let next = BotProfile {
            name,
            persona,
            agent_profile,
            avatar,
            revision: update.expected_revision + 1,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
            ..current
        };
        let updated = self
            .bots()
            .update(&record(&next), update.expected_revision)
            .await
            .map_err(repository_error)?;
        let updated = self.profile_with_local_session(profile(updated)).await?;
        if let Some(local_id) = updated.local_session_id
            && let Ok(local_session) = session_id(local_id)
        {
            self.sync_bot_session_external_agent(local_session, updated.id)
                .await;
        }
        self.remember(&key, &update, &updated).await?;
        Ok(updated)
    }

    /// Archives a bot profile so it no longer accepts new channel runs.
    pub fn archive_bot_profile(
        &self,
        id: Uuid,
        archive: BotArchive,
    ) -> futures_util::future::BoxFuture<'_, Result<BotProfile, AppError>> {
        Box::pin(self.archive_bot_profile_boxed(id, archive))
    }

    async fn archive_bot_profile_boxed(
        &self,
        id: Uuid,
        archive: BotArchive,
    ) -> Result<BotProfile, AppError> {
        validate_key(&archive.request_key)?;
        let key = format!("archive:{id}:{}", archive.request_key);
        if let Some(profile) = self.replay(&key, &archive).await? {
            return Ok(profile);
        }
        let current = self.bot_or_not_found(id).await?;
        if current.archived {
            return Err(conflict("stale or archived Bot; reload the profile"));
        }
        if current.revision != archive.expected_revision {
            return Err(conflict("stale or archived Bot; reload the profile"));
        }
        self.require_bot_idle(id).await?;
        let now = chrono::Utc::now().timestamp_millis();
        let archived = self
            .bots()
            .archive(id, archive.expected_revision, now)
            .await
            .map_err(repository_error)?;
        let archived = self.profile_with_local_session(profile(archived)).await?;
        self.remember(&key, &archive, &archived).await?;
        Ok(archived)
    }

    /// Refuse to archive while any conversation of this Bot still holds work.
    ///
    /// Chat conversations are checked too: a channel transcript that can still
    /// run would otherwise keep writing into an archived Bot.
    async fn require_bot_idle(&self, id: Uuid) -> Result<(), AppError> {
        let mut before = None;
        loop {
            let page = self
                .kernel()
                .reader
                .query_summaries(SummaryQuery {
                    owner_bot_id: Some(id.to_string()),
                    roots_only: false,
                    include_global: true,
                    before,
                    limit: 128,
                    ..Default::default()
                })
                .await
                .map_err(kernel_error)?;
            for summary in &page.sessions {
                if summary
                    .agent_status
                    .is_some_and(|status| !status.is_terminal())
                    || summary.queued_executions > 0
                    || summary.running_executions > 0
                {
                    return Err(conflict(
                        "Bot must be idle with no queued executions or pending native interactions before archiving",
                    ));
                }
                let control = self
                    .kernel()
                    .reader
                    .control_snapshot(summary.id, 1)
                    .await
                    .map_err(kernel_error)?;
                if !control.pending_interactions.interactions.is_empty()
                    || !control.active_executions.executions.is_empty()
                {
                    return Err(conflict(
                        "Bot has a pending native interaction; finish it before archiving",
                    ));
                }
                if !self
                    .kernel()
                    .reader
                    .active_activities(summary.id, None, 1)
                    .await
                    .map_err(kernel_error)?
                    .activities
                    .is_empty()
                {
                    return Err(conflict(
                        "Bot has a native background activity; finish it before archiving",
                    ));
                }
            }
            if !page.has_more {
                break;
            }
            before = page.next;
        }
        Ok(())
    }

    /// Resolve the conversation a client should open for this Bot.
    ///
    /// A deleted canonical root is replaced with a fresh conversation.
    pub fn ensure_named_bot_session(
        &self,
        id: Uuid,
    ) -> futures_util::future::BoxFuture<'_, Result<BotSession, AppError>> {
        Box::pin(self.ensure_named_bot_session_boxed(id))
    }

    async fn ensure_named_bot_session_boxed(&self, id: Uuid) -> Result<BotSession, AppError> {
        let _gate = self.bot_creation_gate().lock_owned().await;
        let bot = self.bot_or_not_found(id).await?;
        if bot.archived {
            return Err(AppError::BotNotFound(
                "Bot is archived; inspect its history or select an active Bot".into(),
            ));
        }
        let session = self.ensure_local_bot_conversation(id, &bot.name).await?;
        Ok(BotSession::new(session, &bot))
    }

    /// Open the oldest active Bot, creating the default Bot when none exists.
    pub fn ensure_default_bot_profile(
        &self,
    ) -> futures_util::future::BoxFuture<'_, Result<BotProfile, AppError>> {
        Box::pin(self.ensure_default_bot_profile_boxed())
    }

    async fn ensure_default_bot_profile_boxed(&self) -> Result<BotProfile, AppError> {
        let _gate = self.bot_creation_gate().lock_owned().await;
        match self.default_bot().await? {
            Some(bot) => Ok(bot),
            None => {
                if self.bots().count().await.map_err(repository_error)? > 0 {
                    return Err(AppError::BotNotFound(
                        "No active Bots; create a named Bot to start a conversation".into(),
                    ));
                }
                self.create_default_bot().await
            }
        }
    }

    async fn create_default_bot(&self) -> Result<BotProfile, AppError> {
        let now = chrono::Utc::now().timestamp_millis();
        let name = "Agena".to_owned();
        let candidate = BotProfile {
            id: Uuid::new_v4(),
            name,
            persona: BotPersona::default(),
            agent_profile: None,
            avatar: None,
            revision: 1,
            archived: false,
            local_session_id: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        // Two clients may race the very first open. The unique active-name
        // index decides the winner; the loser reads back the stored Bot.
        match self.bots().create(&record(&candidate)).await {
            Ok(created) => {
                let mut created = profile(created);
                created.local_session_id = Some(
                    self.ensure_local_bot_conversation(created.id, &created.name)
                        .await?,
                );
                Ok(created)
            }
            Err(BotRepositoryError::NameTaken) => self.default_bot().await?.ok_or_else(|| {
                AppError::BotNotFound(
                    "No active Bots; create a named Bot to start a conversation".into(),
                )
            }),
            Err(error) => Err(repository_error(error)),
        }
    }

    /// Open the one local conversation, creating it when absent. A supplied
    /// title applies only to creation, so retries preserve an existing title.
    pub fn create_bot_conversation_for(
        &self,
        id: Uuid,
        title: Option<String>,
    ) -> futures_util::future::BoxFuture<'_, Result<BotSession, AppError>> {
        Box::pin(self.create_bot_conversation_for_boxed(id, title))
    }

    async fn create_bot_conversation_for_boxed(
        &self,
        id: Uuid,
        title: Option<String>,
    ) -> Result<BotSession, AppError> {
        let _gate = self.bot_creation_gate().lock_owned().await;
        let bot = self.bot_or_not_found(id).await?;
        if bot.archived {
            return Err(AppError::BotNotFound(
                "Bot is archived; select an active Bot to start a conversation".into(),
            ));
        }
        let title = match title {
            Some(title) => {
                let title = title.trim();
                if title.is_empty() || title.chars().count() > 512 {
                    return Err(invalid("conversation title must contain 1..512 characters"));
                }
                title.to_owned()
            }
            None => bot.name.clone(),
        };
        let session = self.ensure_local_bot_conversation(id, &title).await?;
        Ok(BotSession::new(session, &bot))
    }

    /// Ensures the default bot session exists and returns its session ID.
    pub fn ensure_bot_session(&self) -> futures_util::future::BoxFuture<'_, Result<i64, AppError>> {
        Box::pin(self.ensure_bot_session_boxed())
    }

    async fn ensure_bot_session_boxed(&self) -> Result<i64, AppError> {
        let bot = self.ensure_default_bot_profile().await?;
        self.ensure_named_bot_session(bot.id)
            .await
            .map(|session| session.session_id)
    }

    /// The Bot owning a conversation, active or archived.
    pub fn bot_profile_for_session(
        &self,
        source: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<Option<BotProfile>, AppError>> {
        Box::pin(self.bot_profile_for_session_boxed(source))
    }

    async fn bot_profile_for_session_boxed(
        &self,
        source: i64,
    ) -> Result<Option<BotProfile>, AppError> {
        match self.bot_owner_of(source).await? {
            Some((profile, _)) => Ok(Some(profile)),
            None => Ok(None),
        }
    }

    /// Admission check before any transcript or model mutation.
    ///
    /// Archived Bot history is read-only, and ordinary project traffic never
    /// touches the Bot table.
    pub(in crate::session::manager) async fn require_writable_bot_history(
        &self,
        source: i64,
    ) -> Result<(), AppError> {
        let Some((profile, owner)) = self.bot_owner_of(source).await? else {
            return Ok(());
        };
        if profile.archived {
            return Err(conflict(
                "Archived Bot history is read-only; select an active Bot or create one",
            ));
        }
        if owner.surface.is_local() {
            let canonical = self
                .ensure_local_bot_conversation(profile.id, &profile.name)
                .await?;
            let mut current = source;
            // Internal workers may run beneath the canonical root. Every
            // intermediate edge must be a Subagent edge: an old user branch
            // must not become writable through one of its retained workers.
            for _ in 0..128 {
                if current == canonical {
                    return Ok(());
                }
                let configuration = self
                    .kernel()
                    .reader
                    .configuration(session_id(current)?)
                    .await
                    .map_err(kernel_error)?;
                if !configuration.relation_kind.is_subagent()
                    || !configuration
                        .owner
                        .as_ref()
                        .is_some_and(|owner| owner.bot == profile.id && owner.surface.is_local())
                {
                    break;
                }
                let Some(parent) = configuration.parent_session_id else {
                    break;
                };
                current = parent.get();
            }
            return Err(AppError::BotLocalHistory {
                canonical_session_id: canonical,
            });
        }
        Ok(())
    }

    /// A local Bot uses one entrance. Rewind-in-place and clear preserve it;
    /// branching would create a second local conversation.
    pub(in crate::session::manager) async fn require_bot_branch_allowed(
        &self,
        source: i64,
    ) -> Result<(), AppError> {
        self.require_writable_bot_history(source).await?;
        if self
            .session_owner(source)
            .await?
            .is_some_and(|owner| owner.surface.is_local())
        {
            return Err(conflict(
                "A Bot has one local conversation; rewind in place or clear its context to continue",
            ));
        }
        Ok(())
    }

    /// True when this conversation belongs to a Bot, archived or not.
    pub fn is_reserved_bot_session(
        &self,
        source: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<bool, AppError>> {
        Box::pin(self.is_reserved_bot_session_boxed(source))
    }

    async fn is_reserved_bot_session_boxed(&self, source: i64) -> Result<bool, AppError> {
        Ok(self.session_owner(source).await?.is_some())
    }
}
