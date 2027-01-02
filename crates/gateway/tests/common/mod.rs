// Each integration-test binary uses a different subset of the shared loopback helper.
#![allow(dead_code)]
use gateway::{app, security::Access, state::AppState};
use std::{net::SocketAddr, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{client::IntoClientRequest, http::HeaderValue},
};

pub struct Running {
    pub addr: SocketAddr,
    pub state: AppState,
    task: JoinHandle<std::io::Result<()>>,
}

impl Running {
    pub async fn start(token: Option<&str>, origins: Option<&str>, dir: PathBuf) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = AppState::new(Access::new(origins, token, None).unwrap(), dir);
        let task = tokio::spawn(app::serve(listener, state.clone()));
        Self { addr, state, task }
    }

    pub fn ws_url(&self) -> String {
        format!("ws://{}/ws", self.addr)
    }

    pub async fn ws(
        &self,
        origin: Option<&str>,
        forwarded: Option<&str>,
    ) -> WebSocketStream<MaybeTlsStream<TcpStream>> {
        let mut req = self.ws_url().into_client_request().unwrap();
        if let Some(origin) = origin {
            req.headers_mut()
                .insert("origin", HeaderValue::from_str(origin).unwrap());
        }
        if let Some(forwarded) = forwarded {
            req.headers_mut()
                .insert("x-forwarded-for", HeaderValue::from_str(forwarded).unwrap());
        }
        timeout(Duration::from_secs(3), connect_async(req))
            .await
            .unwrap()
            .unwrap()
            .0
    }

    pub async fn http(&self, method: &str, path: &str, headers: &str) -> String {
        let mut stream = TcpStream::connect(self.addr).await.unwrap();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n{headers}\r\n",
            self.addr
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut data = Vec::new();
        timeout(Duration::from_secs(3), stream.read_to_end(&mut data))
            .await
            .unwrap()
            .unwrap();
        String::from_utf8(data).unwrap()
    }

    pub async fn stop(self) {
        self.state.shutdown.cancel();
        timeout(Duration::from_secs(4), self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(self.state.limiter.active(), 0);
        assert!(self.state.connections.is_empty());
        assert!(TcpStream::connect(self.addr).await.is_err());
    }
}
