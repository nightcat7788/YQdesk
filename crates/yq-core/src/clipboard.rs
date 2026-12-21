//! Text clipboard sync between the two ends, in both directions at once.
//!
//! [`run_clipboard_sync_with`] owns one side's sync loop. It polls the local
//! clipboard's [`Clipboard::sequence`] and sends the text whenever it
//! changed; what the peer sends is written into the local clipboard — and
//! the sequence number that write itself produced is recorded, so the loop
//! never sends its own write back. The switch is off by default: nothing
//! flows until [`watch`] says it is enabled, and the content that was
//! already in the clipboard when the switch opens does not count as a new
//! copy. A read failure (another program holding the clipboard) is retried
//! on the next poll; a failed read never advances the recorded sequence
//! number, so the copy is not lost. The loop ends when the incoming channel
//! ends (the session is over) or when a send fails (the peer is gone).
//!
//! The four wiring functions move the messages between the sync loop's
//! plain channels and the two sessions: [`send_controller_clipboard`] and
//! [`send_controlled_clipboard`] push what the local loop produced to the
//! peer, [`receive_controller_clipboard`] and [`read_clipboard_stream`]
//! feed what the peer sent into the local loop.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::RecvStream;
use tokio::sync::{mpsc, watch};
use tracing::{debug, warn};

use crate::platform::Clipboard;
use crate::protocol::{CLIPBOARD_MAX_LEN, ClipboardMessage, encode_clipboard, read_clipboard};
use crate::transport::controlled::ControlledSession;
use crate::transport::controller::ControllerSession;

/// The length prefix of the input/clipboard frame format (protocol::input):
/// `[u32 little-endian length][bincode body]`.
const LEN_PREFIX: usize = 4;

/// How often the local clipboard's sequence number is polled in production.
pub const CLIPBOARD_POLL: Duration = Duration::from_millis(250);

/// [`run_clipboard_sync_with`] at the production poll interval.
pub fn run_clipboard_sync(
    clip: Box<dyn Clipboard>,
    outgoing: mpsc::Sender<ClipboardMessage>,
    incoming: mpsc::Receiver<ClipboardMessage>,
    enabled: watch::Receiver<bool>,
) -> impl Future<Output = ()> + Send {
    run_clipboard_sync_with(clip, outgoing, incoming, enabled, CLIPBOARD_POLL)
}

/// One side's clipboard sync loop. `enabled` starts out `false`; the caller
/// flips it through its `watch::Sender` when the user turns the sync on.
pub async fn run_clipboard_sync_with(
    clip: Box<dyn Clipboard>,
    outgoing: mpsc::Sender<ClipboardMessage>,
    mut incoming: mpsc::Receiver<ClipboardMessage>,
    mut enabled: watch::Receiver<bool>,
    poll: Duration,
) {
    // 启动基线：此刻剪贴板里的内容不算新变化，`last_text` 是最后一次发出的文字。
    let mut last_seq = current_seq(&*clip, 0);
    let mut last_text: Option<String> = None;
    // 开关的本地镜像，只在 changed() 里推进：这样一轮轮询永远不会在开关已
    // 经打开、基线还没重取的窗口里跑起来——那个窗口会把打开开关那一刻就在
    // 剪贴板里的内容当成新复制发出去。
    let mut sync_on = *enabled.borrow();
    // `changed()` 在开关的发送端没了之后一直报错；把这一支关掉，按最后一
    // 次的值继续（输入循环对数据报支用的是同一个模式）。
    let mut watch_open = true;
    let mut timer = tokio::time::interval(poll);
    loop {
        tokio::select! {
            _ = timer.tick(), if sync_on => {
                let seq = match clip.sequence() {
                    Ok(seq) => seq,
                    Err(e) => {
                        warn!(error = %e, "reading the clipboard sequence failed");
                        continue;
                    }
                };
                if seq == last_seq {
                    continue;
                }
                let text = match clip.text() {
                    // 读失败的那一轮不记序列号：下一轮再读一次，内容不会丢。
                    Err(e) => {
                        warn!(error = %e, "reading the clipboard text failed; retrying next poll");
                        continue;
                    }
                    Ok(text) => text,
                };
                // 读成功了：这个序列号的内容已经看过。
                last_seq = seq;
                let Some(text) = text else { continue };
                if text.is_empty() || last_text.as_deref() == Some(text.as_str()) {
                    continue;
                }
                // 上限按编码后的帧正文算，不按文字本身的字节数：正文里还有
                // 变体标签和长度前缀，按字节数放行差几个字节就会在对端被拒
                // 成 TooLarge。编码失败（同样是装不下）也在这里就地拒绝。
                let frame = match encode_clipboard(&ClipboardMessage::Text(text.clone())) {
                    Ok(frame) => frame,
                    Err(e) => {
                        warn!(error = %e, "encoding the clipboard text failed; not sending it");
                        continue;
                    }
                };
                if frame.len() > CLIPBOARD_MAX_LEN + LEN_PREFIX {
                    warn!("not sending clipboard text longer than CLIPBOARD_MAX_LEN");
                    continue;
                }
                // 发送失败说明对端没了，整个循环结束。
                if outgoing.send(ClipboardMessage::Text(text.clone())).await.is_err() {
                    return;
                }
                last_text = Some(text);
            }
            msg = incoming.recv() => match msg {
                Some(ClipboardMessage::Text(text)) => {
                    // 开关关着就丢掉这条消息，不写进剪贴板。
                    if !sync_on {
                        continue;
                    }
                    if let Err(e) = clip.set_text(&text) {
                        warn!(error = %e, "writing the remote text to the clipboard failed");
                        continue;
                    }
                    // 自己写进去的也推进了序列号——把它记下来，这一轮的变
                    // 化不再发回去。
                    last_seq = current_seq(&*clip, last_seq);
                    last_text = Some(text);
                }
                // 会话结束了，循环结束。
                None => return,
            },
            change = enabled.changed(), if watch_open => match change {
                Ok(()) => {
                    // 开关动了：重新取基线，打开开关那一刻剪贴板里已有的
                    // 内容不会被当成新变化发出去。
                    sync_on = *enabled.borrow();
                    last_seq = current_seq(&*clip, last_seq);
                    last_text = None;
                }
                Err(_) => watch_open = false,
            },
        }
    }
}

