//! Bot identity table and conversation-ownership tests.
//!
//! The table is an ordinary SQLite relation now, so these tests cover the
//! properties that made the old JSON registry correct: one winner under
//! concurrency, idempotent request keys, revision compare-and-set, ownership
//! recorded on conversations, and an archived Bot that can never write again.
use super::super::tests::fixture;
use super::*;
use agena_domain::SessionSurface;

fn create(key: &str, name: &str) -> BotCreate {
    BotCreate {
        request_key: key.into(),
        name: name.into(),
        agent_profile: None,
        persona: None,
        avatar: None,
    }
}

fn archive(key: &str, profile: &BotProfile) -> BotArchive {
    BotArchive {
        request_key: key.into(),
        expected_revision: profile.revision,
    }
}

const RED_AVATAR: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";
const BLUE_AVATAR: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYPgPAAEDAQAIicLsAAAAAElFTkSuQmCC";

fn edit_avatar(key: &str, profile: &BotProfile, avatar: Option<Option<&str>>) -> BotUpdate {
    BotUpdate {
        request_key: key.into(),
        expected_revision: profile.revision,
        name: profile.name.clone(),
        agent_profile: None,
        persona: profile.persona.clone(),
        avatar: avatar.map(|value| value.map(str::to_owned)),
    }
}

fn restart(manager: &SessionManager) -> SessionManager {
    let state = manager.state.load_full();
    let restarted = SessionManager::new(
        manager.kernel_runtime.clone(),
        state.providers.clone(),
        state.governor.clone(),
        state.processor.clone(),
        state.executor.clone(),
        state.config.clone(),
    );
    if let Some(repository) = manager.memory_preferences.get() {
        restarted.install_memory_preferences(repository.clone());
    }
    restarted
}

