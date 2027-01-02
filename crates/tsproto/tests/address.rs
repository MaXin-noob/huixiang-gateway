use std::{collections::HashMap, sync::Mutex};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tsproto::address::{
    join_link,
    resolver::{self, Lookup, Srv, Typed},
    tsdns,
};
#[test]
fn kotlin_typed_and_join_link_vectors() {
    let text = include_str!("../../../tests/fixtures/tsproto/kotlin-vectors.txt");
    for line in text.lines().filter(|l| l.starts_with("address.")) {
        let input = line.strip_prefix("address.").unwrap();
        let (input, want) = input.rsplit_once('=').unwrap();
        let parsed = resolver::parse(input);
        let actual = parsed
            .map(|v| {
                format!(
                    "{}|{}",
                    v.host,
                    v.port.map(|n| n.to_string()).unwrap_or("null".into())
                )
            })
            .unwrap_or("null".into());
        assert_eq!(actual, want);
    }
    let link=join_link::parse("teamspeak://connect?address=%5B2001%3Adb8%3A%3A1%5D&port=9988&nickname=A%2BB&password=fixture&cid=7&token=fixture-key").unwrap();
    assert_eq!(link.address, "[2001:db8::1]:9988");
    assert_eq!(link.nickname, "A+B");
    assert_eq!(link.channel, "/7");
    assert_eq!(link.password, "fixture");
    assert!(!format!("{link:?}").contains("fixture"));
    assert!(resolver::parse(" bad host ").is_none());
    assert!(resolver::parse("foo:65536").is_none());
    assert!(join_link::parse("http://example.invalid").is_none());
    assert_eq!(
        join_link::parse("ts3server://host:1234?port=12&nickname=a+b")
            .unwrap()
            .address,
        "host:1234"
    );
}
#[derive(Default)]
struct Mock {
    srv: HashMap<String, Vec<Srv>>,
    nick: Option<String>,
    ts: Option<Typed>,
    calls: Mutex<Vec<String>>,
}
impl Lookup for Mock {
    async fn srv(&self, name: &str) -> Vec<Srv> {
        self.calls.lock().unwrap().push(name.to_owned());
        self.srv.get(name).cloned().unwrap_or_default()
    }
    async fn nickname(&self, name: &str) -> Option<String> {
        self.calls.lock().unwrap().push(format!("nick:{name}"));
        self.nick.clone()
    }
    async fn tsdns(&self, host: &str, port: u16, name: &str) -> Option<Typed> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("tsdns:{host}:{port}:{name}"));
        self.ts.clone()
    }
}
fn srv(priority: u16, weight: u16, port: u16, target: &str) -> Srv {
    Srv {
        priority,
        weight,
        port,
        target: target.into(),
    }
}
#[tokio::test]
async fn resolver_nickname_srv_parent_tsdns_and_default_order() {
    let mut m = Mock::default();
    let direct = resolver::resolve(&resolver::parse("example.invalid:8899").unwrap(), &m)
        .await
        .unwrap();
    assert_eq!(direct.port, 8899);
    assert!(m.calls.lock().unwrap().is_empty());
    m.nick = Some("ts.example.invalid".into());
    m.srv.insert(
        "_ts3._udp.ts.example.invalid".into(),
        vec![
            srv(5, 1, 9987, "other.invalid"),
            srv(1, 2, 9998, "low.invalid"),
            srv(1, 3, 9999, "chosen.invalid."),
        ],
    );
    let v = resolver::resolve(&resolver::parse("nickname").unwrap(), &m)
        .await
        .unwrap();
    assert_eq!(v.host, "chosen.invalid");
    assert_eq!(v.port, 9999);
    assert_eq!(v.how, "nickname, then DNS entry");
    m.srv.insert(
        "_tsdns._tcp.example.invalid".into(),
        vec![srv(0, 0, 41144, "dns.example.invalid")],
    );
    m.ts = Some(resolver::parse("127.0.0.1:9000").unwrap());
    let v = resolver::resolve(&resolver::parse("a.b.example.invalid").unwrap(), &m)
        .await
        .unwrap();
    assert_eq!(v.port, 9000);
    assert_eq!(v.how, "TSDNS");
    let m = Mock::default();
    let v = resolver::resolve(&resolver::parse("other.invalid").unwrap(), &m)
        .await
        .unwrap();
    assert_eq!(v.port, 9987);
    assert_eq!(v.how, "name");
    assert_eq!(
        resolver::parents("a.b.example.com"),
        ["a.b.example.com", "b.example.com", "example.com"]
    );
}
#[tokio::test]
async fn tsdns_exact_local_tcp_request() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let p = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut name = [0; 15];
        s.read_exact(&mut name).await.unwrap();
        assert_eq!(&name, b"example.invalid");
        s.write_all(b"host.invalid:9999").await.unwrap();
    });
    let answer = tsdns::query(addr, "example.invalid")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(answer.host, "host.invalid");
    assert_eq!(answer.port, Some(9999));
    p.await.unwrap();
}

#[tokio::test]
async fn real_hickory_srv_parses_local_dns_response() {
    use hickory_resolver::{
        TokioResolver,
        config::{NameServerConfig, ResolverConfig},
        name_server::TokioConnectionProvider,
        proto::{
            op::{Message, MessageType},
            rr::{Name, RData, Record, rdata::SRV},
            xfer::Protocol,
        },
    };
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let config = ResolverConfig::from_parts(
        None,
        vec![],
        vec![NameServerConfig::new(
            socket.local_addr().unwrap(),
            Protocol::Udp,
        )],
    );
    let resolver =
        TokioResolver::builder_with_config(config, TokioConnectionProvider::default()).build();
    let backend =
        resolver::NetworkLookup::with_resolver(resolver.clone(), |_, ip| ip.is_loopback()).unwrap();
    let server = tokio::spawn(async move {
        let mut bytes = [0; 2048];
        let (n, source) = socket.recv_from(&mut bytes).await.unwrap();
        let req = Message::from_vec(&bytes[..n]).unwrap();
        let question = req.queries()[0].clone();
        assert_eq!(
            question.name().to_utf8().to_ascii_lowercase(),
            "_ts3._udp.example.com."
        );
        let mut reply = Message::new();
        reply
            .set_id(req.id())
            .set_message_type(MessageType::Response)
            .set_recursion_desired(true)
            .set_recursion_available(true)
            .add_query(question.clone())
            .add_answer(Record::from_rdata(
                question.name().clone(),
                60,
                RData::SRV(SRV::new(
                    1,
                    2,
                    9988,
                    Name::from_ascii("chosen.example.com.").unwrap(),
                )),
            ));
        socket
            .send_to(&reply.to_vec().unwrap(), source)
            .await
            .unwrap();
    });
    let result = backend.srv("_ts3._udp.example.com.").await;
    assert_eq!(result, vec![srv(1, 2, 9988, "chosen.example.com.")]);
    server.await.unwrap();
    assert!(backend.resolved_sockets("203.0.113.1", 9987).await.is_err());
    assert_eq!(
        backend.resolved_sockets("127.0.0.1", 9987).await.unwrap()[0].to_string(),
        "127.0.0.1:9987"
    );
    let exact = resolver::NetworkLookup::with_resolver(resolver, |host, ip| {
        host == "127.0.0.1" && ip.is_loopback()
    })
    .unwrap();
    assert!(exact.resolved_sockets("127.0.0.1", 9987).await.is_ok());
    assert!(exact.resolved_sockets("127.0.0.1.", 9987).await.is_err());
    assert!(exact.resolved_sockets("127.0.0.1", 0).await.is_err());
}
