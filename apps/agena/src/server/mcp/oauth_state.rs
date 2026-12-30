//! MCP OAuth signing key, token/code stores, and runtime persistence.

use super::*;

#[derive(Clone)]
pub(super) struct OAuthSigningKey {
    pub(super) signing_key: Arc<SigningKey>,
    pub(super) kid: String,
}

impl OAuthSigningKey {
    pub(super) fn generate() -> Result<Self, String> {
        let mut secret = [0u8; ed25519_dalek::SECRET_KEY_LENGTH];
        getrandom::fill(&mut secret)
            .map_err(|error| format!("MCP OAuth signing key generation failed: {error}"))?;
        Self::from_secret_key(secret)
    }

    pub(super) fn from_secret_key(
        secret_key: [u8; ed25519_dalek::SECRET_KEY_LENGTH],
    ) -> Result<Self, String> {
        let signing_key = SigningKey::from_bytes(&secret_key);
        let kid = URL_SAFE_NO_PAD.encode(Sha256::digest(signing_key.verifying_key().as_bytes()));
        Ok(Self {
            signing_key: Arc::new(signing_key),
            kid,
        })
    }

    pub(super) fn secret_key_b64(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.signing_key.to_bytes())
    }

    pub(super) fn encoding_key(&self) -> Result<EncodingKey, String> {
        use ed25519_dalek::pkcs8::EncodePrivateKey;

        let der = self
            .signing_key
            .to_pkcs8_der()
            .map_err(|error| format!("failed to encode MCP OAuth signing key: {error}"))?;
        Ok(EncodingKey::from_ed_der(der.as_bytes()))
    }

    pub(super) fn decoding_key(&self) -> DecodingKey {
        DecodingKey::from_ed_components(
            URL_SAFE_NO_PAD
                .encode(self.signing_key.verifying_key().as_bytes())
                .as_str(),
        )
        .expect("MCP OAuth public signing key must be valid")
    }

    pub(super) fn jwks(&self) -> serde_json::Value {
        serde_json::json!({
            "keys": [{
                "kty": "OKP",
                "crv": "Ed25519",
                "x": URL_SAFE_NO_PAD.encode(self.signing_key.verifying_key().as_bytes()),
                "use": "sig",
                "alg": "EdDSA",
                "kid": self.kid,
            }]
        })
    }
}

pub(super) async fn load_or_create_oauth_signing_key(
    store: agena_secret_store::FileSecretStore,
) -> Result<OAuthSigningKey, String> {
    tokio::task::spawn_blocking(move || {
        use agena_secret_store::SecretStore;
        if let Some(encoded) = store
            .get_secret("signing-key")
            .map_err(|error| error.to_string())?
        {
            return decode_persisted_signing_key(&encoded);
        }
        let candidate = OAuthSigningKey::generate()?;
        let encoded = store
            .get_or_insert_secret("signing-key", &candidate.secret_key_b64())
            .map_err(|error| error.to_string())?;
        decode_persisted_signing_key(&encoded)
    })
    .await
    .map_err(|_| "MCP signing-key storage worker failed".to_owned())?
}

pub(super) fn decode_persisted_signing_key(value: &str) -> Result<OAuthSigningKey, String> {
    let bytes = URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|error| format!("invalid persisted MCP OAuth signing key: {error}"))?;
    let secret_key: [u8; ed25519_dalek::SECRET_KEY_LENGTH] = bytes
        .try_into()
        .map_err(|_| "invalid persisted MCP OAuth signing key length".to_owned())?;
    OAuthSigningKey::from_secret_key(secret_key)
}

