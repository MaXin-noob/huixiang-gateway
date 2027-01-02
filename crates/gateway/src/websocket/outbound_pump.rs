use super::outbound_queue::{MAX_AGE, OutboundQueue, Output};
use axum::extract::ws::Message;
use futures_util::{Sink, SinkExt};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);
/// A single socket writer; protected overflow interrupts a pending send immediately.
pub async fn run<S>(mut sink: S, queue: OutboundQueue, done: CancellationToken)
where
    S: Sink<Message> + Unpin,
{
    let cancel = queue.cancel_token();
    loop {
        let entry = tokio::select! {biased;_=cancel.cancelled()=>break,entry=queue.take()=>entry};
        let Some(entry) = entry else { break };
        if !queue.current(&entry) {
            continue;
        }
        let ordinary = entry.ordinary();
        let voice = entry.is_voice();
        let wait = entry.age();
        let deadline = if ordinary {
            MAX_AGE.saturating_sub(wait)
        } else {
            WRITE_TIMEOUT
        };
        if deadline.is_zero() {
            queue.expired_in_flight();
            continue;
        }
        let finish = matches!(&entry.output, Output::Finish(_));
        let result = tokio::select! {
            biased;
            _=cancel.cancelled()=>break,
            result=tokio::time::timeout(deadline,async {
                match entry.output{
                    Output::Message(msg)|Output::Finish(Some(msg))=>sink.send(msg).await,
                    Output::Flush|Output::Finish(None)=>sink.flush().await,
                }
            })=>result,
        };
        match result {
            Ok(Ok(())) => queue.written(voice, ordinary, wait),
            Ok(Err(_)) => {
                queue.abort();
                break;
            }
            Err(_) => {
                queue.slow_writer();
                break;
            }
        }
        if finish {
            break;
        }
    }
    done.cancel();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::websocket::outbound_queue::Offer;
    use std::{
        pin::Pin,
        task::{Context, Poll},
    };
    struct Blocked {
        started: CancellationToken,
        dropped: CancellationToken,
    }
    impl Drop for Blocked {
        fn drop(&mut self) {
            self.dropped.cancel();
        }
    }
    impl Sink<Message> for Blocked {
        type Error = ();
        fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            self.started.cancel();
            Poll::Pending
        }
        fn start_send(self: Pin<&mut Self>, _: Message) -> Result<(), ()> {
            panic!("blocked")
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            Poll::Pending
        }
        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            Poll::Pending
        }
    }
    #[tokio::test]
    async fn blocked_writer_is_cancelled_and_only_slow_queue_closes() {
        let slow = OutboundQueue::new(3);
        let normal = OutboundQueue::new(3);
        let started = CancellationToken::new();
        let dropped = CancellationToken::new();
        let done = CancellationToken::new();
        let task = tokio::spawn(run(
            Blocked {
                started: started.clone(),
                dropped: dropped.clone(),
            },
            slow.clone(),
            done.clone(),
        ));
        assert_eq!(
            slow.control(Message::Text("in flight".into())),
            Offer::Accepted
        );
        tokio::time::timeout(Duration::from_secs(2), started.cancelled())
            .await
            .unwrap();
        for i in 0..3 {
            assert_eq!(
                slow.control(Message::Text(format!("control-{i}").into())),
                Offer::Accepted
            );
        }
        assert_eq!(
            slow.control(Message::Text("must not drop".into())),
            Offer::Slow
        );
        assert_eq!(slow.control(Message::Text("later".into())), Offer::Closed);
        tokio::time::timeout(Duration::from_secs(1), done.cancelled())
            .await
            .unwrap();
        task.await.unwrap();
        assert!(dropped.is_cancelled());
        assert_eq!(slow.stats().protected_failures, 1);
        assert_eq!(slow.stats().slow_disconnects, 1);
        assert_eq!(slow.stats().size, 0);
        assert_eq!(
            normal.control(Message::Text("healthy".into())),
            Offer::Accepted
        );
        assert!(
            matches!(normal.take().await.unwrap().output,Output::Message(Message::Text(t)) if t.as_str()=="healthy")
        );
        assert_eq!(normal.stats().slow_disconnects, 0);
    }
}
