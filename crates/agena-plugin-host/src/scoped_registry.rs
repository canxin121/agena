//! Owner-aware scoped overlays for plugin capabilities.
//!
//! This is the host's common visibility primitive: global entries are visible
//! everywhere, ancestor overlays apply farthest-to-nearest, and the exact
//! scope wins last. Reads never create state. Every registration is owned by
//! the registering plugin generation's `PluginEffectScope`, so catalog and
//! lookup entries disappear with the exact owner generation.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex, Weak};

use serde::{Deserialize, Serialize};

use crate::effect_scope::{PluginEffectHandle, PluginEffectScope, PluginEffectScopeError};
use crate::sdk::PluginKey;

const MAX_SCOPE_ID_BYTES: usize = 256;

/// Validated identifier for a visibility overlay scope (such as `"session:42"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PluginScopeKey(String);

impl PluginScopeKey {
    /// Construct the canonical scope key for a session (`"session:<session_id>"`).
    pub fn session(session_id: i64) -> Self {
        Self(format!("session:{session_id}"))
    }

    /// Validate and construct a scope key, rejecting empty, oversized, or control-character ids.
    pub fn new(value: impl Into<String>) -> Result<Self, ScopedRegistryError> {
        let value = value.into();
        let value = value.trim();
        if value.is_empty() {
            return Err(ScopedRegistryError::InvalidScope(
                "scope id cannot be empty".into(),
            ));
        }

        if value.len() > MAX_SCOPE_ID_BYTES {
            return Err(ScopedRegistryError::InvalidScope(format!(
                "scope id exceeds {MAX_SCOPE_ID_BYTES} bytes"
            )));
        }
        if value.chars().any(char::is_control) {
            return Err(ScopedRegistryError::InvalidScope(
                "scope id cannot contain control characters".into(),
            ));
        }
        Ok(Self(value.to_string()))
    }

    /// Return the underlying scope key string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for PluginScopeKey {
    type Err = ScopedRegistryError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl fmt::Display for PluginScopeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Errors returned by [`ScopedRegistry`] registration and hierarchy operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopedRegistryError {
    /// The supplied scope identifier failed validation.
    InvalidScope(String),
    /// An entry with the same key already exists in the target layer.
    DuplicateEntry {
        /// Scope where the collision occurred, or `None` for the global layer.
        scope: Option<PluginScopeKey>,
    },
    /// Linking `scope` to `parent` would introduce a cycle in the scope hierarchy.
    ParentCycle {
        /// Child scope being linked.
        scope: PluginScopeKey,
        /// Proposed parent scope that would close a cycle.
        parent: PluginScopeKey,
    },
    /// Internal monotonic registration generation counter overflowed `u64::MAX`.
    GenerationExhausted,
    /// Owning [`PluginEffectScope`] rejected admission because it is closed.
    Owner(PluginEffectScopeError),
}

impl fmt::Display for ScopedRegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidScope(message) => f.write_str(message),
            Self::DuplicateEntry { scope: None } => {
                f.write_str("an entry with the same key already exists globally")
            }
            Self::DuplicateEntry { scope: Some(scope) } => write!(
                f,
                "an entry with the same key already exists in scope `{scope}`"
            ),
            Self::ParentCycle { scope, parent } => write!(
                f,
                "scope parent `{parent}` would create a cycle for `{scope}`"
            ),
            Self::GenerationExhausted => f.write_str("scoped registry generation is exhausted"),
            Self::Owner(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ScopedRegistryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Owner(error) => Some(error),
            Self::InvalidScope(_)
            | Self::DuplicateEntry { .. }
            | Self::ParentCycle { .. }
            | Self::GenerationExhausted => None,
        }
    }
}

impl From<PluginEffectScopeError> for ScopedRegistryError {
    fn from(value: PluginEffectScopeError) -> Self {
        Self::Owner(value)
    }
}

/// Layer in which a [`ScopedRegistry`] entry resides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScopedRegistryLayer {
    /// Visible across all scopes unless shadowed by an overlay.
    Global,
    /// Visible within `scope` and its descendant scopes.
    Scope { scope: PluginScopeKey },
}

/// Resolved entry value annotated with its owning plugin, generation, and layer.
#[derive(Debug, Clone)]
pub struct ScopedRegistryValue<V> {
    /// Canonical key of the plugin that registered this value.
    pub owner: PluginKey,
    /// Registry-wide monotonic registration generation.
    pub generation: u64,
    /// Layer from which this value was resolved.
    pub layer: ScopedRegistryLayer,
    /// Stored entry value.
    pub value: V,
}

