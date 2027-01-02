use axum::http::{HeaderMap, HeaderValue, Uri, header};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, net::IpAddr};
use subtle::ConstantTimeEq;

#[derive(Clone)]
pub struct Access {
    origins: Vec<HeaderValue>,
    token_hash: Option<[u8; 32]>,
    internal_hosts: HashSet<String>,
}

impl Access {
    pub fn new(
        origins: Option<&str>,
        token: Option<&str>,
        internal: Option<&str>,
    ) -> Result<Self, &'static str> {
        let mut allowed = Vec::new();
        for raw in origins.unwrap_or("").split(',') {
            let origin = raw.trim().trim_end_matches('/');
            if origin.is_empty() {
                continue;
            }
            if origin_host(origin).is_none() {
                return Err("invalid ALLOWED_ORIGINS");
            }
            let value = HeaderValue::from_str(origin).map_err(|_| "invalid ALLOWED_ORIGINS")?;
            if !allowed.contains(&value) {
                allowed.push(value);
            }
        }
        Ok(Self {
            origins: allowed,
            token_hash: token.filter(|s| !s.trim().is_empty()).map(hash),
            internal_hosts: parse_allowed_internal_hosts(internal),
        })
    }

    pub fn token_required(&self) -> bool {
        self.token_hash.is_some()
    }

    pub fn token_matches(&self, given: Option<&str>) -> bool {
        match self.token_hash {
            None => true,
            Some(want) => given.is_some_and(|s| bool::from(want.ct_eq(&hash(s)))),
        }
    }

    pub fn origins(&self) -> &[HeaderValue] {
        &self.origins
    }

    /// With a configured CORS list Ktor rejects the request in its CORS plugin
    /// (empty 403). Without that plugin the RTC/account handler emits a plain reason.
    pub fn rejected_origin(&self) -> axum::response::Response {
        use axum::{http::StatusCode, response::IntoResponse};
        if self.origins.is_empty() {
            (StatusCode::FORBIDDEN, "origin not allowed").into_response()
        } else {
            StatusCode::FORBIDDEN.into_response()
        }
    }

    pub fn origin_allowed(&self, headers: &HeaderMap) -> bool {
        let Some(raw) = headers.get(header::ORIGIN) else {
            return true;
        };
        let Ok(origin) = raw.to_str() else {
            return false;
        };
        let origin = origin.trim().trim_end_matches('/');
        if self
            .origins
            .iter()
            .any(|o| o.as_bytes() == origin.as_bytes())
        {
            return true;
        }
        // Kotlin permits same host requests regardless of port/scheme; require an actual HTTP(S) origin.
        let Some(origin_host) = origin_host(origin) else {
            return false;
        };
        let host = headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.parse::<axum::http::uri::Authority>().ok());
        host.is_some_and(|h| h.host().eq_ignore_ascii_case(&origin_host))
    }

    pub fn allows_internal_host(&self, host: &str) -> bool {
        self.internal_hosts.contains(&normalize(host))
    }
}

fn origin_host(origin: &str) -> Option<String> {
    let uri: Uri = origin.parse().ok()?;
    if !matches!(uri.scheme_str(), Some("http" | "https"))
        || uri.query().is_some()
        || !matches!(uri.path(), "" | "/")
        || uri.authority()?.as_str().contains('@')
    {
        return None;
    }
    Some(uri.host()?.to_owned())
}
fn normalize(host: &str) -> String {
    host.trim().to_ascii_lowercase()
}
fn hash(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

pub fn client_ip(direct: IpAddr, headers: &HeaderMap) -> IpAddr {
    let direct = direct.to_canonical();
    let private = match direct {
        IpAddr::V4(v) => v.is_loopback() || v.is_private(),
        IpAddr::V6(v) => v.is_loopback() || (v.segments()[0] & 0xffc0 == 0xfec0),
    };
    if private {
        headers
            .get("x-forwarded-for")
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.split(',').next())
            .and_then(|h| h.trim().parse::<IpAddr>().ok())
            .map(|address| address.to_canonical())
            .unwrap_or(direct)
    } else {
        direct
    }
}

pub fn parse_allowed_internal_hosts(raw: Option<&str>) -> HashSet<String> {
    raw.unwrap_or("")
        .split(',')
        .map(normalize)
        .filter(|s| !s.is_empty())
        .collect()
}