#[tokio::test]
async fn bot_agent_profile_applies_across_conversations_and_retains_explicit_overrides() {
    let (manager, ordinary) = fixture().await;
    let state = manager.global_state.load_full();
    let mut config = state.config.clone();
    config.profiles.insert(
        "research".into(),
        serde_json::from_value(serde_json::json!({
            "mode": "primary",
            "title": "Research",
            "max_turns": 7,
            "model": {"model": "research-model"},
            "prompts": {"mode": "replace", "order": ["research"], "inline": [
                {"id": "research", "body": "Use the Bot's research procedure."}
            ]}
        }))
        .unwrap(),
    );
    manager.reconfigure_global(
        state.providers.clone(),
        state.processor.clone(),
        state.executor.clone(),
        config,
    );
    for name in ["unknown", "explore"] {
        assert!(
            manager
                .create_bot_profile(BotCreate {
                    agent_profile: Some(name.into()),
                    ..create(name, "Invalid role")
                })
                .await
                .is_err()
        );
    }
    let bot = manager
        .create_bot_profile(BotCreate {
            agent_profile: Some("research".into()),
            ..create("research-bot", "Research Bot")
        })
        .await
        .unwrap();
    assert_eq!(
        restart(&manager)
            .get_bot_profile(bot.id)
            .await
            .unwrap()
            .agent_profile
            .as_deref(),
        Some("research")
    );
    let local = session_id(bot.local_session_id.unwrap()).unwrap();
    let channel_prompt = super::super::super::session_prompt::CHANNEL_SYSTEM_PROMPT;
    let remote = manager
        .kernel()
        .sessions
        .create_global(
            RequestId::new(),
            "Remote room".into(),
            SessionConfiguration {
                owner: Some(SessionOwner {
                    bot: bot.id,
                    surface: SessionSurface::Group,
                    scope_key: None,
                }),
                prompts: super::super::super::session_prompt::request_system_layer(Some(
                    channel_prompt,
                ))
                .unwrap(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id;
    let model = agena_domain::ModelRef::new("test", "test");
    for session in [local, remote] {
        let context = manager.execution_context_value(session).await.unwrap();
        assert_eq!(context.profile.as_deref(), Some("research"));
        assert!(context.profile_is_default);
        assert_eq!(context.max_turns, Some(7));
        assert_eq!(context.selection.model.as_deref(), Some("research-model"));
        let preview = manager.prompt_preview(session, &model).await.unwrap();
        assert!(preview.text.contains("Use the Bot's research procedure."));
        if session == remote {
            assert!(preview.text.contains(channel_prompt));
        }
    }
    manager
        .set_session_profile(local.get(), Some("main".into()))
        .await
        .unwrap();
    let selected = manager.get_session(local.get()).await.unwrap().execution;
    assert_eq!(selected.profile.as_deref(), Some("main"));
    assert!(!selected.profile_is_default);
    manager
        .set_session_profile(local.get(), None)
        .await
        .unwrap();
    assert_eq!(
        manager
            .get_session(local.get())
            .await
            .unwrap()
            .execution
            .profile
            .as_deref(),
        Some("research")
    );
    let bot = manager
        .update_bot_profile(bot.id, edit_avatar("legacy-update", &bot, None))
        .await
        .unwrap();
    assert_eq!(bot.agent_profile.as_deref(), Some("research"));
    let cleared = manager
        .update_bot_profile(
            bot.id,
            BotUpdate {
                agent_profile: Some(String::new()),
                ..edit_avatar("clear-agent-profile", &bot, None)
            },
        )
        .await
        .unwrap();
    assert_eq!(cleared.agent_profile, None);
    for session in [local, remote, ordinary] {
        assert_eq!(
            manager
                .get_session(session.get())
                .await
                .unwrap()
                .execution
                .profile
                .as_deref(),
            Some("main")
        );
    }
}

#[tokio::test]
async fn bot_resolves_saved_compositions_and_publishes_them_only_when_selected() {
    let (manager, _) = fixture().await;
    let state = manager.global_state.load_full();
    let mut config = state.config.clone();
    config.prompts.global = serde_json::from_value(serde_json::json!({"library": [
        {"id":"intro", "body":"Answer questions."},
        {"id":"sources", "body":"Cite sources."},
        {"id":"answer", "parts":["intro", "sources"]}
    ]}))
    .unwrap();
    manager.reconfigure_global(
        state.providers.clone(),
        state.processor.clone(),
        state.executor.clone(),
        config,
    );

    let make = |key: &str, id: &str| BotCreate {
        persona: Some(BotPersona {
            prompts: Some(BotPromptSelection {
                ids: vec![id.into()],
                publish_to_channels: false,
            }),
            ..Default::default()
        }),
        ..create(key, "Help Bot")
    };
    assert!(
        manager
            .create_bot_profile(make("missing", "missing"))
            .await
            .is_err()
    );
    let bot = manager
        .create_bot_profile(make("saved-composition", "answer"))
        .await
        .unwrap();
    let id = session_id(bot.local_session_id.unwrap()).unwrap();
    let model = agena_domain::ModelRef::new("test", "test");
    let preview = manager.prompt_preview(id, &model).await.unwrap();
    let saved = preview
        .fragments
        .iter()
        .find(|fragment| fragment.id.as_str() == "answer")
        .unwrap();
    assert_eq!(saved.text, "Answer questions.\n\nCite sources.");

    let owner = SessionOwner {
        bot: bot.id,
        surface: SessionSurface::Group,
        scope_key: None,
    };
    let context = crate::session::model::SessionExecutionContext {
        owner: Some(owner),
        ..Default::default()
    };
    assert!(manager.bot_prompt_layer(&context).await.unwrap().is_none());
    let mut update = edit_avatar("publish", &bot, None);
    update.persona.prompts.as_mut().unwrap().publish_to_channels = true;
    let published = manager.update_bot_profile(bot.id, update).await.unwrap();
    let mut legacy = edit_avatar("rename", &published, None);
    legacy.persona.prompts = None;
    manager.update_bot_profile(bot.id, legacy).await.unwrap();
    let layer = manager.bot_prompt_layer(&context).await.unwrap().unwrap();
    assert_eq!(layer.layer.order[0].as_str(), "answer");

    let state = manager.global_state.load_full();
    let mut config = state.config.clone();
    config
        .prompts
        .global
        .library
        .retain(|fragment| fragment.id.as_str() != "answer");
    manager.reconfigure_global(
        state.providers.clone(),
        state.processor.clone(),
        state.executor.clone(),
        config,
    );
    let preview = manager.prompt_preview(id, &model).await.unwrap();
    assert!(preview.warnings.iter().any(|warning| {
        warning.id.as_str() == "answer"
            && warning.kind == agena_prompt_layers::PromptWarningKind::MissingFragment
    }));
}

#[tokio::test]
async fn avatars_follow_identity_across_edit_replay_conversation_replacement_and_archive() {
    let (manager, _ordinary) = fixture().await;
    let input = BotCreate {
        avatar: Some(RED_AVATAR.into()),
        ..create("avatar-create", "Avatar")
    };
    let created = manager.create_bot_profile(input.clone()).await.unwrap();
    let red = normalize_bot_avatar(RED_AVATAR).unwrap();
    assert_eq!(created.avatar.as_deref(), Some(red.as_str()));
    assert_eq!(manager.create_bot_profile(input).await.unwrap(), created);
    assert_eq!(
        manager.list_bot_profiles(false).await.unwrap().items,
        [created.clone()]
    );

    // Older clients submit no avatar field while editing name/persona.
    let mut rename = edit_avatar("legacy-edit", &created, None);
    rename.name = "Renamed".into();
    let kept = manager
        .update_bot_profile(created.id, rename)
        .await
        .unwrap();
    assert_eq!(kept.avatar, created.avatar);
    let replacement = edit_avatar("replace-avatar", &kept, Some(Some(BLUE_AVATAR)));
    let replaced = manager
        .update_bot_profile(created.id, replacement.clone())
        .await
        .unwrap();
    assert_eq!(
        replaced.avatar,
        Some(normalize_bot_avatar(BLUE_AVATAR).unwrap())
    );
    assert_ne!(replaced.avatar, kept.avatar);
    assert_eq!(
        manager
            .update_bot_profile(created.id, replacement.clone())
            .await
            .unwrap(),
        replaced
    );
    let changed_replay = BotUpdate {
        avatar: Some(Some(RED_AVATAR.into())),
        ..replacement
    };
    assert!(
        manager
            .update_bot_profile(created.id, changed_replay)
            .await
            .is_err()
    );
    assert!(
        manager
            .update_bot_profile(created.id, edit_avatar("stale-avatar", &kept, Some(None)))
            .await
            .is_err()
    );
    assert_eq!(manager.get_bot_profile(created.id).await.unwrap(), replaced);

    let old_session = created.local_session_id.unwrap();
    manager.delete_session(old_session).await.unwrap();
    let replacement_session = manager.ensure_named_bot_session(created.id).await.unwrap();
    assert_ne!(replacement_session.session_id, old_session);
    let restarted = restart(&manager);
    assert_eq!(
        restarted.get_bot_profile(created.id).await.unwrap().avatar,
        replaced.avatar
    );

    let clear = edit_avatar("clear-avatar", &replaced, Some(None));
    let wire = serde_json::to_value(&clear).unwrap();
    assert!(wire.get("avatar").unwrap().is_null());
    let cleared = restarted
        .update_bot_profile(created.id, serde_json::from_value(wire).unwrap())
        .await
        .unwrap();
    assert_eq!(cleared.avatar, None);
    assert_eq!(
        restart(&restarted)
            .get_bot_profile(created.id)
            .await
            .unwrap()
            .avatar,
        None
    );

    let restored = restarted
        .update_bot_profile(
            created.id,
            edit_avatar("restore-avatar", &cleared, Some(Some(RED_AVATAR))),
        )
        .await
        .unwrap();
    let archived = restarted
        .archive_bot_profile(created.id, archive("archive-avatar", &restored))
        .await
        .unwrap();
    assert_eq!(archived.avatar.as_deref(), Some(red.as_str()));
    assert!(
        restarted
            .update_bot_profile(
                created.id,
                edit_avatar("edit-archived-avatar", &archived, Some(None))
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn invalid_avatars_leave_identity_revision_and_receipts_unchanged() {
    let (manager, _ordinary) = fixture().await;
    let invalid_create = BotCreate {
        avatar: Some("data:image/png;base64,bm90LWFuLWltYWdl".into()),
        ..create("invalid-avatar-create", "Invalid")
    };
    assert!(manager.create_bot_profile(invalid_create).await.is_err());
    assert!(
        manager
            .list_bot_profiles(false)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert!(
        manager
            .bots()
            .receipt("create:invalid-avatar-create", "")
            .await
            .unwrap()
            .is_none()
    );

    let profile = manager
        .create_bot_profile(create("valid", "Valid"))
        .await
        .unwrap();
    for (index, avatar) in [
        "data:image/svg+xml;base64,PHN2Zy8+".to_owned(),
        "data:image/png;base64,bm90LWFuLWltYWdl".to_owned(),
        "x".repeat(MAX_BOT_AVATAR_DATA_URL_BYTES + 1),
    ]
    .into_iter()
    .enumerate()
    {
        let key = format!("invalid-avatar-{index}");
        let mut update = edit_avatar(&key, &profile, Some(Some(&avatar)));
        update.name = "Must not change".into();
        assert!(
            manager
                .update_bot_profile(profile.id, update)
                .await
                .is_err()
        );
        assert_eq!(manager.get_bot_profile(profile.id).await.unwrap(), profile);
        assert!(
            manager
                .bots()
                .receipt(&format!("update:{}:{key}", profile.id), "")
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn concurrent_default_creation_produces_one_bot_and_one_conversation() {
    let (manager, _ordinary) = fixture().await;
    let mut calls = Vec::new();
    for _ in 0..8 {
        let manager = manager.clone();
        calls.push(tokio::spawn(async move {
            manager.ensure_bot_session().await.unwrap()
        }));
    }
    let mut ids = Vec::new();
    for call in calls {
        ids.push(call.await.unwrap());
    }
    assert!(ids.iter().all(|id| *id == ids[0]), "{ids:?}");
    let bots = manager.list_bot_profiles(false).await.unwrap();
    assert_eq!(bots.items.len(), 1);
    assert_eq!(bots.default_bot_id, Some(bots.items[0].id));
    assert_eq!(
        manager
            .session_owner(ids[0])
            .await
            .unwrap()
            .unwrap()
            .surface,
        agena_domain::SessionSurface::Local
    );
}

#[tokio::test]
async fn ownership_survives_a_restart_and_is_never_recreated_twice() {
    let (manager, _ordinary) = fixture().await;
    let session = manager.ensure_bot_session().await.unwrap();
    manager
        .rename_session(session, "User operator title".into())
        .await
        .unwrap();
    let restarted = restart(&manager);
    assert_eq!(restarted.ensure_bot_session().await.unwrap(), session);
    assert_eq!(
        restarted
            .kernel()
            .reader
            .metadata(session_id(session).unwrap())
            .await
            .unwrap()
            .title,
        "User operator title"
    );
    // Reopening keeps the one pinned local conversation.
    assert_eq!(restarted.ensure_bot_session().await.unwrap(), session);
}

#[tokio::test]
async fn names_are_unique_per_active_bot_and_revision_guards_edits() {
    let (manager, _ordinary) = fixture().await;
    let first = manager
        .create_bot_profile(create("a", "Lotus"))
        .await
        .unwrap();
    let other = manager
        .create_bot_profile(create("b", "Reed"))
        .await
        .unwrap();
    assert_ne!(first.id, other.id);

    // Case-folded duplicates are rejected only among active Bots.
    assert!(
        manager
            .create_bot_profile(create("c", " lotus "))
            .await
            .is_err()
    );
    manager
        .archive_bot_profile(other.id, archive("arch", &other))
        .await
        .unwrap();
    let reused = manager
        .create_bot_profile(create("d", "Reed"))
        .await
        .unwrap();
    assert_ne!(reused.id, other.id);

    // A stale revision cannot overwrite a newer edit.
    let updated = manager
        .update_bot_profile(
            first.id,
            BotUpdate {
                request_key: "edit".into(),
                expected_revision: first.revision,
                name: "Lotus II".into(),
                agent_profile: None,
                persona: BotPersona {
                    instructions: "短句优先".into(),
                    prompts: None,
                },
                avatar: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.revision, first.revision + 1);
    assert!(
        manager
            .update_bot_profile(
                first.id,
                BotUpdate {
                    request_key: "edit-2".into(),
                    expected_revision: first.revision,
                    name: "Lotus III".into(),
                    agent_profile: None,
                    persona: BotPersona::default(),
                    avatar: None,
                },
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn replayed_request_keys_do_not_repeat_an_effect() {
    let (manager, _ordinary) = fixture().await;
    let created = manager
        .create_bot_profile(create("once", "Nova"))
        .await
        .unwrap();
    let replay = manager
        .create_bot_profile(create("once", "Nova"))
        .await
        .unwrap();
    assert_eq!(created, replay);
    assert_eq!(
        manager.list_bot_profiles(false).await.unwrap().items.len(),
        1
    );

    // The same key with different input is refused rather than silently
    // creating a second Bot.
    assert!(
        manager
            .create_bot_profile(create("once", "Nova II"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn archived_bot_history_is_read_only_and_loses_operator_authority() {
    let (manager, _ordinary) = fixture().await;
    let bot = manager
        .create_bot_profile(create("arch", "Old"))
        .await
        .unwrap();
    let session = manager
        .ensure_named_bot_session(bot.id)
        .await
        .unwrap()
        .session_id;
    manager
        .archive_bot_profile(bot.id, archive("byebye", &bot))
        .await
        .unwrap();

    assert!(
        manager.require_writable_bot_history(session).await.is_err(),
        "archived history must refuse writes"
    );
    assert!(
        manager.require_operator_bot(session).await.is_err(),
        "archived history must lose cross-project authority"
    );
    assert!(
        manager.ensure_named_bot_session(bot.id).await.is_err(),
        "an archived Bot is not opened like an active one"
    );
    assert!(manager.bot_context(session).await.is_err());
}

#[tokio::test]
async fn deleting_a_bot_conversation_yields_a_fresh_one_with_the_same_identity() {
    let (manager, _ordinary) = fixture().await;
    let bot = manager
        .create_bot_profile(create("del", "Ephemeral"))
        .await
        .unwrap();
    let first = manager
        .ensure_named_bot_session(bot.id)
        .await
        .unwrap()
        .session_id;
    manager.delete_session(first).await.unwrap();
    let second = manager
        .ensure_named_bot_session(bot.id)
        .await
        .unwrap()
        .session_id;
    assert_ne!(
        first, second,
        "a deleted conversation must be replaced, not reused"
    );
    let configuration = manager
        .kernel()
        .reader
        .configuration(session_id(second).unwrap())
        .await
        .unwrap();
    let owners = configuration.owner.clone().unwrap();
    assert_eq!(owners.bot, bot.id);
    assert!(owners.surface.is_local());
}

#[tokio::test]
async fn archival_requires_every_owned_conversation_to_be_idle() {
    let (manager, _ordinary) = fixture().await;
    let bot = manager
        .create_bot_profile(create("busy", "Busy"))
        .await
        .unwrap();
    let session = session_id(
        manager
            .ensure_named_bot_session(bot.id)
            .await
            .unwrap()
            .session_id,
    )
    .unwrap();
    // Native work is enough: no supervisor has to be running for archiving to
    // see that the Bot is busy.
    manager
        .kernel()
        .sessions
        .send(
            RequestId::new(),
            session,
            ComposerDocument(vec![ComposerNode::Text {
                text: "pending native work".into(),
            }]),
        )
        .await
        .unwrap();
    assert!(matches!(
        manager
            .archive_bot_profile(bot.id, archive("no", &bot))
            .await,
        Err(AppError::BotConflict(_))
    ));
    assert!(!manager.get_bot_profile(bot.id).await.unwrap().archived);
}

#[tokio::test]
async fn a_bot_cannot_own_or_target_another_bots_conversation() {
    let (manager, ordinary) = fixture().await;
    let first = manager
        .create_bot_profile(create("one", "One"))
        .await
        .unwrap();
    let second = manager
        .create_bot_profile(create("two", "Two"))
        .await
        .unwrap();
    let one = manager
        .ensure_named_bot_session(first.id)
        .await
        .unwrap()
        .session_id;
    let two = manager
        .ensure_named_bot_session(second.id)
        .await
        .unwrap()
        .session_id;

    // Bot conversations are never project targets for another Bot.
    assert!(manager.require_project_session(one).await.is_err());
    assert!(manager.require_project_session(two).await.is_err());
    // An ordinary project conversation is not a Bot's operator surface.
    assert!(manager.require_operator_bot(ordinary.get()).await.is_err());
    assert!(manager.require_operator_bot(one).await.is_ok());
}

#[tokio::test]
async fn discovery_and_targeting_exclude_every_bot_conversation() {
    let (manager, ordinary) = fixture().await;
    let bot = manager
        .create_bot_profile(create("disc", "Hidden"))
        .await
        .unwrap();
    let session = manager
        .ensure_named_bot_session(bot.id)
        .await
        .unwrap()
        .session_id;
    let _ = ordinary;
    let ancestry = manager
        .kernel()
        .reader
        .management_ancestry(session_id(session).unwrap())
        .await
        .unwrap();
    assert!(ancestry.iter().all(|ancestor| ancestor.owner.is_some()));
    assert!(manager.is_reserved_bot_session(session).await.unwrap());
    assert!(
        !manager
            .is_reserved_bot_session(ordinary.get())
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn workspace_owned_bots_stay_out_of_runtime_project_lists() {
    let (manager, ordinary) = fixture().await;
    let bot = manager
        .create_bot_profile(create("workspace-list", "Workspace Bot"))
        .await
        .unwrap();
    let workspace = manager.current_workspace_id().await.unwrap();
    let owner = agena_domain::SessionOwner {
        bot: bot.id,
        surface: SessionSurface::Group,
        scope_key: None,
    };
    let root = manager
        .kernel()
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Bot group".into(),
            SessionConfiguration {
                owner: Some(owner.clone()),
                effective_workspace_root: Some(std::env::temp_dir()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id;
    let child = manager
        .kernel()
        .sessions
        .create_configured(
            RequestId::new(),
            workspace,
            "Bot child".into(),
            SessionConfiguration {
                owner: Some(owner),
                parent_session_id: Some(root),
                relation_kind: agena_domain::SessionRelationKind::Child,
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id;
    let listed = manager
        .list_session_summaries(agena_domain::SessionListRequest {
            limit: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, ordinary.get());
    assert!(
        manager
            .list_session_summaries(agena_domain::SessionListRequest {
                parent_id: Some(root.get()),
                ..Default::default()
            })
            .await
            .unwrap()
            .is_empty()
    );
    let tree = manager.list_session_tree(root.get()).await.unwrap();
    assert_eq!(
        tree.iter().map(|session| session.id).collect::<Vec<_>>(),
        vec![root, child]
    );
    let local = manager.ensure_named_bot_session(bot.id).await.unwrap();
    let discovered = manager
        .bot_discovery(
            local.session_id,
            &serde_json::from_value(serde_json::json!({
                "action":"sessions","workspace_id":workspace,"limit":1
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(discovered["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(discovered["sessions"][0]["session_id"], ordinary.get());
    assert_eq!(discovered["has_more"], false);
    assert_eq!(
        manager
            .kernel()
            .reader
            .metadata(root)
            .await
            .unwrap()
            .workspace_id,
        Some(workspace)
    );
}

#[tokio::test]
async fn owner_filtered_listing_returns_only_that_bots_conversations() {
    let (manager, ordinary) = fixture().await;
    let first = manager
        .create_bot_profile(create("l1", "Listed"))
        .await
        .unwrap();
    let second = manager
        .create_bot_profile(create("l2", "Other"))
        .await
        .unwrap();
    let one = manager
        .ensure_named_bot_session(first.id)
        .await
        .unwrap()
        .session_id;
    let two = manager
        .ensure_named_bot_session(second.id)
        .await
        .unwrap()
        .session_id;
    let page = manager
        .kernel()
        .reader
        .query_summaries(SummaryQuery {
            owner_bot_id: Some(first.id.to_string()),
            include_global: true,
            limit: 32,
            ..Default::default()
        })
        .await
        .unwrap();
    let ids = page
        .sessions
        .iter()
        .map(|summary| summary.id.get())
        .collect::<Vec<_>>();
    assert_eq!(ids, vec![one]);
    assert!(!ids.contains(&two));
    assert!(!ids.contains(&ordinary.get()));
}

#[tokio::test]
async fn create_and_ensure_share_one_local_conversation_and_keep_its_title() {
    let (manager, _ordinary) = fixture().await;
    let bot = manager
        .create_bot_profile(create("single", "Single"))
        .await
        .unwrap();
    let first = manager
        .create_bot_conversation_for(bot.id, None)
        .await
        .unwrap();
    let second = manager
        .create_bot_conversation_for(bot.id, Some("Another title".into()))
        .await
        .unwrap();
    assert_eq!(first.session_id, second.session_id);
    assert_eq!(bot.local_session_id, Some(first.session_id));
    assert_eq!(
        manager.get_session(first.session_id).await.unwrap().title,
        "Single"
    );
    let owned = manager
        .kernel()
        .reader
        .query_summaries(SummaryQuery {
            owner_bot_id: Some(bot.id.to_string()),
            include_global: true,
            limit: 32,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(owned.sessions.len(), 1);
    assert!(
        manager
            .create_bot_conversation_for(bot.id, Some("   ".into()))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn concurrent_kernel_and_client_opens_after_deletion_create_only_one_new_local_root() {
    let (manager, _ordinary) = fixture().await;
    let bot = manager
        .create_bot_profile(create("concurrent", "Concurrent"))
        .await
        .unwrap();
    let old = bot.local_session_id.unwrap();
    manager.delete_session(old).await.unwrap();
    assert_eq!(
        manager
            .get_bot_profile(bot.id)
            .await
            .unwrap()
            .local_session_id,
        None
    );
    let mut calls = Vec::new();
    for n in 0..12 {
        let manager = manager.clone();
        let bot_id = bot.id;
        calls.push(tokio::spawn(async move {
            if n % 2 == 0 {
                // Bypass the registry mutex to exercise the database guarantee.
                persist(|| {
                    manager.kernel().sessions.ensure_local_bot_session(
                        RequestId::new(),
                        bot_id,
                        "Concurrent".into(),
                    )
                })
                .await
                .unwrap()
                .value
                .id
                .get()
            } else {
                manager
                    .create_bot_conversation_for(bot_id, None)
                    .await
                    .unwrap()
                    .session_id
            }
        }));
    }
    let mut ids = Vec::new();
    for call in calls {
        ids.push(call.await.unwrap());
    }
    assert!(ids.iter().all(|id| *id == ids[0]), "{ids:?}");
    assert_ne!(ids[0], old);
    assert_eq!(
        restart(&manager)
            .ensure_named_bot_session(bot.id)
            .await
            .unwrap()
            .session_id,
        ids[0]
    );
    let owned = manager
        .kernel()
        .reader
        .query_summaries(SummaryQuery {
            owner_bot_id: Some(bot.id.to_string()),
            owner_surface: Some("local".into()),
            roots_only: true,
            include_global: true,
            limit: 32,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(owned.sessions.len(), 1);
}

#[tokio::test]
async fn legacy_local_history_stays_readable_and_remote_rooms_remain_independent() {
    let (manager, _ordinary) = fixture().await;
    let bot = manager
        .create_bot_profile(create("history", "History"))
        .await
        .unwrap();
    let canonical = bot.local_session_id.unwrap();
    // Fixture for an older installation with several owned local roots.
    let legacy = manager
        .kernel()
        .sessions
        .create_global(
            RequestId::new(),
            "Old history".into(),
            SessionConfiguration {
                owner: Some(SessionOwner {
                    bot: bot.id,
                    surface: SessionSurface::Local,
                    scope_key: None,
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id;
    manager
        .rename_session(legacy.get(), "Preserved history".into())
        .await
        .unwrap();
    assert_eq!(
        manager.get_session(legacy.get()).await.unwrap().title,
        "Preserved history"
    );
    assert_eq!(
        manager
            .get_bot_profile(bot.id)
            .await
            .unwrap()
            .local_session_id,
        Some(canonical)
    );
    let error = manager
        .require_writable_bot_history(legacy.get())
        .await
        .unwrap_err();
    assert!(
        matches!(error, AppError::BotLocalHistory { canonical_session_id } if canonical_session_id == canonical)
    );
    assert_eq!(error.failure().code.as_str(), "bot.local_history_read_only");
    assert!(
        error
            .failure()
            .user
            .fallback
            .contains(&canonical.to_string())
    );
    assert!(manager.require_bot_branch_allowed(canonical).await.is_err());

    let mut rooms = Vec::new();
    for key in ["telegram:room-a", "telegram:room-b"] {
        let room = manager
            .kernel()
            .sessions
            .create_global(
                RequestId::new(),
                key.into(),
                SessionConfiguration {
                    owner: Some(SessionOwner {
                        bot: bot.id,
                        surface: SessionSurface::Group,
                        scope_key: Some(key.into()),
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .value
            .id
            .get();
        manager.require_writable_bot_history(room).await.unwrap();
        rooms.push(room);
    }
    assert_ne!(rooms[0], rooms[1]);
    manager.delete_session(canonical).await.unwrap();
    assert_eq!(
        manager
            .get_bot_profile(bot.id)
            .await
            .unwrap()
            .local_session_id,
        None
    );
    let replacement = manager
        .ensure_named_bot_session(bot.id)
        .await
        .unwrap()
        .session_id;
    assert_ne!(replacement, canonical);
    assert_ne!(
        replacement,
        legacy.get(),
        "deleting the current local must not revive old history"
    );
    assert_eq!(
        manager.get_session(legacy.get()).await.unwrap().title,
        "Preserved history"
    );
    assert!(
        manager
            .require_writable_bot_history(legacy.get())
            .await
            .is_err()
    );
    for room in rooms {
        manager.require_writable_bot_history(room).await.unwrap();
    }
}

#[tokio::test]
async fn archived_bot_cannot_start_a_conversation() {
    let (manager, _ordinary) = fixture().await;
    let bot = manager
        .create_bot_profile(create("dead", "Dead"))
        .await
        .unwrap();
    manager.ensure_named_bot_session(bot.id).await.unwrap();
    manager
        .archive_bot_profile(bot.id, archive("gone", &bot))
        .await
        .unwrap();
    assert!(
        manager
            .create_bot_conversation_for(bot.id, None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn canonical_local_subagents_remain_writable_but_historical_branches_do_not() {
    async fn child(
        manager: &SessionManager,
        bot: Uuid,
        parent: i64,
        kind: agena_domain::SessionRelationKind,
        name: &str,
    ) -> i64 {
        manager
            .kernel()
            .sessions
            .create_global(
                RequestId::new(),
                name.into(),
                SessionConfiguration {
                    owner: Some(SessionOwner {
                        bot,
                        surface: SessionSurface::Local,
                        scope_key: None,
                    }),
                    parent_session_id: Some(session_id(parent).unwrap()),
                    relation_kind: kind,
                    agent: kind.is_subagent().then(|| SessionAgentConfiguration {
                        assignment: Default::default(),
                        origin_message_id: None,
                        workflow: None,
                        cordis: None,
                        name: name.into(),
                        status: agena_domain::AgentStatus::Created,
                        started_at_ms: None,
                        finished_at_ms: None,
                        failure: None,
                        limits: Default::default(),
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .value
            .id
            .get()
    }
    let (manager, ordinary) = fixture().await;
    let bot = manager
        .create_bot_profile(create("worker-tree", "Worker tree"))
        .await
        .unwrap();
    let canonical = bot.local_session_id.unwrap();
    manager
        .require_writable_bot_history(canonical)
        .await
        .unwrap();
    manager
        .require_writable_bot_history(ordinary.get())
        .await
        .unwrap();
    manager
        .require_bot_branch_allowed(ordinary.get())
        .await
        .unwrap();
    let worker = child(
        &manager,
        bot.id,
        canonical,
        agena_domain::SessionRelationKind::Subagent,
        "worker",
    )
    .await;
    let nested = child(
        &manager,
        bot.id,
        worker,
        agena_domain::SessionRelationKind::Subagent,
        "nested",
    )
    .await;
    manager.require_writable_bot_history(worker).await.unwrap();
    manager.require_writable_bot_history(nested).await.unwrap();
    for kind in [
        agena_domain::SessionRelationKind::Child,
        agena_domain::SessionRelationKind::Fork,
        agena_domain::SessionRelationKind::Rewind,
    ] {
        let history = child(&manager, bot.id, canonical, kind, "history").await;
        assert!(
            matches!(manager.require_writable_bot_history(history).await,
            Err(AppError::BotLocalHistory { canonical_session_id }) if canonical_session_id == canonical)
        );
        assert_eq!(manager.get_session(history).await.unwrap().title, "history");
        let retained_worker = child(
            &manager,
            bot.id,
            history,
            agena_domain::SessionRelationKind::Subagent,
            "retained_worker",
        )
        .await;
        assert!(
            manager
                .require_writable_bot_history(retained_worker)
                .await
                .is_err()
        );
    }
}