/// Reads the clipboard's sequence number, keeping `fallback` (and logging)
/// when the read fails: the loop then behaves as if nothing changed, and
/// the next poll or write reads again.
fn current_seq(clip: &dyn Clipboard, fallback: u64) -> u64 {
    match clip.sequence() {
        Ok(seq) => seq,
        Err(e) => {
            warn!(error = %e, "reading the clipboard sequence failed");
            fallback
        }
    }
}

/// Forwards everything the local sync loop produced to the controlled
/// machine. A send failure means the session is over: log it and end.
pub async fn send_controller_clipboard(
    mut outgoing: mpsc::Receiver<ClipboardMessage>,
    session: Arc<ControllerSession>,
) {
    while let Some(msg) = outgoing.recv().await {
        if let Err(e) = session.send_clipboard(&msg).await {
            warn!(error = %e, "sending a clipboard message to the controlled machine failed");
            return;
        }
    }
}

/// Forwards everything the local sync loop produced to the controller. A
/// send failure means the session is over: log it and end.
pub async fn send_controlled_clipboard(
    mut outgoing: mpsc::Receiver<ClipboardMessage>,
    session: Arc<ControlledSession>,
) {
    while let Some(msg) = outgoing.recv().await {
        if let Err(e) = session.send_clipboard(&msg).await {
            warn!(error = %e, "sending a clipboard message to the controller failed");
            return;
        }
    }
}

/// Feeds every clipboard message the controller receives into `incoming`
/// (the sync loop's channel). Ends when the session ends, or when the
/// consumer is gone.
pub async fn receive_controller_clipboard(
    session: Arc<ControllerSession>,
    incoming: mpsc::Sender<ClipboardMessage>,
) {
    while let Some(msg) = session.next_clipboard().await {
        if incoming.send(msg).await.is_err() {
            debug!("the clipboard sync loop is gone; ending the receive loop");
            return;
        }
    }
}

/// Reads the one clipboard message a controlled-side clipboard stream
/// carries and forwards it into `incoming`. A stream that cannot be read
/// (oversized, unknown, truncated) is stopped and logged — the session goes
/// on, and the peer's next copy arrives on its own stream.
pub async fn read_clipboard_stream(mut recv: RecvStream, incoming: mpsc::Sender<ClipboardMessage>) {
    match read_clipboard(&mut recv).await {
        Ok(msg) => {
            if incoming.send(msg).await.is_err() {
                debug!("the clipboard sync loop is gone; dropping the message");
            }
        }
        Err(e) => {
            warn!(error = %e, "stopping a clipboard stream that could not be read");
            let _ = recv.stop(0u32.into());
        }
    }
}
