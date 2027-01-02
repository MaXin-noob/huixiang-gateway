use axum::http::{HeaderMap, HeaderValue};
use gateway::{
    config::Config,
    security::{
        Access, client_ip,
        target::{target_rejected, valid_target},
        validation::{file_path, is_plain_name},
    },
    websocket::limiter::ConnectionLimiter,
};
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Barrier},
};

#[test]
fn config_defaults_and_validation_do_not_expose_values() {
    let c = Config::from_source(|_| None).unwrap();
    assert_eq!(c.host, "127.0.0.1");
    assert_eq!(c.port, 8080);
    assert!(!c.access.token_required());
    let data = HashMap::from([
        ("HOST", "0.0.0.0"),
        ("PORT", "18082"),
        ("ACCESS_TOKEN", " secret "),
        ("ALLOWED_ORIGINS", "https://a.invalid/, https://b.invalid"),
    ]);
    let c = Config::from_source(|key| data.get(key).map(|s| (*s).into())).unwrap();
    assert_eq!(c.host, "0.0.0.0");
    assert_eq!(c.port, 18082);
    assert!(c.access.token_matches(Some(" secret ")));
    assert!(!c.access.token_matches(Some("secret")));
    assert_eq!(c.access.origins().len(), 2);
    assert_eq!(
        Config::from_source(|k| (k == "PORT").then(|| "bad".into()))
            .unwrap()
            .port,
        8080
    );
    assert_eq!(
        Config::from_source(|k| (k == "PORT").then(|| "-1".into())).err(),
        Some("invalid PORT")
    );
    assert_eq!(
        Config::from_source(|k| (k == "LOG_LEVEL").then(|| "SUPER_SECRET".into())).err(),
        Some("invalid LOG_LEVEL")
    );
}

#[test]
fn origin_token_and_trusted_proxy_rules() {
    let access = Access::new(Some("https://trusted.invalid/"), Some("token"), None).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("host", HeaderValue::from_static("127.0.0.1:8080"));
    assert!(access.origin_allowed(&headers));
    headers.insert(
        "origin",
        HeaderValue::from_static("https://trusted.invalid"),
    );
    assert!(access.origin_allowed(&headers));
    headers.insert("origin", HeaderValue::from_static("https://127.0.0.1:8000"));
    assert!(access.origin_allowed(&headers));
    headers.insert("origin", HeaderValue::from_static("https://wrong.invalid"));
    assert!(!access.origin_allowed(&headers));
    assert!(access.token_matches(Some("token")));
    assert!(!access.token_matches(None));
    assert!(!access.token_matches(Some("tok")));
    headers.insert(
        "x-forwarded-for",
        HeaderValue::from_static("203.0.113.4, 127.0.0.1"),
    );
    assert_eq!(
        client_ip("127.0.0.1".parse().unwrap(), &headers),
        "203.0.113.4".parse::<IpAddr>().unwrap()
    );
    assert_eq!(
        client_ip("198.51.100.2".parse().unwrap(), &headers),
        "198.51.100.2".parse::<IpAddr>().unwrap()
    );
    headers.insert("x-forwarded-for", HeaderValue::from_static("not-an-ip"));
    assert_eq!(
        client_ip("127.0.0.1".parse().unwrap(), &headers),
        "127.0.0.1".parse::<IpAddr>().unwrap()
    );
}

#[test]
fn internal_allowlist_is_normalized_exact_and_never_bypasses_target_validation() {
    let ordinary = Access::new(None, None, None).unwrap();
    let allow = Access::new(None, None, Some(" Local.Test,local.test, SECOND ")).unwrap();
    assert!(allow.allows_internal_host(" local.TEST "));
    assert!(!allow.allows_internal_host("sub.local.test"));
    assert!(!ordinary.allows_internal_host("local.test"));
    let local = [
        "127.0.0.1".parse().unwrap(),
        "10.0.0.1".parse().unwrap(),
        "::1".parse().unwrap(),
    ];
    assert!(target_rejected("local.test", 9987, &local, &ordinary));
    assert!(!target_rejected("local.test", 9987, &local, &allow));
    assert!(target_rejected("local.test", 0, &local, &allow));
    assert!(target_rejected("local.test/evil", 9987, &local, &allow));
    assert!(target_rejected("sub.local.test", 9987, &local, &allow));
    assert!(valid_target("[2001:db8::1]", 9987));
    assert!(target_rejected(
        "other.test",
        9987,
        &["::ffff:127.0.0.1".parse().unwrap()],
        &ordinary
    ));
    assert!(!target_rejected(
        "other.test",
        9987,
        &["203.0.113.7".parse().unwrap()],
        &ordinary
    ));
}

#[test]
fn virtual_file_path_and_name() {
    assert_eq!(file_path(None).as_deref(), Some("/"));
    assert_eq!(
        file_path(Some(" /目录/文件 ")).as_deref(),
        Some("/目录/文件")
    );
    assert!(file_path(Some("/a/../secret")).is_none());
    assert!(file_path(Some("relative")).is_none());
    assert!(!is_plain_name(".."));
    assert!(!is_plain_name("a/b"));
    assert!(is_plain_name("图片.png"));
}

