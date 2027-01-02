//! A bounded mailbox with one dedicated blocking owner. No disk I/O on the Tokio runtime.
use tokio::sync::{mpsc, oneshot};
type Job<T> = Box<dyn FnOnce(&mut T) + Send>;
enum Message<T> {
    Run(Job<T>),
    Stop(oneshot::Sender<()>),
}
pub struct Worker<T> {
    tx: mpsc::Sender<Message<T>>,
}
impl<T> Clone for Worker<T> {
    fn clone(&self) -> Self {
        Self {
            tx: self.tx.clone(),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerError {
    Busy,
    Closed,
}
impl<T: Send + 'static> Worker<T> {
    pub fn start(name: &str, capacity: usize, init: impl FnOnce() -> T + Send + 'static) -> Self {
        let (tx, mut rx) = mpsc::channel::<Message<T>>(capacity);
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let mut data = init();
                while let Some(msg) = rx.blocking_recv() {
                    match msg {
                        Message::Run(job) => job(&mut data),
                        Message::Stop(done) => {
                            rx.close();
                            while let Some(msg) = rx.blocking_recv() {
                                match msg {
                                    Message::Run(job) => job(&mut data),
                                    Message::Stop(other) => {
                                        let _ = other.send(());
                                    }
                                }
                            }
                            drop(data);
                            let _ = done.send(());
                            break;
                        }
                    }
                }
            })
            .expect("storage worker thread");
        Self { tx }
    }
    pub fn submit(&self, job: impl FnOnce(&mut T) + Send + 'static) -> Result<(), WorkerError> {
        self.tx
            .try_send(Message::Run(Box::new(job)))
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => WorkerError::Busy,
                mpsc::error::TrySendError::Closed(_) => WorkerError::Closed,
            })
    }
    pub async fn call<R: Send + 'static>(
        &self,
        job: impl FnOnce(&mut T) -> R + Send + 'static,
    ) -> Result<R, WorkerError> {
        let (tx, rx) = oneshot::channel();
        self.submit(move |v| {
            if !tx.is_closed() {
                let _ = tx.send(job(v));
            }
        })?;
        rx.await.map_err(|_| WorkerError::Closed)
    }
    pub async fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Message::Stop(tx)).await.is_ok() {
            let _ = rx.await;
        }
    }
}
