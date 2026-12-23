use std::future::Future;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;

use crate::pin::PinStore;
use crate::transport::controller::ConnectError;

/// How long the pin alert waits for the user.
pub const PIN_ALERT_WAIT: Duration = Duration::from_secs(60);

/// The user's answer to the pin alert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinAnswer {
    Trust,
    Cancel,
}

/// The pin alert's text. `pinned` and `presented` are the two public keys
/// in the JSON string form the pin store keeps.
pub fn pin_alert_text(pinned: &str, presented: &str) -> String {
    format!(
        "上一次连接时，这台机器的公钥是：\n{}\n现在它出示的是：\n{}\n公钥变了：可能是被控端重装了系统、换了数据目录，也可能有人在冒充它。确认无误再信任。",
        unquote(pinned),
        unquote(presented)
    )
}

fn unquote(key: &str) -> &str {
    key.trim().trim_matches('"')
}

/// Runs `connect`; when the controlled side presents a key that differs
/// from the pinned one, asks the user through `answers`. "Trust" remembers
/// the presented key under the ticket's label and connects again; "Cancel",
/// or no answer within [`PIN_ALERT_WAIT`], returns the error.
///
/// The token is never at risk either way: the core checks the pin before
/// anything is said on the wire, so the first attempt ended before the
/// token left this machine.
///
/// `answers` is borrowed (`&mut`) rather than taken: the session supervisor
/// (plan Task 13) keeps the receiver in its own state and lends it to every
/// connect attempt — the attempts are sequential, so the alert can never
/// race itself, and an attempt that ends without asking keeps the receiver
/// alive for the next one.
pub async fn connect_trusting_new_key<T, F, Fut, A>(
    mut connect: F,
    pins: Option<(&PinStore, &str)>,
    answers: &mut UnboundedReceiver<PinAnswer>,
    alert: A,
) -> Result<T, ConnectError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, ConnectError>>,
    A: FnOnce(String),
{
    let (pinned, presented) = match connect().await {
        Ok(value) => return Ok(value),
        Err(ConnectError::IdentityChanged { pinned, presented }) => (pinned, presented),
        Err(error) => return Err(error),
    };
    let refused = || ConnectError::IdentityChanged {
        pinned: pinned.clone(),
        presented: presented.clone(),
    };
    let Some((store, label)) = pins else {
        return Err(refused());
    };
    alert(pin_alert_text(&pinned, &presented));
    match tokio::time::timeout(PIN_ALERT_WAIT, answers.recv()).await {
        Ok(Some(PinAnswer::Trust)) => {}
        _ => return Err(refused()),
    }
    let presented_id: iroh::EndpointId = serde_json::from_str(&presented)
        .map_err(|e| ConnectError::Pin(crate::pin::PinError::Corrupt(e.to_string())))?;
    store
        .remember(label, &presented_id)
        .map_err(ConnectError::Pin)?;
    connect().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    use tokio::sync::mpsc;

    /// An alert recorder: `(sink to hand to the connect, what it showed)`.
    fn alert_recorder() -> (Arc<Mutex<Option<String>>>, impl FnOnce(String)) {
        let seen = Arc::new(Mutex::new(None));
        let sink = Arc::clone(&seen);
        (seen, move |text| *sink.lock().unwrap() = Some(text))
    }

    #[test]
    fn the_pin_alert_shows_both_keys_without_quotes() {
        let text = pin_alert_text("\"aaaa1111\"", "\"bbbb2222\"");
        assert!(text.contains("\"aaaa1111\"".trim_matches('"')));
        assert!(text.contains("bbbb2222"));
        assert!(!text.contains('"'));
        assert!(text.contains("有人在冒充"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_trusted_new_key_is_remembered_and_the_connect_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let store = PinStore::open(dir.path()).unwrap();
        let presented = iroh::SecretKey::generate().public();
        let pinned = iroh::SecretKey::generate().public();
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(PinAnswer::Trust).unwrap();
        let alert = alert_recorder();
        let mut calls = 0;
        let outcome: Result<(), _> = connect_trusting_new_key(
            || {
                calls += 1;
                let answer = if calls == 1 {
                    Err(ConnectError::IdentityChanged {
                        pinned: serde_json::to_string(&pinned).unwrap(),
                        presented: serde_json::to_string(&presented).unwrap(),
                    })
                } else {
                    Ok(())
                };
                async move { answer }
            },
            Some((&store, "machine")),
            &mut rx,
            alert.1,
        )
        .await;
        assert!(outcome.is_ok(), "{outcome:?}");
        assert!(
            alert
                .0
                .lock()
                .unwrap()
                .as_deref()
                .is_some_and(|text| text.contains("公钥变了"))
        );
        assert_eq!(calls, 2);
        assert_eq!(
            store.check("machine", &presented).unwrap(),
            crate::pin::PinCheck::Known
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancelled_alert_returns_the_error_and_tries_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = PinStore::open(dir.path()).unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(PinAnswer::Cancel).unwrap();
        let alert = alert_recorder();
        let mut calls = 0;
        let outcome: Result<(), _> = connect_trusting_new_key(
            || {
                calls += 1;
                let answer = Err(ConnectError::IdentityChanged {
                    pinned: "\"old\"".into(),
                    presented: "\"new\"".into(),
                });
                async move { answer }
            },
            Some((&store, "machine")),
            &mut rx,
            alert.1,
        )
        .await;
        assert!(alert.0.lock().unwrap().is_some(), "the alert was not shown");
        assert!(matches!(outcome, Err(ConnectError::IdentityChanged { .. })));
        assert_eq!(calls, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn an_unanswered_alert_times_out_and_nothing_is_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let store = PinStore::open(dir.path()).unwrap();
        let (_tx, mut rx) = mpsc::unbounded_channel();
        let alert = alert_recorder();
        let started = tokio::time::Instant::now();
        let outcome: Result<(), _> = connect_trusting_new_key(
            || async {
                Err(ConnectError::IdentityChanged {
                    pinned: "\"old\"".into(),
                    presented: "\"new\"".into(),
                })
            },
            Some((&store, "machine")),
            &mut rx,
            alert.1,
        )
        .await;
        assert!(matches!(outcome, Err(ConnectError::IdentityChanged { .. })));
        assert_eq!(tokio::time::Instant::now() - started, PIN_ALERT_WAIT);
        assert_eq!(
            store
                .check("machine", &iroh::SecretKey::generate().public())
                .unwrap(),
            crate::pin::PinCheck::New
        );
    }

    #[tokio::test]
    async fn without_a_pin_store_the_error_is_returned_as_it_is() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(PinAnswer::Trust).unwrap();
        let alert = alert_recorder();
        let outcome: Result<(), _> = connect_trusting_new_key(
            || async {
                Err(ConnectError::IdentityChanged {
                    pinned: "\"old\"".into(),
                    presented: "\"new\"".into(),
                })
            },
            None,
            &mut rx,
            alert.1,
        )
        .await;
        assert!(alert.0.lock().unwrap().is_none(), "--no-pin must not ask");
        assert!(matches!(outcome, Err(ConnectError::IdentityChanged { .. })));
    }

    #[tokio::test]
    async fn a_connect_that_succeeds_is_not_asked_about() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let alert = alert_recorder();
        let outcome: Result<u8, _> =
            connect_trusting_new_key(|| async { Ok(7u8) }, None, &mut rx, alert.1).await;
        assert!(alert.0.lock().unwrap().is_none());
        assert!(matches!(outcome, Ok(7)), "{outcome:?}");
        drop(tx);
    }
}