#[test]
fn limiter_is_atomic_and_drop_releases_quota() {
    let limiter = ConnectionLimiter::default();
    let barrier = Arc::new(Barrier::new(20));
    let joins: Vec<_> = (0..20)
        .map(|_| {
            let limiter = limiter.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                limiter.acquire("127.0.0.1".parse().unwrap())
            })
        })
        .collect();
    let leases: Vec<_> = joins
        .into_iter()
        .filter_map(|j| j.join().unwrap())
        .collect();
    assert_eq!(leases.len(), 4);
    assert_eq!(limiter.active(), 4);
    drop(leases);
    assert_eq!(limiter.active(), 0);
    let leases: Vec<_> = (1..=96)
        .map(|i| {
            limiter
                .acquire(format!("10.1.0.{i}").parse().unwrap())
                .unwrap()
        })
        .collect();
    assert!(limiter.acquire("10.1.1.1".parse().unwrap()).is_none());
    drop(leases);
    assert_eq!(limiter.active(), 0);
}

// Four InternalHostAllowlistTest scenarios, using synthetic addresses only.
#[test]
fn internal_allowlist_parser_matches_original_set_and_blank() {
    use gateway::security::parse_allowed_internal_hosts as parse;
    use std::collections::HashSet;
    for raw in [None, Some(""), Some("  ,  , ")] {
        assert!(parse(raw).is_empty());
    }
    assert_eq!(
        parse(Some(
            " TS6.XINMOUREN.CN , ts.example.com,ts6.xinmouren.cn ,, "
        )),
        HashSet::from(["ts6.xinmouren.cn".into(), "ts.example.com".into()])
    );
}
#[test]
fn internal_allowlist_matches_only_exact_host() {
    let access = Access::new(None, None, Some(" TS6.XINMOUREN.CN ")).unwrap();
    for h in ["ts6.xinmouren.cn", "TS6.XINMOUREN.CN"] {
        assert!(access.allows_internal_host(h));
    }
    for h in [
        "evil.ts6.xinmouren.cn",
        "ts6.xinmouren.cn.evil",
        "ts6.xinmouren.cn.",
    ] {
        assert!(!access.allows_internal_host(h));
    }
}
#[test]
fn internal_resolved_address_denied_unless_exactly_allowed() {
    let plain = Access::new(None, None, None).unwrap();
    let allow = Access::new(None, None, Some("ts6.xinmouren.cn")).unwrap();
    let addrs = ["172.17.0.1".parse().unwrap()];
    for h in ["172.17.0.1", "ts6.xinmouren.cn"] {
        assert!(target_rejected(h, 9987, &addrs, &plain));
    }
    for h in ["ts6.xinmouren.cn", "TS6.XINMOUREN.CN"] {
        assert!(!target_rejected(h, 9987, &addrs, &allow));
    }
    for h in [
        "172.17.0.1",
        "127.0.0.1",
        "10.0.0.1",
        "evil.ts6.xinmouren.cn",
        "ts6.xinmouren.cn.evil",
    ] {
        assert!(target_rejected(h, 9987, &addrs, &allow));
    }
}
#[test]
fn allowlist_cannot_bypass_host_or_port_validation() {
    let allow = Access::new(None, None, Some("ts6.xinmouren.cn")).unwrap();
    let addrs = ["172.17.0.1".parse().unwrap()];
    assert!(target_rejected("bad host", 9987, &addrs, &allow));
    assert!(target_rejected("ts6.xinmouren.cn", 0, &addrs, &allow));
    assert!(target_rejected("ts6.xinmouren.cn", 65536, &addrs, &allow));
    assert!(!target_rejected("ts6.xinmouren.cn", 9987, &addrs, &allow));
    assert!(target_rejected("172.17.0.1", 9987, &addrs, &allow));
}

#[test]
fn production_layout_uses_legacy_paths_and_empty_db_override_falls_back() {
    use std::path::Path;
    let cfg = Config::from_source(|k| match k {
        "CHAT_HISTORY_DIR" => Some("/data/chat-history".into()),
        "AUTH_DB_PATH" => Some("  ".into()),
        "GITHUB_CLIENT_ID" | "AUTH_ENCRYPTION_KEY" => Some("fixture".into()),
        _ => None,
    })
    .unwrap();
    assert_eq!(cfg.chat_history, Path::new("/data/chat-history"));
    assert_eq!(cfg.banner_cache, Path::new("/data/banner-cache"));
    assert_eq!(
        cfg.auth_db.as_deref(),
        Some(Path::new("/opt/huixiang/data/auth.db"))
    );
}

#[test]
fn blank_account_provider_and_blank_db_are_disabled() {
    let cfg = Config::from_source(|k| match k {
        "GITHUB_CLIENT_ID" | "AUTH_ENCRYPTION_KEY" | "MAPAY_APPID" | "AUTH_DB_PATH" => {
            Some(String::new())
        }
        _ => None,
    })
    .unwrap();
    assert!(cfg.auth_db.is_none());
}
