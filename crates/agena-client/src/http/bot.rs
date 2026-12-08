//! Bot profile and bot-session HTTP endpoints on `AgenaClient`.

use super::{AgenaClient, ClientError};
use agena_api::bot::*;
use uuid::Uuid;

impl AgenaClient {
    /// Resolve the server's oldest active Bot. Never selects by title or a local session ID.
    pub async fn ensure_bot_session(&self) -> Result<BotSession, ClientError> {
        let response = self
            .send_request(
                reqwest::Method::POST,
                self.endpoint("/api/v1/bot/session"),
                None,
                None,
            )
            .await?;
        self.parse_json(response).await
    }
    /// Lists configured bot profiles, optionally including archived bots.
    pub async fn list_bots(&self, include_archived: bool) -> Result<BotList, ClientError> {
        let response = self
            .send_request(
                reqwest::Method::GET,
                self.endpoint(&format!("/api/v1/bots?include_archived={include_archived}")),
                None,
                None,
            )
            .await?;
        self.parse_json(response).await
    }
    /// Creates a new bot profile.
    pub async fn create_bot(&self, request: &BotCreate) -> Result<BotProfile, ClientError> {
        let body = serde_json::json!(request);
        let response = self
            .send_request(
                reqwest::Method::POST,
                self.endpoint("/api/v1/bots"),
                Some(&body),
                None,
            )
            .await?;
        self.parse_json(response).await
    }
    /// Fetches a single bot profile by its UUID.
    pub async fn get_bot(&self, id: Uuid) -> Result<BotProfile, ClientError> {
        let response = self
            .send_request(
                reqwest::Method::GET,
                self.endpoint(&format!("/api/v1/bots/{id}")),
                None,
                None,
            )
            .await?;
        self.parse_json(response).await
    }
    /// Updates an existing bot profile by its UUID.
    pub async fn update_bot(
        &self,
        id: Uuid,
        request: &BotUpdate,
    ) -> Result<BotProfile, ClientError> {
        let body = serde_json::json!(request);
        let response = self
            .send_request(
                reqwest::Method::PUT,
                self.endpoint(&format!("/api/v1/bots/{id}")),
                Some(&body),
                None,
            )
            .await?;
        self.parse_json(response).await
    }
    /// Archives or unarchives a bot profile by its UUID.
    pub async fn archive_bot(
        &self,
        id: Uuid,
        request: &BotArchive,
    ) -> Result<BotProfile, ClientError> {
        let body = serde_json::json!(request);
        let response = self
            .send_request(
                reqwest::Method::POST,
                self.endpoint(&format!("/api/v1/bots/{id}/archive")),
                Some(&body),
                None,
            )
            .await?;
        self.parse_json(response).await
    }
    /// Open the Bot's one local conversation. A title only applies when it is created.
    pub async fn create_bot_conversation(
        &self,
        id: Uuid,
        title: Option<String>,
    ) -> Result<BotSession, ClientError> {
        let body = match title {
            Some(title) => serde_json::json!({ "title": title }),
            None => serde_json::json!({}),
        };
        let response = self
            .send_request(
                reqwest::Method::POST,
                self.endpoint(&format!("/api/v1/bots/{id}/sessions")),
                Some(&body),
                None,
            )
            .await?;
        self.parse_json(response).await
    }
    /// Ensures the named bot's local session exists and returns its binding.
    pub async fn ensure_named_bot_session(&self, id: Uuid) -> Result<BotSession, ClientError> {
        let response = self
            .send_request(
                reqwest::Method::POST,
                self.endpoint(&format!("/api/v1/bots/{id}/session")),
                None,
                None,
            )
            .await?;
        self.parse_json(response).await
    }
}
