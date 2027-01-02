//! Compatible room identifiers and short-lived per-role grants. All signing is local.
use ring::digest;
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

#[derive(Default)]
pub enum Provider {
    #[default]
    Disabled,
    LiveKit {
        url: String,
        key: String,
        secret: Zeroizing<String>,
    },
    Volc {
        app: String,
        secret: Zeroizing<String>,
    },
}
impl Provider {
    pub fn from_source(read: impl Fn(&str) -> Option<String>) -> Result<Self, &'static str> {
        let env = |k| read(k).unwrap_or_default().trim().to_owned();
        let (url, key, secret) = (
            env("LIVEKIT_URL"),
            env("LIVEKIT_API_KEY"),
            Zeroizing::new(env("LIVEKIT_API_SECRET")),
        );
        let (app, app_key) = (
            env("VOLC_RTC_APP_ID"),
            Zeroizing::new(env("VOLC_RTC_APP_KEY")),
        );
        let lk = !url.is_empty() && !key.is_empty() && !secret.is_empty();
        let volc = !app.is_empty() && !app_key.is_empty();
        match (env("LIVE_PROVIDER").to_ascii_lowercase().as_str(), lk, volc) {
            ("" | "livekit", true, false) => Ok(Self::LiveKit { url, key, secret }),
            ("" | "volcengine", false, true) => Ok(Self::Volc {
                app,
                secret: app_key,
            }),
            ("", false, false) => Ok(Self::Disabled),
            _ => Err("invalid or conflicting LIVE_PROVIDER configuration"),
        }
    }
    pub(super) fn grant(&self, room: &str, id: u32, name: &str, publish: bool) -> Option<Value> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
        let identity = format!("{}{id}", if publish { 'p' } else { 'v' });
        let grant = super::Grant {
            room,
            identity: &identity,
            name,
            publish,
            now,
        };
        match self {
            Self::Disabled => None,
            Self::LiveKit { url, key, secret } => super::livekit::issue(url, key, secret, &grant),
            Self::Volc { app, secret } => super::volcengine::issue(app, secret, &grant),
        }
    }
}
pub(super) fn room(server: &str, cid: u32) -> Option<String> {
    if server.is_empty() || cid == 0 {
        return None;
    }
    use std::fmt::Write;
    // Non-secret compatibility identifier, not an authenticator.
    let sum = digest::digest(
        &digest::SHA1_FOR_LEGACY_USE_ONLY,
        format!("{server}|{cid}").as_bytes(),
    );
    let mut name = String::from("r_");
    for b in &sum.as_ref()[..12] {
        let _ = write!(name, "{b:02x}");
    }
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn implicit_explicit_missing_conflicting_and_unknown_provider() {
        for (explicit, lk, volc, want) in [
            ("", 0, 0, "off"),
            ("", 1, 1, "off"),
            ("", 2, 1, "lk"),
            ("", 1, 2, "vc"),
            (" LiVeKiT ", 2, 0, "lk"),
            ("VOLCENGINE", 0, 2, "vc"),
            ("", 2, 2, "err"),
            ("livekit", 2, 2, "err"),
            ("volcengine", 2, 0, "err"),
            ("livekit", 0, 2, "err"),
            ("unknown", 0, 0, "err"),
            ("livekit", 0, 0, "err"),
            ("volcengine", 1, 1, "err"),
        ] {
            let p = Provider::from_source(|k| match k {
                "LIVE_PROVIDER" => Some(explicit.to_owned()),
                "LIVEKIT_URL" if lk >= 1 => Some(" wss://fixture.invalid ".into()),
                "LIVEKIT_API_KEY" | "LIVEKIT_API_SECRET" if lk == 2 => Some("example".into()),
                "VOLC_RTC_APP_ID" if volc >= 1 => Some("example".into()),
                "VOLC_RTC_APP_KEY" if volc == 2 => Some("example".into()),
                _ => None,
            });
            assert_eq!(
                match p {
                    Err(_) => "err",
                    Ok(Provider::Disabled) => "off",
                    Ok(Provider::LiveKit { .. }) => "lk",
                    Ok(Provider::Volc { .. }) => "vc",
                },
                want
            );
        }
    }
}