/// Serializable inspection metadata for a single [`ScopedRegistry`] entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScopedRegistryEntryDescriptor<K> {
    /// Entry lookup key.
    pub key: K,
    /// Canonical key of the owning plugin.
    pub owner: PluginKey,
    /// Registry-wide monotonic registration generation.
    pub generation: u64,
    /// Layer in which the entry is registered.
    pub layer: ScopedRegistryLayer,
}

#[derive(Clone)]
struct Entry<V> {
    owner: PluginKey,
    owner_scope: std::sync::Weak<PluginEffectScope>,
    generation: u64,
    value: V,
    effect: PluginEffectHandle,
}

#[derive(Debug, Clone)]
pub(crate) struct AliasIndex<K>(BTreeMap<String, BTreeSet<K>>);

impl<K> Default for AliasIndex<K> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

#[derive(Debug)]
pub(crate) struct AmbiguousAlias;

impl<K: Ord> AliasIndex<K> {
    pub(crate) fn insert(&mut self, alias: String, key: K) {
        self.0.entry(alias).or_default().insert(key);
    }

    pub(crate) fn remove(&mut self, alias: &str, key: &K) {
        if let Some(keys) = self.0.get_mut(alias) {
            keys.remove(key);
            if keys.is_empty() {
                self.0.remove(alias);
            }
        }
    }

    pub(crate) fn unique_key(&self, alias: &str) -> Result<Option<&K>, AmbiguousAlias> {
        match self.0.get(alias) {
            Some(keys) if keys.len() > 1 => Err(AmbiguousAlias),
            Some(keys) => Ok(keys.first()),
            None => Ok(None),
        }
    }
}

struct RegistryLayer<K, V> {
    entries: BTreeMap<K, Entry<V>>,
    aliases: AliasIndex<K>,
}

impl<K, V> Default for RegistryLayer<K, V> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            aliases: AliasIndex::default(),
        }
    }
}

struct RegistryData<K, V> {
    global: RegistryLayer<K, V>,
    overlays: BTreeMap<PluginScopeKey, RegistryLayer<K, V>>,
    parents: BTreeMap<PluginScopeKey, PluginScopeKey>,
    known_scopes: BTreeSet<PluginScopeKey>,
    next_generation: u64,
    alias_for_key: Option<fn(&K) -> String>,
}

impl<K, V> Default for RegistryData<K, V> {
    fn default() -> Self {
        Self {
            global: RegistryLayer::default(),
            overlays: BTreeMap::new(),
            parents: BTreeMap::new(),
            known_scopes: BTreeSet::new(),
            next_generation: 1,
            alias_for_key: None,
        }
    }
}

/// Thread-safe, owner-aware layered registry supporting global entries and
/// hierarchical scope overlays whose lifetimes bind to [`PluginEffectScope`].
pub struct ScopedRegistry<K, V> {
    inner: Arc<Mutex<RegistryData<K, V>>>,
}

impl<K, V> Clone for ScopedRegistry<K, V> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<K, V> Default for ScopedRegistry<K, V> {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(RegistryData::default())),
        }
    }
}

impl<K, V> std::fmt::Debug for ScopedRegistry<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopedRegistry").finish_non_exhaustive()
    }
}

