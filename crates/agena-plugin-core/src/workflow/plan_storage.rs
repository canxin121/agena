//! Plan mutations use an exact-value CAS on the shared session record. The
//! process-local gates order display publication without holding up mutations.
use super::*;
use agena_plugin_host::sdk::host_api::current_host_callback_context;
use agena_runtime_plugins::plugins::storage::{
    FilePluginStorage, StorageLocator, default_storage_root,
};
use std::sync::{
    LazyLock, Mutex, Weak,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::Mutex as AsyncMutex;

pub(super) struct StoredPlan {
    pub(super) plan: WorkflowPlan,
    value: String,
}

#[derive(Default)]
struct PlanGate {
    mutation: AsyncMutex<()>,
    display: AsyncMutex<()>,
    publication: AtomicU64,
}

fn plan_gate(session: i64) -> Arc<PlanGate> {
    static GATES: LazyLock<Mutex<HashMap<i64, Weak<PlanGate>>>> = LazyLock::new(Mutex::default);
    let mut gates = GATES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    gates.retain(|_, gate| gate.strong_count() > 0);
    gates
        .get(&session)
        .and_then(Weak::upgrade)
        .unwrap_or_else(|| {
            let gate = Arc::new(PlanGate::default());
            gates.insert(session, Arc::downgrade(&gate));
            gate
        })
}

impl WorkflowPlugin {
    pub(super) fn plan_session() -> SdkResult<i64> {
        current_host_callback_context()
            .and_then(|context| context.session_id)
            .ok_or_else(|| PluginError::internal("plan operations require a scoped session"))
    }

    pub(super) async fn load_plan_record(&self) -> SdkResult<Option<StoredPlan>> {
        let response = self
            .host()?
            .storage_get(HostStorageGetRequest {
                scope: HostStorageScope::Session,
                visibility: HostStorageVisibility::Shared,
                namespace: PLAN_NAMESPACE.into(),
                key: PLAN_KEY_ACTIVE.into(),
            })
            .await?;
        response
            .value
            .map(|value| {
                let plan = serde_json::from_str(&value).map_err(|error| {
                    PluginError::internal(format!("invalid stored plan payload: {error}"))
                })?;
                Ok(StoredPlan { plan, value })
            })
            .transpose()
    }

    pub(super) async fn load_active_plan(&self) -> SdkResult<Option<WorkflowPlan>> {
        Ok(self.load_plan_record().await?.map(|record| record.plan))
    }

    pub(super) fn require_expected_plan(
        plan: Option<&StoredPlan>,
        expected: Option<&str>,
    ) -> SdkResult<()> {
        if expected
            .is_some_and(|expected| plan.is_none_or(|record| record.plan.revision != expected))
        {
            return Err(plan_conflict());
        }
        Ok(())
    }

    pub(super) async fn save_plan_version(
        &self,
        plan: &mut WorkflowPlan,
        previous: Option<&StoredPlan>,
    ) -> SdkResult<()> {
        if !self.try_save_plan(plan, previous).await? {
            return Err(plan_conflict());
        }
        Ok(())
    }

    pub(super) async fn try_save_plan(
        &self,
        plan: &mut WorkflowPlan,
        previous: Option<&StoredPlan>,
    ) -> SdkResult<bool> {
        let changed = previous.is_none_or(|previous| plan != &previous.plan);
        let value = if changed {
            plan.revision = uuid::Uuid::new_v4().to_string();
            plan.display_warning = None;
            let value = serde_json::to_string_pretty(plan)
                .map_err(|error| PluginError::internal_error(&error))?;
            if value.len() > 1024 * 1024 {
                return Err(PluginError::invalid_params(
                    "the plan is too large to store (limit 1 MiB); shorten document_markdown or the step list",
                ));
            }
            Some(value)
        } else {
            previous.map(|previous| previous.value.clone())
        };
        let (matched, warning) = self
            .commit_plan(previous, value, changed, Some(plan))
            .await?;
        if let Some(warning) = warning {
            plan.display_warning = Some(warning);
        }
        Ok(matched)
    }

    pub(super) async fn clear_plan_version(
        &self,
        previous: Option<&StoredPlan>,
    ) -> SdkResult<Option<String>> {
        let (matched, warning) = self
            .commit_plan(previous, None, previous.is_some(), None)
            .await?;
        if !matched {
            return Err(plan_conflict());
        }
        Ok(warning)
    }

    async fn commit_plan(
        &self,
        previous: Option<&StoredPlan>,
        replacement: Option<String>,
        changed: bool,
        plan: Option<&WorkflowPlan>,
    ) -> SdkResult<(bool, Option<String>)> {
        let session = Self::plan_session()?;
        // This is the same instance-managed bucket that host.storage_get
        // resolved for the native planning plugin's callback session.
        let locator = StorageLocator::new(
            HostStorageScope::Session,
            HostStorageVisibility::Shared,
            crate::planning::PLAN_PLUGIN_ID
                .parse()
                .expect("valid built-in plugin id"),
            Some(session),
            None,
        )
        .map_err(|error| PluginError::internal_error(&error))?;
        let expected = previous.map(|record| record.value.clone());
        let gate = plan_gate(session);
        let mutation = gate.mutation.lock().await;
        let commit = crate::blocking::run("plan storage", move || {
            FilePluginStorage::new(default_storage_root())
                .compare_exchange_report(
                    &locator,
                    PLAN_NAMESPACE,
                    PLAN_KEY_ACTIVE,
                    expected.as_deref(),
                    replacement.as_deref(),
                )
                .map_err(|error| PluginError::internal_error(&error))
        })
        .await?;
        if let Some(error) = commit.staging_cleanup_warning {
            tracing::warn!(%error, session, "plan committed with a staging cleanup failure");
        }
        let matched = commit.matched;
        if !matched || !changed {
            return Ok((matched, None));
        }
        let publication = gate.publication.fetch_add(1, Ordering::Relaxed) + 1;
        drop(mutation);

        let _display = gate.display.lock().await;
        if gate.publication.load(Ordering::Relaxed) != publication {
            return Ok((true, None));
        }
        let host = self.host()?;
        if let Err(error) = host
            .publish_event(agena_plugin_host::sdk::EventEnvelope {
                kind: "plan.changed".into(),
                timestamp_ms: chrono::Utc::now().timestamp_millis(),
                session_id: Some(session),
                payload: serde_json::json!({ "revision": plan.map(|plan| &plan.revision) }),
            })
            .await
        {
            tracing::warn!(%error, "could not publish plan revision invalidation");
        }
        let warning = self
            .sync_plan_display(session, plan)
            .await
            .err()
            .map(|error| {
                let action = if plan.is_some() {
                    "committed"
                } else {
                    "cleared"
                };
                format!(
                    "Plan {action}, but display refresh failed: {}",
                    error.failure.user.fallback
                )
            });
        Ok((true, warning))
    }

    pub(super) fn require_activation_grant(&self, requested: Option<bool>) -> SdkResult<()> {
        if requested == Some(false) && !self.config()?.plan.allow_unreviewed_activation {
            return Err(PluginError::invalid_params(
                "cannot activate the plan without review: request_approval: false is only allowed when the trusted setting agena.plan.allow_unreviewed_activation is enabled. Save the plan in planning and call plan.review to ask the user, or have the user enable that setting.",
            ));
        }
        Ok(())
    }
}

fn plan_conflict() -> PluginError {
    PluginError::invalid_params(
        "the plan changed since you read it; call plan.get for the current revision, then retry",
    )
}
