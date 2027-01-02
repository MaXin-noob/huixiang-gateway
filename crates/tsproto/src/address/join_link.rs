use super::resolver::parse as parse_address;
use percent_encoding::percent_decode_str;
use std::collections::HashMap;

pub struct JoinLink {
    pub address: String,
    pub nickname: String,
    pub password: String,
    pub channel: String,
    pub channel_password: String,
    pub token: String,
}
impl std::fmt::Debug for JoinLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JoinLink(redacted)")
    }
}
fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'%'
            && (!bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                || !bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit))
        {
            return s.into();
        }
    }
    percent_decode_str(s).decode_utf8_lossy().into_owned()
}
pub fn parse(link: &str) -> Option<JoinLink> {
    if link.len() > 8192 {
        return None;
    }
    let link = link.trim();
    let lower = link.to_ascii_lowercase();
    let scheme = ["ts3server://", "teamspeak://"]
        .into_iter()
        .find(|s| lower.starts_with(s))?;
    let rest = &link[scheme.len()..];
    let (head, query) = rest.split_once('?').unwrap_or((rest, ""));
    let params: HashMap<_, _> = query
        .split('&')
        .filter_map(|s| s.split_once('='))
        .map(|(k, v)| (k.to_ascii_lowercase(), decode(v)))
        .collect();
    let mut host = decode(head.split('#').next()?.trim_end_matches('/'));
    if host.eq_ignore_ascii_case("connect") || host.is_empty() {
        host = params
            .get("address")
            .or_else(|| params.get("addr"))
            .or_else(|| params.get("server"))?
            .clone();
    }
    let typed = parse_address(host.split('/').next()?)?;
    let port = match typed.port {
        Some(p) => Some(p),
        None => match params.get("port") {
            Some(p) => Some(p.parse::<u16>().ok().filter(|v| *v > 0)?),
            None => None,
        },
    };
    let address = match port {
        None => typed.host,
        Some(p) if typed.host.contains(':') => format!("[{}]:{p}", typed.host),
        Some(p) => format!("{}:{p}", typed.host),
    };
    let value = |key: &str| params.get(key).cloned().unwrap_or_default();
    let cid = params
        .get("cid")
        .and_then(|v| v.parse::<i32>().ok())
        .filter(|v| *v > 0);
    let mut channel = value("channel").trim().trim_matches('/').to_owned();
    if channel.is_empty()
        && let Some(cid) = cid
    {
        channel = format!("/{cid}");
    }
    let nickname = value("nickname");
    let mut len = 0;
    let nickname = nickname
        .trim()
        .chars()
        .take_while(|ch| {
            len += ch.len_utf16();
            len <= 30
        })
        .collect();
    let token = params
        .get("token")
        .or_else(|| params.get("privilegekey"))
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    Some(JoinLink {
        address,
        nickname,
        password: value("password"),
        channel,
        channel_password: value("channelpassword"),
        token,
    })
}