impl<K, V> ScopedRegistry<K, V>
where
    K: Clone + Ord + Send + 'static,
    V: Clone + Send + 'static,
{
    /// Create an empty [`ScopedRegistry`].
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn with_aliases(alias_for_key: fn(&K) -> String) -> Self {
        Self {
            inner: Arc::new(Mutex::new(RegistryData {
                alias_for_key: Some(alias_for_key),
                ..RegistryData::default()
            })),
        }
    }

    /// Register `(key, value)` in the global or scoped layer owned by `owner`
    /// under the default `"scoped_registry"` effect kind.
    pub fn register(
        &self,
        owner: &Arc<PluginEffectScope>,
        scope: Option<PluginScopeKey>,
        key: K,
        value: V,
        label: impl Into<String>,
    ) -> Result<ScopedRegistryRegistration<K, V>, ScopedRegistryError> {
        self.register_with_effect_kind(owner, scope, key, value, "scoped_registry", label)
    }

    /// Register `(key, value)` in the global or scoped layer owned by `owner`
    /// using an explicit `effect_kind` for scope inspection.
    pub fn register_with_effect_kind(
        &self,
        owner: &Arc<PluginEffectScope>,
        scope: Option<PluginScopeKey>,
        key: K,
        value: V,
        effect_kind: &'static str,
        label: impl Into<String>,
    ) -> Result<ScopedRegistryRegistration<K, V>, ScopedRegistryError> {
        self.insert_owned(owner, scope, key, value, (effect_kind, label.into()), false)
            .map(|(registration, _)| registration)
    }

    /// Replace an entry in one exact layer when it is owned by the same plugin
    /// generation, otherwise preserve duplicate isolation. Admission, value
    /// publication, and retirement of the old effect share the registry lock.
    /// A rejected replacement never becomes visible or needs rollback.
    pub fn replace_owned(
        &self,
        owner: &Arc<PluginEffectScope>,
        scope: Option<PluginScopeKey>,
        key: K,
        value: V,
        effect_kind: &'static str,
        label: impl Into<String>,
    ) -> Result<
        (
            ScopedRegistryRegistration<K, V>,
            Option<ScopedRegistryValue<V>>,
        ),
        ScopedRegistryError,
    > {
        self.insert_owned(owner, scope, key, value, (effect_kind, label.into()), true)
    }

    fn insert_owned(
        &self,
        owner: &Arc<PluginEffectScope>,
        scope: Option<PluginScopeKey>,
        key: K,
        value: V,
        effect: (&'static str, String),
        replace: bool,
    ) -> Result<
        (
            ScopedRegistryRegistration<K, V>,
            Option<ScopedRegistryValue<V>>,
        ),
        ScopedRegistryError,
    > {
        let (effect_kind, label) = effect;
        let layer = scope
            .as_ref()
            .map(|scope| ScopedRegistryLayer::Scope {
                scope: scope.clone(),
            })
            .unwrap_or(ScopedRegistryLayer::Global);
        // Prepare generic key clones before taking the lock or admitting an
        // effect; user-defined Clone implementations can themselves do work.
        let registry_key = key.clone();
        let disposer_key = key.clone();
        let disposer_layer = layer.clone();
        let registry = self.clone();
        let mut data = self.lock();
        let existing = entry_for_layer(&data, &layer, &key);
        if let Some(existing) = existing
            && (!replace || !entry_owned_by(existing, owner))
        {
            return Err(ScopedRegistryError::DuplicateEntry { scope });
        }
        let replaced = existing.map(|entry| scoped_value(entry, layer.clone()));
        let old_effect = existing.map(|entry| entry.effect.clone());
        let _lease = owner.lease()?;
        let generation = data.next_generation;
        let next_generation = generation
            .checked_add(1)
            .ok_or(ScopedRegistryError::GenerationExhausted)?;
        let effect = owner.own_sync(effect_kind, label, move || {
            registry.remove_exact(&disposer_layer, &disposer_key, generation);
            Ok(())
        })?;
        // No entry, scope metadata, or generation changes until admission has
        // succeeded. Every visible entry already has its cleanup handle.
        insert_entry(
            &mut data,
            &layer,
            registry_key,
            Entry {
                owner: owner.plugin_id().clone(),
                owner_scope: Arc::downgrade(owner),
                generation,
                value,
                effect: effect.clone(),
            },
        );
        data.next_generation = next_generation;
        if let Some(old_effect) = old_effect {
            owner.release_handle(&old_effect);
        }
        Ok((
            ScopedRegistryRegistration {
                registry: Arc::downgrade(&self.inner),
                key,
                layer,
                generation,
                owner: Arc::downgrade(owner),
                effect,
            },
            replaced,
        ))
    }

    /// Remove one exact-layer entry only when the caller owns that registration
    /// generation. The associated effect is released synchronously without
    /// running its disposer because the registry entry has already been removed.
    pub fn remove_owned(
        &self,
        owner: &Arc<PluginEffectScope>,
        scope: Option<&PluginScopeKey>,
        key: &K,
    ) -> Option<ScopedRegistryValue<V>> {
        let layer = scope
            .cloned()
            .map(|scope| ScopedRegistryLayer::Scope { scope })
            .unwrap_or(ScopedRegistryLayer::Global);
        let entry = {
            let mut data = self.lock();
            let existing = entry_for_layer(&data, &layer, key)?.clone();
            if !entry_owned_by(&existing, owner) {
                return None;
            }
            remove_exact_inner(&mut data, &layer, key, existing.generation);
            existing
        };
        owner.release_handle(&entry.effect);
        Some(scoped_value(&entry, layer))
    }

    /// Close one visibility scope and every descendant scope atomically.
    /// Registrations disappear before their effect handles are released, so
    /// no disposer can observe a half-closed layer or remove a later replacement.
    pub fn clear_scope_tree(&self, scope: &PluginScopeKey) -> Vec<ScopedRegistryValue<V>> {
        let removed = {
            let mut data = self.lock();
            let mut scopes = data
                .known_scopes
                .iter()
                .filter(|candidate| scope_is_descendant_or_same(&data.parents, candidate, scope))
                .cloned()
                .collect::<Vec<_>>();
            if !scopes.iter().any(|candidate| candidate == scope) {
                scopes.push(scope.clone());
            }
            scopes.sort();
            let mut removed = Vec::new();
            for current in &scopes {
                if let Some(layer) = data.overlays.remove(current) {
                    removed.extend(layer.entries.into_values().map(|entry| {
                        (
                            entry,
                            ScopedRegistryLayer::Scope {
                                scope: current.clone(),
                            },
                        )
                    }));
                }
                data.known_scopes.remove(current);
                data.parents.remove(current);
            }
            data.parents
                .retain(|child, parent| !scopes.contains(child) && !scopes.contains(parent));
            removed
        };

        removed
            .into_iter()
            .map(|(entry, layer)| {
                if let Some(owner) = entry.owner_scope.upgrade() {
                    owner.release_handle(&entry.effect);
                }
                scoped_value(&entry, layer)
            })
            .collect()
    }

    /// Resolve `key` for `scope`, applying global entries followed by ancestor
    /// overlays from farthest to nearest.
    pub fn resolve(
        &self,
        scope: Option<&PluginScopeKey>,
        key: &K,
    ) -> Option<ScopedRegistryValue<V>> {
        let data = self.lock();
        let mut resolved = data
            .global
            .entries
            .get(key)
            .map(|entry| scoped_value(entry, ScopedRegistryLayer::Global));
        for scope in scope_chain(&data, scope) {
            if let Some(entry) = data
                .overlays
                .get(scope)
                .and_then(|layer| layer.entries.get(key))
            {
                resolved = Some(scoped_value(
                    entry,
                    ScopedRegistryLayer::Scope {
                        scope: scope.clone(),
                    },
                ));
            }
        }
        resolved
    }

    /// Overlay the value of a matching key, rejecting an alias shared by two
    /// distinct visible keys even when they come from different layers.
    pub(crate) fn resolve_alias(
        &self,
        scope: Option<&PluginScopeKey>,
        alias: &str,
        fallback: Option<(&K, &V)>,
    ) -> Option<V> {
        let data = self.lock();
        let mut candidate = fallback;
        let overlays = scope_chain(&data, scope)
            .into_iter()
            .filter_map(|scope| data.overlays.get(scope));
        for layer in std::iter::once(&data.global).chain(overlays) {
            if let Some(key) = layer.aliases.unique_key(alias).ok()? {
                if candidate.is_some_and(|(previous, _)| previous != key) {
                    return None;
                }
                candidate = Some((key, &layer.entries[key].value));
            }
        }
        candidate.map(|(_, value)| value.clone())
    }

    /// Materialize the full map of entries visible from `scope`.
    pub fn visible(&self, scope: Option<&PluginScopeKey>) -> BTreeMap<K, ScopedRegistryValue<V>> {
        let data = self.lock();
        let mut visible = data
            .global
            .entries
            .iter()
            .map(|(key, entry)| {
                (
                    key.clone(),
                    scoped_value(entry, ScopedRegistryLayer::Global),
                )
            })
            .collect::<BTreeMap<_, _>>();
        for scope in scope_chain(&data, scope) {
            if let Some(layer) = data.overlays.get(scope) {
                for (key, entry) in &layer.entries {
                    visible.insert(
                        key.clone(),
                        scoped_value(
                            entry,
                            ScopedRegistryLayer::Scope {
                                scope: scope.clone(),
                            },
                        ),
                    );
                }
            }
        }
        visible
    }

    /// Return inspection descriptors for all global and scoped entries ordered by generation.
    pub fn inspect(&self) -> Vec<ScopedRegistryEntryDescriptor<K>> {
        let data = self.lock();
        let mut entries = data
            .global
            .entries
            .iter()
            .map(|(key, entry)| ScopedRegistryEntryDescriptor {
                key: key.clone(),
                owner: entry.owner.clone(),
                generation: entry.generation,
                layer: ScopedRegistryLayer::Global,
            })
            .collect::<Vec<_>>();
        for (scope, layer) in &data.overlays {
            entries.extend(layer.entries.iter().map(|(key, entry)| {
                ScopedRegistryEntryDescriptor {
                    key: key.clone(),
                    owner: entry.owner.clone(),
                    generation: entry.generation,
                    layer: ScopedRegistryLayer::Scope {
                        scope: scope.clone(),
                    },
                }
            }));
        }
        entries.sort_by_key(|entry| entry.generation);
        entries
    }

    /// Snapshot exact layers for one quiescent owner, preserving overlays
    /// that would be hidden by a different owner in a normal visible lookup.
    pub(crate) fn owned_entries(
        &self,
        owner: &PluginEffectScope,
    ) -> Vec<(K, ScopedRegistryValue<V>)> {
        let data = self.lock();
        let mut entries = Vec::new();
        for (key, entry) in &data.global.entries {
            if entry_owned_by(entry, owner) {
                entries.push((
                    key.clone(),
                    scoped_value(entry, ScopedRegistryLayer::Global),
                ));
            }
        }
        for (scope, layer) in &data.overlays {
            for (key, entry) in &layer.entries {
                if entry_owned_by(entry, owner) {
                    entries.push((
                        key.clone(),
                        scoped_value(
                            entry,
                            ScopedRegistryLayer::Scope {
                                scope: scope.clone(),
                            },
                        ),
                    ));
                }
            }
        }
        entries
    }

    /// Return the direct parent scope of `scope`, if configured.
    pub fn parent(&self, scope: &PluginScopeKey) -> Option<PluginScopeKey> {
        self.lock().parents.get(scope).cloned()
    }

    /// Set `parent` as the ancestor of `scope`, rejecting cycles.
    pub fn set_parent(
        &self,
        scope: PluginScopeKey,
        parent: PluginScopeKey,
    ) -> Result<(), ScopedRegistryError> {
        let mut data = self.lock();
        if would_cycle(&data, &scope, &parent) {
            return Err(ScopedRegistryError::ParentCycle { scope, parent });
        }
        data.known_scopes.insert(scope.clone());
        data.known_scopes.insert(parent.clone());
        data.parents.insert(scope, parent);
        Ok(())
    }

    /// Remove any configured parent link for `scope`, returning the previous parent.
    pub fn clear_parent(&self, scope: &PluginScopeKey) -> Option<PluginScopeKey> {
        let mut data = self.lock();
        let parent = data.parents.remove(scope);
        if !data.overlays.contains_key(scope) && !data.parents.values().any(|value| value == scope)
        {
            data.known_scopes.remove(scope);
        }
        parent
    }

    /// Return the number of active non-empty scope overlay layers.
    pub fn overlay_count(&self) -> usize {
        self.lock().overlays.len()
    }

    fn remove_exact(&self, layer: &ScopedRegistryLayer, key: &K, generation: u64) -> bool {
        remove_exact_inner(&mut self.lock(), layer, key, generation)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RegistryData<K, V>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Handle representing one live entry in a [`ScopedRegistry`] that can be
/// explicitly disposed before its owning [`PluginEffectScope`] closes.
pub struct ScopedRegistryRegistration<K, V> {
    registry: Weak<Mutex<RegistryData<K, V>>>,
    key: K,
    layer: ScopedRegistryLayer,
    generation: u64,
    owner: Weak<PluginEffectScope>,
    effect: PluginEffectHandle,
}

impl<K, V> std::fmt::Debug for ScopedRegistryRegistration<K, V>
where
    K: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopedRegistryRegistration")
            .field("key", &self.key)
            .field("layer", &self.layer)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl<K, V> ScopedRegistryRegistration<K, V>
where
    K: Clone + Ord,
{
    /// Return the unique generation number of this registration.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Remove this exact registration from the registry and release its effect handle.
    pub async fn dispose(self) -> Result<(), ScopedRegistryError> {
        if let Some(registry) = self.registry.upgrade() {
            let mut data = registry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            remove_exact_inner(&mut data, &self.layer, &self.key, self.generation);
        }
        if let Some(owner) = self.owner.upgrade() {
            owner.release_handle(&self.effect);
        }
        Ok(())
    }
}

fn entry_owned_by<V>(entry: &Entry<V>, owner: &PluginEffectScope) -> bool {
    std::ptr::eq(entry.owner_scope.as_ptr(), owner)
}

fn scoped_value<V: Clone>(entry: &Entry<V>, layer: ScopedRegistryLayer) -> ScopedRegistryValue<V> {
    ScopedRegistryValue {
        owner: entry.owner.clone(),
        generation: entry.generation,
        layer,
        value: entry.value.clone(),
    }
}

fn entry_for_layer<'a, K, V>(
    data: &'a RegistryData<K, V>,
    layer: &ScopedRegistryLayer,
    key: &K,
) -> Option<&'a Entry<V>>
where
    K: Ord,
{
    match layer {
        ScopedRegistryLayer::Global => data.global.entries.get(key),
        ScopedRegistryLayer::Scope { scope } => data.overlays.get(scope)?.entries.get(key),
    }
}

fn insert_entry<K, V>(
    data: &mut RegistryData<K, V>,
    layer: &ScopedRegistryLayer,
    key: K,
    entry: Entry<V>,
) where
    K: Clone + Ord,
{
    let alias_for_key = data.alias_for_key;
    let layer = match layer {
        ScopedRegistryLayer::Global => &mut data.global,
        ScopedRegistryLayer::Scope { scope } => {
            data.known_scopes.insert(scope.clone());
            data.overlays.entry(scope.clone()).or_default()
        }
    };
    if let Some(alias) = alias_for_key {
        layer.aliases.insert(alias(&key), key.clone());
    }
    layer.entries.insert(key, entry);
}

fn scope_is_descendant_or_same(
    parents: &BTreeMap<PluginScopeKey, PluginScopeKey>,
    candidate: &PluginScopeKey,
    ancestor: &PluginScopeKey,
) -> bool {
    if candidate == ancestor {
        return true;
    }
    let mut cursor = candidate;
    let mut seen = BTreeSet::new();
    while let Some(parent) = parents.get(cursor) {
        if !seen.insert(cursor.clone()) {
            return false;
        }
        if parent == ancestor {
            return true;
        }
        cursor = parent;
    }
    false
}

fn remove_exact_inner<K, V>(
    data: &mut RegistryData<K, V>,
    layer: &ScopedRegistryLayer,
    key: &K,
    generation: u64,
) -> bool
where
    K: Clone + Ord,
{
    let entries = match layer {
        ScopedRegistryLayer::Global => Some(&mut data.global),
        ScopedRegistryLayer::Scope { scope } => data.overlays.get_mut(scope),
    };
    let Some(entries) = entries else {
        return false;
    };
    if !entries
        .entries
        .get(key)
        .is_some_and(|entry| entry.generation == generation)
    {
        return false;
    }
    entries.entries.remove(key);
    if let Some(alias) = data.alias_for_key {
        entries.aliases.remove(&alias(key), key);
    }
    if entries.entries.is_empty()
        && let ScopedRegistryLayer::Scope { scope } = layer
    {
        data.overlays.remove(scope);
    }
    true
}

fn scope_chain<'a, K, V>(
    data: &'a RegistryData<K, V>,
    scope: Option<&'a PluginScopeKey>,
) -> Vec<&'a PluginScopeKey> {
    let Some(scope) = scope.filter(|scope| data.known_scopes.contains(*scope)) else {
        return Vec::new();
    };
    let mut chain = Vec::new();
    let mut current = Some(scope);
    let mut seen = BTreeSet::new();
    while let Some(scope) = current {
        if !seen.insert(scope) {
            break;
        }
        chain.push(scope);
        current = data.parents.get(scope);
    }
    chain.reverse();
    chain
}

fn would_cycle<K, V>(
    data: &RegistryData<K, V>,
    scope: &PluginScopeKey,
    parent: &PluginScopeKey,
) -> bool {
    if scope == parent {
        return true;
    }
    let mut current = Some(parent);
    let mut seen = BTreeSet::new();
    while let Some(candidate) = current {
        if candidate == scope || !seen.insert(candidate) {
            return true;
        }
        current = data.parents.get(candidate);
    }
    false
}
