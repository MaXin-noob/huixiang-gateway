use super::tsdns;
use crate::error::{ProtocolError as E, Result};
use hickory_resolver::TokioResolver;
use std::{
    future::Future,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

pub const DEFAULT_PORT: u16 = 9987;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Typed {
    pub host: String,
    pub port: Option<u16>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Srv {
    pub priority: u16,
    pub weight: u16,
    pub port: u16,
    pub target: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub host: String,
    pub port: u16,
    pub how: String,
}

fn parse_port(s: &str) -> Option<u16> {
    s.parse::<u16>().ok().filter(|v| *v > 0)
}
pub fn parse(input: &str) -> Option<Typed> {
    let link = input
        .trim()
        .strip_prefix("ts3server://")
        .or_else(|| input.trim().strip_prefix("ts://"))
        .unwrap_or(input.trim());
    let (address, q) = link.split_once('?').unwrap_or((link, ""));
    let a = address.trim_end_matches('/');
    if a.is_empty() || a.chars().any(char::is_whitespace) {
        return None;
    }
    let mut typed = if let Some(rest) = a.strip_prefix('[') {
        let (host, suffix) = rest.split_once(']')?;
        host.parse::<std::net::Ipv6Addr>().ok()?;
        let port = if suffix.is_empty() {
            None
        } else {
            Some(parse_port(suffix.strip_prefix(':')?)?)
        };
        Typed {
            host: host.into(),
            port,
        }
    } else if a.bytes().filter(|b| *b == b':').count() == 1 {
        let (host, port) = a.split_once(':')?;
        Typed {
            host: host.into(),
            port: Some(parse_port(port)?),
        }
    } else {
        Typed {
            host: a.into(),
            port: None,
        }
    };
    if typed.host.is_empty() {
        return None;
    }
    if typed.port.is_none()
        && let Some(p) = q.split('&').find_map(|p| p.strip_prefix("port="))
    {
        typed.port = Some(parse_port(p)?);
    }
    Some(typed)
}

pub fn is_ip_literal(host: &str) -> bool {
    host.contains(':') || {
        let pieces: Vec<_> = host.split('.').collect();
        pieces.len() == 4
            && pieces
                .iter()
                .all(|s| !s.is_empty() && s.len() <= 3 && s.bytes().all(|b| b.is_ascii_digit()))
    }
}
pub fn is_nickname(typed: &Typed) -> bool {
    typed.port.is_none()
        && !typed.host.contains('.')
        && !is_ip_literal(&typed.host)
        && !typed.host.eq_ignore_ascii_case("localhost")
}
fn valid_hostname(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.trim_end_matches('.').split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_alphanumeric())
                && label
                    .bytes()
                    .last()
                    .is_some_and(|b| b.is_ascii_alphanumeric())
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}
pub fn parents(host: &str) -> Vec<String> {
    let labels: Vec<_> = host.split('.').collect();
    (0..=(labels.len().saturating_sub(2)))
        .map(|i| labels[i..].join("."))
        .collect()
}
fn ordered(mut records: Vec<Srv>) -> Vec<Srv> {
    records.retain(|s| s.port > 0 && s.target != "." && !s.target.is_empty());
    records.sort_by_key(|s| (s.priority, std::cmp::Reverse(s.weight)));
    records
}
fn as_resolved(host: &str, port: u16, how: &str) -> Resolved {
    Resolved {
        host: host.trim_end_matches('.').to_owned(),
        port,
        how: how.into(),
    }
}
/// Injected backend: unit tests never query real DNS, nickname or TSDNS servers.
pub trait Lookup: Sync {
    fn srv(&self, name: &str) -> impl Future<Output = Vec<Srv>> + Send;
    fn nickname(&self, name: &str) -> impl Future<Output = Option<String>> + Send;
    fn tsdns(
        &self,
        host: &str,
        port: u16,
        name: &str,
    ) -> impl Future<Output = Option<Typed>> + Send;
}

pub async fn resolve(typed: &Typed, backend: &impl Lookup) -> Result<Resolved> {
    tokio::time::timeout(Duration::from_secs(15), resolve_inner(typed, backend))
        .await
        .map_err(|_| E::Timeout)?
}
async fn resolve_inner(typed: &Typed, backend: &impl Lookup) -> Result<Resolved> {
    if typed.host.is_empty() {
        return Err(E::InvalidAddress);
    }
    if let Some(port) = typed.port {
        return Ok(Resolved {
            host: typed.host.clone(),
            port,
            how: "as typed".into(),
        });
    }
    if is_ip_literal(&typed.host) {
        return Ok(Resolved {
            host: typed.host.clone(),
            port: DEFAULT_PORT,
            how: "as typed".into(),
        });
    }
    let name = typed.host.trim_end_matches('.').to_ascii_lowercase();
    if !valid_hostname(&name) {
        return Err(E::InvalidAddress);
    }
    if is_nickname(&Typed {
        host: name.clone(),
        port: None,
    }) && let Some(answer) = backend.nickname(typed.host.trim_end_matches('.')).await
        && let Some(found) = parse(&answer)
        && (is_ip_literal(&found.host) || valid_hostname(&found.host))
    {
        if found.port.is_some() || is_ip_literal(&found.host) {
            return Ok(Resolved {
                host: found.host,
                port: found.port.unwrap_or(DEFAULT_PORT),
                how: "nickname".into(),
            });
        }
        let mut resolved = resolve_dns(
            &found.host.trim_end_matches('.').to_ascii_lowercase(),
            backend,
        )
        .await;
        resolved.how = format!("nickname, then {}", resolved.how);
        return Ok(resolved);
    }
    Ok(resolve_dns(&name, backend).await)
}
async fn resolve_dns(name: &str, backend: &impl Lookup) -> Resolved {
    if let Some(s) = ordered(backend.srv(&format!("_ts3._udp.{name}")).await).first() {
        return as_resolved(&s.target, s.port, "DNS entry");
    }
    for domain in parents(name) {
        for s in ordered(backend.srv(&format!("_tsdns._tcp.{domain}")).await)
            .into_iter()
            .take(16)
        {
            if let Some(t) = backend.tsdns(&s.target, s.port, name).await {
                return Resolved {
                    host: t.host,
                    port: t.port.unwrap_or(DEFAULT_PORT),
                    how: "TSDNS".into(),
                };
            }
        }
    }
    as_resolved(name, DEFAULT_PORT, "name")
}

/// Callers must provide a destination policy. Resolved IPs are pinned before each TSDNS TCP or later UDP connection.
type Policy = Arc<dyn Fn(&str, IpAddr) -> bool + Send + Sync>;
pub struct NetworkLookup {
    resolver: TokioResolver,
    http: reqwest::Client,
    allow: Policy,
}
impl NetworkLookup {
    pub fn new(allow: impl Fn(&str, IpAddr) -> bool + Send + Sync + 'static) -> Result<Self> {
        let resolver = TokioResolver::builder_tokio()
            .map_err(|_| E::Network)?
            .build();
        Self::with_resolver(resolver, allow)
    }
    pub fn with_resolver(
        resolver: TokioResolver,
        allow: impl Fn(&str, IpAddr) -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(4))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| E::Network)?;
        Ok(Self {
            resolver,
            http,
            allow: Arc::new(allow),
        })
    }
    pub async fn resolved_sockets(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>> {
        if port == 0 {
            return Err(E::InvalidAddress);
        }
        let supplied_host = host;
        let host = host.trim_end_matches('.');
        let ips = if let Ok(ip) = host.parse::<IpAddr>() {
            vec![ip]
        } else {
            if !valid_hostname(host) {
                return Err(E::InvalidAddress);
            }
            tokio::time::timeout(Duration::from_secs(4), self.resolver.lookup_ip(host))
                .await
                .map_err(|_| E::Timeout)?
                .map_err(|_| E::Network)?
                .iter()
                .take(65)
                .collect::<Vec<_>>()
        };
        if ips.is_empty()
            || ips.len() > 64
            || ips.iter().any(|ip| !(self.allow)(supplied_host, *ip))
        {
            return Err(E::InvalidAddress);
        }
        Ok(ips
            .into_iter()
            .map(|ip| SocketAddr::new(ip, port))
            .collect())
    }
}
impl Lookup for NetworkLookup {
    async fn srv(&self, name: &str) -> Vec<Srv> {
        let Ok(Ok(found)) =
            tokio::time::timeout(Duration::from_secs(4), self.resolver.srv_lookup(name)).await
        else {
            return vec![];
        };
        found
            .iter()
            .take(64)
            .map(|s| Srv {
                priority: s.priority(),
                weight: s.weight(),
                port: s.port(),
                target: s.target().to_utf8(),
            })
            .collect()
    }
    async fn nickname(&self, name: &str) -> Option<String> {
        // Fixed HTTPS endpoint, no redirects, capped text. Nothing from a real account is used.
        let mut reply = self
            .http
            .get("https://named.myteamspeak.com/lookup")
            .query(&[("name", name)])
            .send()
            .await
            .ok()?;
        if reply.status() != reqwest::StatusCode::OK {
            return None;
        }
        let mut data = Vec::new();
        while let Some(chunk) = reply.chunk().await.ok()? {
            if data.len() + chunk.len() > 300 {
                return None;
            }
            data.extend(chunk);
        }
        let text = String::from_utf8(data).ok()?.trim().to_owned();
        (!text.is_empty()).then_some(text)
    }
    async fn tsdns(&self, host: &str, port: u16, name: &str) -> Option<Typed> {
        let addrs = self.resolved_sockets(host, port).await.ok()?;
        for addr in addrs.into_iter().take(4) {
            if let Ok(Some(result)) = tsdns::query(addr, name).await {
                return Some(result);
            }
        }
        None
    }
}
