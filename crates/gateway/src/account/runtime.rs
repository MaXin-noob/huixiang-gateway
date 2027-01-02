use super::{
    myts::{self, Collection, Saved, Synced},
    net::Net,
    proto::R,
};
use crate::{
    storage::{Storage, auth::AuthStore},
    websocket::outbound_queue::{Offer, OutboundQueue},
};
use rand_core::{OsRng, RngCore};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use zeroize::Zeroizing;
pub fn random(n: usize) -> String {
    let mut b = vec![0; n];
    OsRng.fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}
pub async fn db<T: Send + 'static>(
    st: &Storage,
    f: impl FnOnce(&mut AuthStore) -> rusqlite::Result<T> + Send + 'static,
) -> R<T> {
    st.auth
        .as_ref()
        .ok_or("NO_DB")?
        .call(move |db| f(db.as_mut().ok_or("NO_DB")?).map_err(|_| "DB_ERROR".into()))
        .await
        .map_err(|_| "DB_BUSY")?
}
pub async fn has_db(st: &Storage) -> bool {
    st.auth.as_ref().is_some() && db(st, |_| Ok(())).await.is_ok()
}
type Remembered = HashMap<String, (Instant, Saved)>;
#[derive(Clone)]
pub struct Accounts {
    pub net: Net,
    pub ttl: Duration,
    remember: Arc<Mutex<Remembered>>,
    tabs: Arc<Mutex<HashMap<String, Weak<Tab>>>>,
    pub provider: Arc<super::oauth::Config>,
}
impl Default for Accounts {
    fn default() -> Self {
        Self {
            net: Default::default(),
            ttl: Duration::from_secs(30 * 86400),
            remember: Default::default(),
            tabs: Default::default(),
            provider: Default::default(),
        }
    }
}
impl Accounts {
    pub fn from_env() -> Self {
        Self {
            ttl: Duration::from_secs(
                std::env::var("ACCOUNT_REMEMBER_DAYS")
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(30)
                    .clamp(0, 3650) as u64
                    * 86400,
            ),
            provider: Arc::new(super::oauth::Config::from_env()),
            ..Default::default()
        }
    }
    pub fn get(&self, id: &str) -> Option<Saved> {
        let mut t = self.remember.lock().unwrap();
        let (exp, s) = t.get(id)?;
        if *exp > Instant::now() {
            return Some(s.clone());
        }
        t.remove(id);
        None
    }
    pub fn put(&self, s: Saved) -> Option<String> {
        if self.ttl.is_zero() {
            return None;
        }
        let mut t = self.remember.lock().unwrap();
        let now = Instant::now();
        t.retain(|_, e| e.0 > now);
        if t.len() >= 4096 {
            return None;
        }
        let id = random(24);
        t.insert(id.clone(), (now + self.ttl, s));
        Some(id)
    }
    pub fn forget(&self, id: &str) {
        self.remember.lock().unwrap().remove(id);
    }
    pub fn tab(&self, token: &str) -> Option<Arc<Tab>> {
        self.tabs.lock().unwrap().get(token)?.upgrade()
    }
    pub fn register(
        &self,
        token: &str,
        out: OutboundQueue,
        store: Storage,
        cleanup: TaskTracker,
    ) -> Arc<Tab> {
        let t = Arc::new(Tab {
            hub: self.clone(),
            file: token.into(),
            device: format!("web-{}", random(16)),
            out,
            store,
            inner: Default::default(),
            tasks: TaskTracker::new(),
            cleanup,
            uploads: Arc::new(tokio::sync::Semaphore::new(1)),
            matrix: Default::default(),
        });
        self.tabs
            .lock()
            .unwrap()
            .insert(token.into(), Arc::downgrade(&t));
        t
    }
}
#[derive(Default)]
struct Inner {
    phase: Option<&'static str>,
    saved: Option<Saved>,
    cookie: Option<String>,
    scope: CancellationToken,
    avatar: String,
    ids: Vec<Synced>,
    err: Option<String>,
    ids_err: Option<String>,
    loading: bool,
    working: bool,
    contacts: Vec<Value>,
}
pub struct Tab {
    pub hub: Accounts,
    file: String,
    pub device: String,
    out: OutboundQueue,
    store: Storage,
    inner: Mutex<Inner>,
    pub tasks: TaskTracker,
    cleanup: TaskTracker,
    uploads: Arc<tokio::sync::Semaphore>,
    pub matrix: super::matrix::Controller,
}
impl Tab {
    pub fn push(&self, v: Value) {
        if self
            .out
            .control(axum::extract::ws::Message::Text(v.to_string().into()))
            != Offer::Accepted
        {
            self.out.abort()
        }
    }
    pub fn present(&self) -> bool {
        let i = self.inner.lock().unwrap();
        i.saved.is_some() || i.phase == Some("busy")
    }
    pub fn snapshot(&self) -> Option<Saved> {
        self.inner.lock().unwrap().saved.clone()
    }
    pub fn account_scope(&self) -> CancellationToken {
        self.inner.lock().unwrap().scope.clone()
    }
    pub fn contact(&self, id: &str) -> Option<String> {
        self.inner
            .lock()
            .unwrap()
            .contacts
            .iter()
            .find(|v| v["id"] == id || v["matrixId"] == id)
            .and_then(|v| v["matrixId"].as_str())
            .map(str::to_string)
    }
    pub fn synced(&self, selected: &str) -> Option<String> {
        let i = self.inner.lock().unwrap();
        if i.saved.is_none() || i.loading || i.ids_err.is_some() {
            return None;
        }
        selected_identity(&i.ids, selected)
    }
    fn state(&self, i: &Inner) {
        self.push(json!({"t":"account","phase":i.phase.unwrap_or("guest"),"username":i.saved.as_ref().map(|s|s.username.as_str()).unwrap_or(""),"email":i.saved.as_ref().map(|s|s.email.as_str()).unwrap_or(""),"avatarUrl":i.avatar,"identities":i.ids.iter().map(|v|json!({"id":v.id,"name":v.name,"nickname":v.nickname,"ts6Uid":v.ts6_uid})).collect::<Vec<_>>(),"identitiesLoading":i.loading,"identitiesError":i.ids_err,"error":i.err,"fileToken":self.file}))
    }
    fn list(&self, t: &str, items: &[Value], err: Option<String>, loading: bool) {
        self.push(json!({"t":t,"items":items,"error":err,"loading":loading}))
    }
    fn apply(&self, scope: &CancellationToken, f: impl FnOnce(&mut Inner)) {
        let mut i = self.inner.lock().unwrap();
        if !scope.is_cancelled() {
            f(&mut i)
        }
    }
    pub fn start(
        self: &Arc<Self>,
        input: Option<(String, Zeroizing<String>, Zeroizing<String>)>,
        resume: Option<(String, Saved)>,
    ) {
        let mut i = self.inner.lock().unwrap();
        if i.phase == Some("busy") || i.saved.is_some() {
            return;
        }
        i.scope.cancel();
        *i = Inner::default();
        let scope = i.scope.clone();
        i.phase = Some("busy");
        self.state(&i);
        drop(i);
        let t = self.clone();
        self.tasks.spawn(async move {
            let work = async {
                let restored = resume.is_some();
                let r = if let Some((id, s)) = resume {
                    t.apply(&scope, |i| i.cookie = Some(id));
                    match myts::valid(&t.hub.net, &s).await {
                        Ok(true) => Ok(s),
                        Ok(false) => Err("MYTS_103".into()),
                        Err(e) => Err(e),
                    }
                } else if let Some((email, p, o)) = input {
                    myts::login(&t.hub.net, email, p, o, t.device.clone()).await
                } else {
                    return;
                };
                match r {
                    Ok(s) => {
                        t.apply(&scope, |i| {
                            i.phase = Some("signedIn");
                            i.saved = Some(s.clone());
                            i.working = true;
                            i.loading = true;
                            t.state(i);
                            if !restored && let Some(id) = t.hub.put(s.clone()) {
                                i.cookie = Some(id.clone());
                                t.push(json!({"t":"remember","resume":id}))
                            }
                        });
                        t.load(&scope, &s).await
                    }
                    Err(e) => t.apply(&scope, |i| {
                        if e == "MYTS_103"
                            && let Some(id) = i.cookie.take()
                        {
                            t.hub.forget(&id)
                        }
                        i.phase = None;
                        i.err = Some(e);
                        t.state(i);
                        t.list("bookmarks", &[], None, false);
                        t.list("contacts", &[], None, false)
                    }),
                }
            };
            tokio::select! {biased;_=scope.cancelled()=>{},_=work=>{}}
        });
    }
    async fn load(&self, scope: &CancellationToken, s: &Saved) {
        let net = &self.hub.net;
        let mut lookups = Vec::new();
        let (prof, ids, book, con) = tokio::join!(
            myts::profile(net, s),
            myts::collection(net, s, true),
            myts::collection(net, s, false),
            myts::contacts(net, s)
        );
        self.apply(scope, |i| {
            if let Ok((n, e, a)) = prof
                && let Some(ref mut s) = i.saved
            {
                if !n.is_empty() {
                    s.username = n
                }
                if !e.is_empty() {
                    s.email = e
                }
                i.avatar = a;
                if let Some(id) = &i.cookie
                    && let Some(entry) = self.hub.remember.lock().unwrap().get_mut(id)
                {
                    entry.1 = s.clone()
                }
            }
            match ids {
                Ok(Collection::Identities(v)) => {
                    i.ids = v;
                    i.ids_err = None
                }
                Err(e) => {
                    i.ids.clear();
                    i.ids_err = Some(e)
                }
                _ => {}
            }
            i.loading = false;
            self.state(i);
            match book {
                Ok(Collection::Bookmarks(v)) => self.list("bookmarks", &v, None, false),
                Err(e) => self.list("bookmarks", &[], Some(e), false),
                _ => {}
            }
            match con {
                Ok((v, ids)) => {
                    lookups = ids;
                    i.contacts = v;
                    self.list("contacts", &i.contacts, None, false)
                }
                Err(e) => {
                    i.contacts.clear();
                    self.list("contacts", &[], Some(e), false)
                }
            }
        });
        use futures_util::StreamExt;
        let mut names = futures_util::stream::iter(lookups)
            .map(|id| async move {
                let name = myts::contact_name(net, &id).await;
                (id, name)
            })
            .buffer_unordered(4);
        let name_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        while let Ok(Some((id, name))) = tokio::time::timeout_at(name_deadline, names.next()).await
        {
            let Some(name) = name else { continue };
            self.apply(scope, |i| {
                for c in &mut i.contacts {
                    if c["matrixId"] == id {
                        let identifier = c["id"].as_str().unwrap_or("");
                        c["subtitle"] = json!(if identifier == id || identifier == name {
                            ""
                        } else {
                            identifier
                        });
                        c["name"] = json!(name)
                    }
                }
                self.list("contacts", &i.contacts, None, false)
            })
        }
        self.apply(scope, |i| i.working = false);
    }
    pub fn refresh(self: &Arc<Self>) {
        let mut i = self.inner.lock().unwrap();
        let Some(s) = i.saved.clone() else { return };
        if i.working {
            return;
        }
        i.working = true;
        i.loading = true;
        i.ids.clear();
        let scope = i.scope.clone();
        self.state(&i);
        drop(i);
        let t = self.clone();
        self.tasks.spawn(async move {
            tokio::select! {biased;_=scope.cancelled()=>{},_=t.load(&scope,&s)=>{}}
        });
    }
    pub fn request(self: &Arc<Self>, v: &Value) {
        let val = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match v["act"].as_str() {
            Some("login") => self.start(
                Some((
                    val("email"),
                    Zeroizing::new(val("password")),
                    Zeroizing::new(val("otp")),
                )),
                None,
            ),
            Some("logout") => self.logout(),
            Some("refresh") => self.refresh(),
            _ => {}
        }
    }
    pub fn logout(self: &Arc<Self>) {
        let mut i = self.inner.lock().unwrap();
        i.scope.cancel();
        self.matrix.stop();
        self.push(serde_json::json!({"t":"cloud","phase":"idle","connected":false,"userId":"","error":null,"errorText":null}));
        let old = i.saved.take();
        if let Some(id) = i.cookie.take() {
            self.hub.forget(&id)
        }
        *i = Inner::default();
        self.state(&i);
        self.list("bookmarks", &[], None, false);
        self.list("contacts", &[], None, false);
        drop(i);
        if let Some(s) = old {
            let net = self.hub.net.clone();
            let store = self.store.clone();
            // Explicit logout must not lose upstream revocation if the tab immediately closes.
            self.cleanup.spawn(async move {
                let work = async {
                    let n = s.username.clone();
                    let bound = store.auth.is_some()
                        && db(&store, move |d| {
                            Ok(d.find_binding(&n)?.is_some() || !d.find_mapay(&n)?.is_empty())
                        })
                        .await
                        .unwrap_or(false);
                    if !bound {
                        let _ = net
                            .rpc(
                                "authentication",
                                "deleteSession",
                                super::proto::string(1, &s.token),
                            )
                            .await;
                    }
                };
                let _ = tokio::time::timeout(Duration::from_secs(8), work).await;
            });
        }
    }
    pub fn avatar_lease(&self) -> R<(tokio::sync::OwnedSemaphorePermit, CancellationToken, Saved)> {
        let i = self.inner.lock().unwrap();
        let saved = i.saved.clone().ok_or("MYTS_103")?;
        let permit = self
            .uploads
            .clone()
            .try_acquire_owned()
            .map_err(|_| "AVATAR_TIMEOUT")?;
        Ok((permit, i.scope.clone(), saved))
    }
    pub async fn avatar(
        self: &Arc<Self>,
        scope: CancellationToken,
        s: Saved,
        png: Option<Vec<u8>>,
    ) -> R<()> {
        tokio::select! {biased;_=scope.cancelled()=>Err("MYTS_103".into()),r=myts::set_avatar(&self.hub.net,&s,png)=>{r?;self.refresh();Ok(())}}
    }
    pub async fn close(&self) {
        self.hub.tabs.lock().unwrap().remove(&self.file);
        {
            let mut i = self.inner.lock().unwrap();
            i.scope.cancel();
            *i = Inner::default();
        }
        self.matrix.stop();
        self.tasks.close();
        self.tasks.wait().await
    }
}

fn selected_identity(ids: &[Synced], selected: &str) -> Option<String> {
    let mut defaults = ids.iter().filter(|v| v.name == "Default");
    if let Some(d) = defaults.next()
        && defaults.next().is_none()
    {
        return Some(d.encoded.clone());
    }
    ids.iter()
        .find(|v| v.id == selected)
        .map(|v| v.encoded.clone())
}
#[cfg(test)]
mod identity_selection {
    use super::*;
    #[test]
    fn only_a_single_exact_default_precedes_an_explicit_choice() {
        let mk = |id: &str, name: &str| Synced {
            id: id.into(),
            name: name.into(),
            nickname: String::new(),
            ts6_uid: String::new(),
            encoded: format!("fixture:{id}"),
        };
        let mut items = vec![mk("one", "default"), mk("two", "Default")];
        assert_eq!(
            selected_identity(&items, "one").as_deref(),
            Some("fixture:two")
        );
        items.push(mk("three", "Default"));
        assert_eq!(
            selected_identity(&items, "one").as_deref(),
            Some("fixture:one")
        );
        assert!(selected_identity(&items, "absent").is_none());
        assert!(selected_identity(&[], "").is_none());
    }
}