#[derive(Debug, Clone)]
pub(super) struct AuthorizationCodeRecord {
    pub(super) client_id: String,
    pub(super) redirect_uri: String,
    pub(super) issuer: String,
    pub(super) resource: String,
    pub(super) scope: String,
    pub(super) code_challenge: String,
    pub(super) expires_at: Instant,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RefreshTokenRecord {
    pub(super) client_id: String,
    pub(super) issuer: String,
    pub(super) resource: String,
    pub(super) scope: String,
    pub(super) expires_at: u64,
    pub(super) family_id: String,
    pub(super) used: bool,
    pub(super) revoked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PersistedOAuthRuntime {
    pub(super) refresh_tokens: HashMap<String, RefreshTokenRecord>,
    pub(super) revoked_jti: HashMap<String, u64>,
    pub(super) clients: Vec<RegisteredClient>,
    pub(super) token_generation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct AccessTokenClaims {
    pub(super) iss: String,
    pub(super) sub: String,
    pub(super) aud: String,
    pub(super) resource: String,
    pub(super) scope: String,
    pub(super) iat: u64,
    pub(super) nbf: u64,
    pub(super) exp: u64,
    pub(super) jti: String,
    pub(super) generation: String,
}

/// Short-lived in-memory cache of a just-completed refresh rotation (never
/// persisted to disk) so transient network retries or concurrent refreshes
/// within `REFRESH_TOKEN_REUSE_GRACE` receive the same replacement tokens
/// instead of triggering false-positive family revocation.
#[derive(Clone)]
pub(super) struct RecentRefreshRotation {
    pub(super) family_id: String,
    pub(super) client_id: String,
    pub(super) issuer: String,
    pub(super) resource: String,
    pub(super) scope: String,
    pub(super) response: TokenResponse,
    pub(super) expires_at: Instant,
}

pub(super) struct OAuthState {
    pub(super) cimd_clients: DashMap<String, CachedCimdClient>,
    pub(super) registered_clients: DashMap<String, RegisteredClient>,
    pub(super) authorization_codes: DashMap<String, AuthorizationCodeRecord>,
    pub(super) refresh_tokens: DashMap<String, RefreshTokenRecord>,
    pub(super) recent_rotations: DashMap<String, RecentRefreshRotation>,
    pub(super) refresh_reuse_grace: Duration,
    pub(super) revoked_jti: DashMap<String, u64>,
    pub(super) registration_lock: tokio::sync::Mutex<()>,
    pub(super) authorization_lock: tokio::sync::Mutex<()>,
    pub(super) cimd_fetch_lock: tokio::sync::Mutex<()>,
    pub(super) refresh_rotation_lock: tokio::sync::Mutex<()>,
    pub(super) persist_lock: tokio::sync::Mutex<()>,
    pub(super) last_purge_unix: AtomicU64,
    pub(super) signing_key: OAuthSigningKey,
    pub(super) token_generation: RwLock<String>,
    pub(super) database: Option<Arc<ServerStateDb>>,
}

impl OAuthState {
    pub(super) fn new(
        signing_key: OAuthSigningKey,
        database: Option<Arc<ServerStateDb>>,
        persisted: Option<PersistedOAuthRuntime>,
    ) -> Self {
        let token_generation = persisted
            .as_ref()
            .map(|runtime| runtime.token_generation.clone())
            .unwrap_or_else(crate::server::issue_token);
        let state = Self {
            cimd_clients: DashMap::new(),
            registered_clients: DashMap::new(),
            authorization_codes: DashMap::new(),
            refresh_tokens: DashMap::new(),
            recent_rotations: DashMap::new(),
            refresh_reuse_grace: REFRESH_TOKEN_REUSE_GRACE,
            revoked_jti: DashMap::new(),
            registration_lock: tokio::sync::Mutex::new(()),
            authorization_lock: tokio::sync::Mutex::new(()),
            cimd_fetch_lock: tokio::sync::Mutex::new(()),
            refresh_rotation_lock: tokio::sync::Mutex::new(()),
            persist_lock: tokio::sync::Mutex::new(()),
            last_purge_unix: AtomicU64::new(0),
            signing_key,
            token_generation: RwLock::new(token_generation),
            database,
        };
        if let Some(persisted) = persisted {
            for (token, record) in persisted.refresh_tokens {
                state.refresh_tokens.insert(token, record);
            }
            for (jti, expires_at) in persisted.revoked_jti {
                state.revoked_jti.insert(jti, expires_at);
            }
            for client in persisted.clients {
                state
                    .registered_clients
                    .insert(client.client_id.clone(), client);
            }
        }
        state
    }

    pub(super) async fn persist(&self) -> Result<(), String> {
        let Some(database) = self.database.as_ref() else {
            return Ok(());
        };
        // Snapshot and write under one lock so concurrent token/revocation
        // updates cannot overwrite newer persisted state.
        let _persist_guard = self.persist_lock.lock().await;
        let refresh_tokens = self
            .refresh_tokens
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect();
        let revoked_jti = self
            .revoked_jti
            .iter()
            .map(|entry| (entry.key().clone(), *entry.value()))
            .collect();
        let clients = self
            .registered_clients
            .iter()
            .map(|entry| entry.value().clone())
            .collect();
        let token_generation = self
            .token_generation
            .read()
            .expect("MCP token generation lock poisoned")
            .clone();
        database
            .set_json(
                KV_KEY_MCP_OAUTH_RUNTIME,
                PersistedOAuthRuntime {
                    refresh_tokens,
                    revoked_jti,
                    clients,
                    token_generation,
                },
            )
            .await
    }

    pub(super) async fn clear_runtime(&self) -> Result<(), String> {
        // A JWT does not depend on the refresh-token map. Advance a persisted
        // generation so a password change or disable/re-enable invalidates all
        // previously signed tokens, including across process restarts.
        *self
            .token_generation
            .write()
            .expect("MCP token generation lock poisoned") = crate::server::issue_token();
        self.cimd_clients.clear();
        self.registered_clients.clear();
        self.authorization_codes.clear();
        self.refresh_tokens.clear();
        self.recent_rotations.clear();
        self.revoked_jti.clear();
        self.persist().await
    }

    pub(super) fn current_token_generation(&self) -> String {
        self.token_generation
            .read()
            .expect("MCP token generation lock poisoned")
            .clone()
    }

    pub(super) async fn revoke_refresh_token_family(
        &self,
        token: &str,
        client_id: Option<&str>,
    ) -> bool {
        let _rotation_guard = self.refresh_rotation_lock.lock().await;
        let family_id = self
            .refresh_tokens
            .get(&refresh_token_fingerprint(token))
            .filter(|record| client_id.is_none_or(|client_id| client_id == record.client_id))
            .map(|record| record.family_id.clone());
        // Drop the DashMap reference before iterating mutably: it may lock the
        // same shard, including the record being revoked.
        let mut changed = false;
        if let Some(family_id) = family_id {
            self.evict_recent_rotations_for_family(&family_id);
            for mut entry in self.refresh_tokens.iter_mut() {
                if entry.family_id == family_id && !entry.revoked {
                    entry.revoked = true;
                    changed = true;
                }
            }
        }
        changed
    }

    pub(super) fn evict_recent_rotations_for_family(&self, family_id: &str) {
        self.recent_rotations
            .retain(|_, entry| entry.family_id != family_id);
    }

    pub(super) fn purge_expired(&self) {
        let now = Instant::now();
        let now_unix = unix_timestamp();
        self.last_purge_unix.store(now_unix, Ordering::Relaxed);
        self.authorization_codes
            .retain(|_, record| record.expires_at > now);
        self.recent_rotations
            .retain(|_, record| record.expires_at > now);
        self.refresh_tokens
            .retain(|_, record| record.expires_at > now_unix);
        self.revoked_jti
            .retain(|_, expires_at| *expires_at > now_unix);

        // Bound retained historical `used` refresh-token records per family so
        // long-lived MCP connections do not bloat SQLite or hit the hard cap.
        let mut used_by_family: HashMap<String, Vec<(u64, String)>> = HashMap::new();
        for entry in self.refresh_tokens.iter() {
            if entry.used && !entry.revoked {
                used_by_family
                    .entry(entry.family_id.clone())
                    .or_default()
                    .push((entry.expires_at, entry.key().clone()));
            }
        }
        let mut to_remove = Vec::new();
        for (_, mut entries) in used_by_family {
            if entries.len() > MAX_RETAINED_USED_REFRESH_TOKENS_PER_FAMILY {
                entries.sort_unstable_by_key(|(expires_at, _)| *expires_at);
                let excess = entries.len() - MAX_RETAINED_USED_REFRESH_TOKENS_PER_FAMILY;
                for (_, key) in entries.into_iter().take(excess) {
                    to_remove.push(key);
                }
            }
        }
        for key in to_remove {
            self.refresh_tokens.remove(&key);
        }

        // If the total table is still near capacity, evict the oldest revoked
        // or consumed historical records first so active families can still
        // rotate cleanly.
        if self.refresh_tokens.len() >= MAX_REFRESH_TOKEN_RECORDS {
            let mut evictable: Vec<(bool, u64, String)> = self
                .refresh_tokens
                .iter()
                .filter(|entry| entry.revoked || entry.used)
                .map(|entry| (!entry.revoked, entry.expires_at, entry.key().clone()))
                .collect();
            evictable.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            let target = MAX_REFRESH_TOKEN_RECORDS.saturating_sub(1);
            let need = self.refresh_tokens.len().saturating_sub(target);
            for (_, _, key) in evictable.into_iter().take(need) {
                self.refresh_tokens.remove(&key);
            }
        }
    }

    pub(super) fn purge_expired_if_due(&self) {
        let now_unix = unix_timestamp();
        let last = self.last_purge_unix.load(Ordering::Relaxed);
        if now_unix.saturating_sub(last) < OAUTH_PURGE_INTERVAL_SECS {
            return;
        }
        if self
            .last_purge_unix
            .compare_exchange(last, now_unix, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            self.purge_expired();
        }
    }

    pub(super) fn issue_tokens(
        &self,
        client_id: &str,
        issuer: &str,
        resource: &str,
        access_scope: &str,
        rotating_refresh: Option<&RefreshTokenRecord>,
    ) -> Result<TokenResponse, String> {
        // RFC 6749 section 6 keeps a replacement refresh token at its
        // original scope even when the new access token is narrower.
        let refresh_scope = rotating_refresh
            .map(|record| record.scope.as_str())
            .or_else(|| scope_contains(access_scope, OFFLINE_ACCESS_SCOPE).then_some(access_scope));
        if refresh_scope.is_some() {
            self.purge_expired();
            if self.refresh_tokens.len() >= MAX_REFRESH_TOKEN_RECORDS {
                return Err("the MCP OAuth refresh-token limit has been reached".to_owned());
            }
        }
        let issued_at = unix_timestamp();
        let claims = AccessTokenClaims {
            iss: issuer.to_owned(),
            sub: client_id.to_owned(),
            aud: resource.to_owned(),
            resource: resource.to_owned(),
            scope: access_scope.to_owned(),
            iat: issued_at,
            nbf: issued_at,
            exp: issued_at + ACCESS_TOKEN_TTL.as_secs(),
            jti: crate::server::issue_token(),
            generation: self.current_token_generation(),
        };
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(self.signing_key.kid.clone());
        let encoding_key = self.signing_key.encoding_key()?;
        let access_token = encode(&header, &claims, &encoding_key)
            .map_err(|error| format!("failed to sign MCP OAuth access token: {error}"))?;
        let refresh_token = if let Some(refresh_scope) = refresh_scope {
            let refresh_token = crate::server::issue_token();
            let family_id = rotating_refresh
                .map(|record| record.family_id.clone())
                .unwrap_or_else(crate::server::issue_token);
            self.refresh_tokens.insert(
                refresh_token_fingerprint(refresh_token.as_str()),
                RefreshTokenRecord {
                    client_id: client_id.to_owned(),
                    issuer: issuer.to_owned(),
                    resource: resource.to_owned(),
                    scope: refresh_scope.to_owned(),
                    expires_at: issued_at + REFRESH_TOKEN_TTL.as_secs(),
                    family_id,
                    used: false,
                    revoked: false,
                },
            );
            Some(refresh_token)
        } else {
            None
        };
        Ok(TokenResponse {
            access_token,
            token_type: "Bearer",
            expires_in: ACCESS_TOKEN_TTL.as_secs(),
            refresh_token,
            scope: access_scope.to_owned(),
        })
    }

    pub(super) fn validate_access_token(&self, token: &str, issuer: &str, resource: &str) -> bool {
        self.purge_expired_if_due();
        let Ok(header) = jsonwebtoken::decode_header(token) else {
            return false;
        };
        if header.alg != Algorithm::EdDSA
            || header.kid.as_deref() != Some(self.signing_key.kid.as_str())
        {
            return false;
        }
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_issuer(&[issuer]);
        validation.set_audience(&[resource]);
        validation.set_required_spec_claims(&["exp", "nbf", "iss", "sub", "aud"]);
        validation.validate_nbf = true;
        validation.leeway = 5;
        let Ok(token_data) =
            decode::<AccessTokenClaims>(token, &self.signing_key.decoding_key(), &validation)
        else {
            return false;
        };
        let claims = token_data.claims;
        let now = unix_timestamp();
        claims.resource == resource
            && claims.generation
                == *self
                    .token_generation
                    .read()
                    .expect("MCP token generation lock poisoned")
            && !claims.jti.is_empty()
            && claims.iat <= now.saturating_add(5)
            && scope_contains(claims.scope.as_str(), MCP_SCOPE)
            && !self.revoked_jti.contains_key(claims.jti.as_str())
    }

    pub(super) fn verified_access_token_claims(&self, token: &str) -> Option<AccessTokenClaims> {
        let untrusted = jsonwebtoken::dangerous::insecure_decode::<AccessTokenClaims>(token)
            .ok()?
            .claims;
        self.validate_access_token(token, untrusted.iss.as_str(), untrusted.resource.as_str())
            .then_some(untrusted)
    }
}
