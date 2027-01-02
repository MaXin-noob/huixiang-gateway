pub mod auth;
pub mod banner;
pub mod history;
pub mod worker;
use std::path::PathBuf;
use worker::Worker;
#[derive(Clone)]
pub struct Storage {
    pub history: Worker<history::History>,
    pub banner: Worker<banner::BannerCache>,
    pub auth: Option<Worker<Option<auth::AuthStore>>>,
}
impl Storage {
    pub fn open(history: Option<PathBuf>, banner: Option<PathBuf>, auth: Option<PathBuf>) -> Self {
        Self{
            history:Worker::start("chat-history",128,move||history::History::open(history)),
            banner:Worker::start("banner-cache",16,move||banner::BannerCache::new(banner)),
            auth:auth.map(|path|Worker::start("auth-sqlite",32,move|| match auth::AuthStore::open(&path){
                Ok(db)=>Some(db),Err(e)=>{tracing::warn!(kind=?e.kind(),"account database unavailable; account features disabled");None}
            })),
        }
    }
    pub async fn shutdown(&self) {
        self.history.shutdown().await;
        self.banner.shutdown().await;
        if let Some(auth) = &self.auth {
            auth.shutdown().await;
        }
    }
}
