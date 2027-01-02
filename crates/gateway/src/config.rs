use crate::security::Access;
use std::{env, path::PathBuf, str::FromStr};
use tracing::level_filters::LevelFilter;

pub struct Config {
    pub rtc: crate::rtc::provider::Provider,
    pub host: String,
    pub port: u16,
    pub web_dist: PathBuf,
    pub log_level: LevelFilter,
    pub access: Access,
    pub chat_history: PathBuf,
    pub banner_cache: PathBuf,
    pub auth_db: Option<PathBuf>,
}

impl Config {
    pub fn from_env() -> Result<Self, &'static str> {
        Self::from_source(|key| env::var(key).ok())
    }

    pub fn from_source(read: impl Fn(&str) -> Option<String>) -> Result<Self, &'static str> {
        let host = read("HOST")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "127.0.0.1".into());
        // Kotlin defaults an absent or invalid PORT to 8080; reject impossible bind values.
        let port = match read("PORT").and_then(|s| s.parse::<i32>().ok()) {
            None => 8080,
            Some(p) => u16::try_from(p).map_err(|_| "invalid PORT")?,
        };
        let log_level = match read("LOG_LEVEL").filter(|s| !s.trim().is_empty()) {
            Some(level) => LevelFilter::from_str(level.trim()).map_err(|_| "invalid LOG_LEVEL")?,
            None => LevelFilter::INFO,
        };
        let access = Access::new(
            read("ALLOWED_ORIGINS").as_deref(),
            read("ACCESS_TOKEN").as_deref(),
            read("ALLOWED_INTERNAL_HOSTS").as_deref(),
        )?;
        let history = read("CHAT_HISTORY_DIR")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "chat-history".into());
        let banner_cache =
            crate::storage::banner::cache_dir(read("BANNER_CACHE_DIR").as_deref(), Some(&history));
        let configured = |k| read(k).is_some_and(|s| !s.trim().is_empty());
        let auth_db = read("AUTH_DB_PATH")
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                ((configured("GITHUB_CLIENT_ID") || configured("MAPAY_APPID"))
                    && configured("AUTH_ENCRYPTION_KEY"))
                .then(|| "/opt/huixiang/data/auth.db".to_owned())
            })
            .map(|s| PathBuf::from(s.trim()));
        let rtc = crate::rtc::provider::Provider::from_source(&read)?;
        Ok(Self {
            rtc,
            host,
            port,
            web_dist: PathBuf::from(read("WEB_DIST").unwrap_or_else(|| "web/client/dist".into())),
            log_level,
            access,
            chat_history: PathBuf::from(history),
            banner_cache,
            auth_db,
        })
    }
}
