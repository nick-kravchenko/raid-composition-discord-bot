//! Calls to the backend's internal API. The backend owns all data; the bot only reports.
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

const TIMEOUT: Duration = Duration::from_secs(10);
const ATTEMPTS: u32 = 6;
const FIRST_BACKOFF: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerReport {
    pub name: String,
    pub icon: Option<String>,
    pub bot_present: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MemberReport {
    pub user_id: String,
    pub username: Option<String>,
    pub global_name: Option<String>,
    pub avatar: Option<String>,
    pub bot: bool,
    pub nick: Option<String>,
    pub guild_avatar: Option<String>,
    pub joined_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncChunk {
    pub sync_id: Uuid,
    pub complete: bool,
    pub members: Vec<MemberReport>,
}

#[derive(Debug)]
pub enum BackendError {
    /// The backend rejected the request; retrying will not help.
    Rejected(u16),
    /// Every attempt failed on the network or with a server error.
    Unavailable(String),
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(status) => {
                write!(formatter, "backend rejected the request with {status}")
            }
            Self::Unavailable(reason) => write!(formatter, "backend unavailable: {reason}"),
        }
    }
}

/// What the sync logic needs from the backend; a trait so tests can record calls.
pub trait Backend: Send + Sync {
    fn put_server(
        &self,
        guild_id: u64,
        report: &ServerReport,
    ) -> impl Future<Output = Result<(), BackendError>> + Send;
    fn sync_chunk(
        &self,
        guild_id: u64,
        chunk: &SyncChunk,
    ) -> impl Future<Output = Result<(), BackendError>> + Send;
    fn put_member(
        &self,
        guild_id: u64,
        member: &MemberReport,
    ) -> impl Future<Output = Result<(), BackendError>> + Send;
    fn delete_member(
        &self,
        guild_id: u64,
        user_id: u64,
    ) -> impl Future<Output = Result<(), BackendError>> + Send;
}

#[derive(Clone)]
pub struct BackendClient {
    http: reqwest::Client,
    base_url: String,
    token: String,
}

impl BackendClient {
    pub fn new(base_url: &str, token: &str) -> Self {
        Self {
            http: reqwest::Client::builder()
                .user_agent("raid-composition-discord-bot/0.1")
                .timeout(TIMEOUT)
                .build()
                .expect("HTTP client builds"),
            base_url: base_url.trim_end_matches('/').to_string(),
            token: token.to_string(),
        }
    }

    async fn send<T: Serialize + ?Sized>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&T>,
    ) -> Result<(), BackendError> {
        let url = format!("{}/internal/v1/discord{path}", self.base_url);
        let mut backoff = FIRST_BACKOFF;
        let mut last_error = String::new();
        for attempt in 1..=ATTEMPTS {
            let mut request = self
                .http
                .request(method.clone(), &url)
                .bearer_auth(&self.token);
            if let Some(body) = body {
                request = request.json(body);
            }
            match request.send().await {
                Ok(response) if response.status().is_success() => return Ok(()),
                Ok(response) if response.status().is_client_error() => {
                    log::warn!("{method} {path} rejected with {}", response.status());
                    return Err(BackendError::Rejected(response.status().as_u16()));
                }
                Ok(response) => last_error = format!("status {}", response.status()),
                Err(error) => last_error = error.without_url().to_string(),
            }
            if attempt < ATTEMPTS {
                log::debug!("{method} {path} attempt {attempt} failed: {last_error}");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
        log::warn!("{method} {path} gave up: {last_error}");
        Err(BackendError::Unavailable(last_error))
    }
}

impl Backend for BackendClient {
    async fn put_server(&self, guild_id: u64, report: &ServerReport) -> Result<(), BackendError> {
        self.send(
            reqwest::Method::PUT,
            &format!("/servers/{guild_id}"),
            Some(report),
        )
        .await
    }

    async fn sync_chunk(&self, guild_id: u64, chunk: &SyncChunk) -> Result<(), BackendError> {
        self.send(
            reqwest::Method::POST,
            &format!("/servers/{guild_id}/members/sync"),
            Some(chunk),
        )
        .await
    }

    async fn put_member(&self, guild_id: u64, member: &MemberReport) -> Result<(), BackendError> {
        self.send(
            reqwest::Method::PUT,
            &format!("/servers/{guild_id}/members/{}", member.user_id),
            Some(member),
        )
        .await
    }

    async fn delete_member(&self, guild_id: u64, user_id: u64) -> Result<(), BackendError> {
        self.send::<()>(
            reqwest::Method::DELETE,
            &format!("/servers/{guild_id}/members/{user_id}"),
            None,
        )
        .await
    }
}

#[cfg(test)]
mod contract_tests {
    use super::*;

    fn member(id: &str, nick: Option<&str>) -> MemberReport {
        MemberReport {
            user_id: id.to_string(),
            username: Some(format!("user{id}")),
            global_name: Some(format!("Global {id}")),
            avatar: None,
            bot: false,
            nick: nick.map(str::to_string),
            guild_avatar: None,
            joined_at: Some(Utc::now()),
        }
    }

    /// Runs against a live backend: `BACKEND_INTERNAL_URL`, `INTERNAL_API_TOKEN` and
    /// `CONTRACT_GUILD_ID` (a server the test may write to) must be set.
    #[tokio::test]
    #[ignore = "needs a running backend"]
    async fn contract_every_call_is_accepted_by_the_backend() {
        let url = std::env::var("BACKEND_INTERNAL_URL").expect("BACKEND_INTERNAL_URL");
        let token = std::env::var("INTERNAL_API_TOKEN").expect("INTERNAL_API_TOKEN");
        let guild_id: u64 = std::env::var("CONTRACT_GUILD_ID")
            .expect("CONTRACT_GUILD_ID")
            .parse()
            .unwrap();
        let client = BackendClient::new(&url, &token);

        client
            .put_server(
                guild_id,
                &ServerReport {
                    name: "Contract".to_string(),
                    icon: None,
                    bot_present: true,
                },
            )
            .await
            .unwrap();
        let sync_id = Uuid::new_v4();
        client
            .sync_chunk(
                guild_id,
                &SyncChunk {
                    sync_id,
                    complete: false,
                    members: vec![member("1000000000000000001", Some("Roomba"))],
                },
            )
            .await
            .unwrap();
        client
            .sync_chunk(
                guild_id,
                &SyncChunk {
                    sync_id,
                    complete: true,
                    members: vec![member("1000000000000000002", None)],
                },
            )
            .await
            .unwrap();
        client
            .put_member(guild_id, &member("1000000000000000003", Some("Late")))
            .await
            .unwrap();
        client
            .delete_member(guild_id, 1000000000000000002)
            .await
            .unwrap();

        let wrong = BackendClient::new(&url, "wrong-token-wrong-token-wrong-token");
        assert!(matches!(
            wrong
                .put_member(guild_id, &member("1000000000000000004", None))
                .await,
            Err(BackendError::Rejected(401))
        ));
    }
}
