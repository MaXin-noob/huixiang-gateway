//! Credentials travel only to a caller-selected trusted provider URL, without following redirects.
use super::proto::R;
use futures_util::StreamExt;
use reqwest::{Client, Method, Url, header::HeaderMap};
use std::{sync::Arc, time::Duration};
#[derive(Clone)]
pub struct Net {
    client: Client,
    fixture: Option<Url>,
    requests: Arc<tokio::sync::Semaphore>,
    pub kdf: Arc<tokio::sync::Semaphore>,
}
pub struct Reply {
    pub status: u16,
    pub body: zeroize::Zeroizing<Vec<u8>>,
}
impl Default for Net {
    fn default() -> Self {
        Self {
            client: Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(15))
                .timeout(Duration::from_secs(35))
                .user_agent("HuiXiang/0.3")
                .build()
                .expect("TLS HTTP client"),
            fixture: None,
            requests: Arc::new(tokio::sync::Semaphore::new(32)),
            kdf: Arc::new(tokio::sync::Semaphore::new(4)),
        }
    }
}
impl Net {
    /// Integration fixtures may map the official host onto an explicitly specified numeric loopback socket; never environment-configurable.
    pub fn loopback(addr: std::net::SocketAddr) -> Option<Self> {
        addr.ip().is_loopback().then(|| Self {
            fixture: Some(Url::parse(&format!("http://{addr}")).unwrap()),
            ..Default::default()
        })
    }
    pub async fn request(
        &self,
        method: Method,
        url: &str,
        headers: HeaderMap,
        body: Option<Vec<u8>>,
    ) -> R<Reply> {
        let _permit = self.requests.try_acquire().map_err(|_| "PROVIDER_BUSY")?;
        let orig = Url::parse(url).map_err(|_| "INVALID_URL")?;
        if orig.scheme() != "https"
            || !orig.username().is_empty()
            || orig.password().is_some()
            || orig.fragment().is_some()
        {
            return Err("INVALID_URL".into());
        }
        let mut target = orig.clone();
        if let Some(base) = &self.fixture {
            target = base.clone();
            target.set_path(&format!(
                "/{}{}",
                orig.host_str().ok_or("INVALID_URL")?,
                orig.path()
            ));
            target.set_query(orig.query())
        }
        let mut req = self.client.request(method, target).headers(headers);
        if let Some(b) = body {
            req = req.body(b)
        }
        let resp = req.send().await.map_err(|_| "NETWORK")?;
        let status = resp.status().as_u16();
        const MAX: usize = 4 * 1024 * 1024;
        if resp.content_length().is_some_and(|n| n > MAX as u64) {
            return Err("RESPONSE_TOO_LARGE".into());
        }
        let mut out = zeroize::Zeroizing::new(vec![]);
        let mut stream = resp.bytes_stream();
        while let Some(c) = stream.next().await {
            let c = c.map_err(|_| "NETWORK")?;
            if c.len() > MAX - out.len() {
                return Err("RESPONSE_TOO_LARGE".into());
            }
            out.extend_from_slice(&c)
        }
        Ok(Reply { status, body: out })
    }
    pub async fn rpc(&self, ep: &str, method: &str, fields: Vec<u8>) -> R<super::proto::Fields> {
        let mut h = HeaderMap::new();
        h.insert("content-type", "application/ts3cloud".parse().unwrap());
        let r = self
            .request(
                Method::POST,
                &format!("https://clientapi.myteamspeak.com/{ep}"),
                h,
                Some(super::proto::envelope(method, fields)),
            )
            .await?;
        if !(200..300).contains(&r.status) {
            return Err(format!("HTTP_{}", r.status));
        }
        super::proto::Fields::parse(&r.body)
    }
}
