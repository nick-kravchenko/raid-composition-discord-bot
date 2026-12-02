use std::{env, fmt, time::Duration};

#[derive(Clone)]
pub struct Config {
    pub discord_bot_token: String,
    pub backend_internal_url: String,
    /// Shared with the backend: sent on every call to it, and required on calls from it.
    pub internal_api_token: String,
    pub internal_port: u16,
    pub full_sync_interval: Duration,
}

impl fmt::Debug for Config {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Config")
            .field("discord_bot_token", &"***")
            .field("backend_internal_url", &self.backend_internal_url)
            .field("internal_api_token", &"***")
            .field("internal_port", &self.internal_port)
            .field("full_sync_interval", &self.full_sync_interval)
            .finish()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ConfigError {
    Missing(&'static str),
    Invalid(&'static str, String),
    WeakSecret(&'static str),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(name) => {
                write!(formatter, "required environment variable {name} is missing")
            }
            Self::Invalid(name, value) => {
                write!(
                    formatter,
                    "environment variable {name} is invalid: {value:?}"
                )
            }
            Self::WeakSecret(name) => {
                write!(
                    formatter,
                    "environment variable {name} must be at least 32 bytes"
                )
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// The backend refuses anything shorter, so fail here rather than on every call.
const MIN_INTERNAL_TOKEN_BYTES: usize = 32;
/// A full sync pages through every member; more often than this only burns rate limit.
const MIN_FULL_SYNC_SECS: u64 = 300;

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_source(|name| env::var(name).ok())
    }

    pub fn from_source(get: impl Fn(&'static str) -> Option<String>) -> Result<Self, ConfigError> {
        let required = |name: &'static str| {
            get(name)
                .filter(|value| !value.trim().is_empty())
                .ok_or(ConfigError::Missing(name))
        };

        let internal_api_token = required("INTERNAL_API_TOKEN")?;
        if internal_api_token.len() < MIN_INTERNAL_TOKEN_BYTES {
            return Err(ConfigError::WeakSecret("INTERNAL_API_TOKEN"));
        }

        let backend_internal_url = get("BACKEND_INTERNAL_URL")
            .unwrap_or_else(|| "http://raid-composition-backend:8001".to_string());
        if !(backend_internal_url.starts_with("http://")
            || backend_internal_url.starts_with("https://"))
        {
            return Err(ConfigError::Invalid(
                "BACKEND_INTERNAL_URL",
                backend_internal_url,
            ));
        }

        let internal_port = match get("INTERNAL_PORT") {
            None => 8090,
            Some(value) => value
                .parse::<u16>()
                .ok()
                .filter(|port| *port != 0)
                .ok_or(ConfigError::Invalid("INTERNAL_PORT", value))?,
        };

        let full_sync_secs = match get("FULL_SYNC_INTERVAL_SECS") {
            None => 21_600,
            Some(value) => value
                .parse::<u64>()
                .map_err(|_| ConfigError::Invalid("FULL_SYNC_INTERVAL_SECS", value))?,
        };

        Ok(Self {
            discord_bot_token: required("DISCORD_BOT_TOKEN")?,
            backend_internal_url: backend_internal_url.trim_end_matches('/').to_string(),
            internal_api_token,
            internal_port,
            full_sync_interval: Duration::from_secs(full_sync_secs.max(MIN_FULL_SYNC_SECS)),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn env() -> HashMap<&'static str, String> {
        HashMap::from([
            ("DISCORD_BOT_TOKEN", "bot-token".to_string()),
            (
                "INTERNAL_API_TOKEN",
                "internal-token-at-least-32-bytes-long".to_string(),
            ),
        ])
    }

    fn load(env: &HashMap<&'static str, String>) -> Result<Config, ConfigError> {
        Config::from_source(|name| env.get(name).cloned())
    }

    #[test]
    fn defaults_point_at_the_cluster_backend() {
        let config = load(&env()).unwrap();
        assert_eq!(
            config.backend_internal_url,
            "http://raid-composition-backend:8001"
        );
        assert_eq!(config.internal_port, 8090);
        assert_eq!(config.full_sync_interval, Duration::from_secs(21_600));
    }

    #[test]
    fn rejects_missing_or_weak_secrets() {
        let mut values = env();
        values.remove("DISCORD_BOT_TOKEN");
        assert_eq!(
            load(&values).unwrap_err(),
            ConfigError::Missing("DISCORD_BOT_TOKEN")
        );

        let mut values = env();
        values.insert("INTERNAL_API_TOKEN", "short".to_string());
        assert_eq!(
            load(&values).unwrap_err(),
            ConfigError::WeakSecret("INTERNAL_API_TOKEN")
        );
    }

    #[test]
    fn clamps_the_sync_interval_and_trims_the_url() {
        let mut values = env();
        values.insert("FULL_SYNC_INTERVAL_SECS", "1".to_string());
        values.insert("BACKEND_INTERNAL_URL", "http://localhost:8001/".to_string());
        let config = load(&values).unwrap();
        assert_eq!(config.full_sync_interval, Duration::from_secs(300));
        assert_eq!(config.backend_internal_url, "http://localhost:8001");
    }

    #[test]
    fn debug_output_hides_tokens() {
        let rendered = format!("{:?}", load(&env()).unwrap());
        assert!(!rendered.contains("bot-token"));
        assert!(!rendered.contains("internal-token"));
    }
}
