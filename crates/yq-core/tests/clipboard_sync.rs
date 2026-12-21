use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Semaphore, mpsc, watch};

use yq_core::clipboard::run_clipboard_sync_with;
use yq_core::protocol::{CLIPBOARD_MAX_LEN, ClipboardMessage};
use yq_core::testutil::FakeClipboard;

const POLL: Duration = Duration::from_millis(20);

/// 一侧的同步任务：它的假剪贴板、开关和结束信号。
struct Handle {
    clip: Arc<FakeClipboard>,
    enabled: watch::Sender<bool>,
    /// 任务返回时放出一个许可；一直是 0 说明任务还在跑。
    done: Arc<Semaphore>,
}

async fn start(
    text: Option<&str>,
    on: bool,
    outgoing: mpsc::Sender<ClipboardMessage>,
    incoming: mpsc::Receiver<ClipboardMessage>,
) -> Handle {
    let clip = Arc::new(FakeClipboard::new(text));
    let (enabled, enabled_rx) = watch::channel(on);
    let done = Arc::new(Semaphore::new(0));
    let task_done = Arc::clone(&done);
    let task_clip = Arc::clone(&clip);
    tokio::spawn(async move {
        run_clipboard_sync_with(Box::new(task_clip), outgoing, incoming, enabled_rx, POLL).await;
        task_done.add_permits(1);
    });
    // 让出一步：运行时在此期间轮询同步任务，它的启动基线先于测试里第一次复制被取走。
    tokio::task::yield_now().await;
    Handle {
        clip,
        enabled,
        done,
    }
}

/// 等到 `f` 为真，最多 `secs` 秒。
async fn until(secs: f64, what: &str, f: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(secs);
    while !f() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(POLL).await;
    }
}

fn is_empty(rx: &mut mpsc::Receiver<ClipboardMessage>) -> bool {
    matches!(rx.try_recv(), Err(mpsc::error::TryRecvError::Empty))
}

async fn next(rx: &mut mpsc::Receiver<ClipboardMessage>) -> ClipboardMessage {
    tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("no message within 2 s")
        .unwrap()
}

#[tokio::test]
async fn local_copy_reaches_the_remote_side() {
    // 两侧真接起来：A 发出的进 B 的收到，反过来也一样。
    let (a_to_b_tx, a_to_b_rx) = mpsc::channel(16);
    let (b_to_a_tx, b_to_a_rx) = mpsc::channel(16);
    let a = start(None, true, a_to_b_tx, b_to_a_rx).await;
    let b = start(None, true, b_to_a_tx, a_to_b_rx).await;
    a.clip.user_copies("hello");
    until(2.0, "B's clipboard to hold the copy", || {
        b.clip.text().as_deref() == Some("hello")
    })
    .await;
    b.clip.user_copies("back");
    until(2.0, "A's clipboard to hold the answer", || {
        a.clip.text().as_deref() == Some("back")
    })
    .await;
    // 两边都写了一次，谁也没有来回弹。
    tokio::time::sleep(POLL * 10).await;
    assert_eq!(a.clip.set_count(), 1);
    assert_eq!(b.clip.set_count(), 1);
}

#[tokio::test]
async fn remote_text_is_not_sent_back() {
    let (outgoing_tx, mut outgoing) = mpsc::channel(16);
    let (incoming_tx, incoming) = mpsc::channel(16);
    let a = start(Some("old"), true, outgoing_tx, incoming).await;
    incoming_tx
        .send(ClipboardMessage::Text("from remote".into()))
        .await
        .unwrap();
    until(2.0, "A's clipboard to hold the remote text", || {
        a.clip.text().as_deref() == Some("from remote")
    })
    .await;
    // 过了五个轮询周期：A 自己写入引起的序列号变化没有让它再发一遍
    tokio::time::sleep(POLL * 5).await;
    assert!(is_empty(&mut outgoing));
    assert_eq!(a.clip.set_count(), 1);
}

#[tokio::test]
async fn nothing_flows_until_sync_is_enabled() {
    let (outgoing_tx, mut outgoing) = mpsc::channel(16);
    let (incoming_tx, incoming) = mpsc::channel(16);
    let a = start(None, false, outgoing_tx, incoming).await;
    a.clip.user_copies("secret");
    // 开着的那一侧发来的消息，关着的一侧也不写进剪贴板
    incoming_tx
        .send(ClipboardMessage::Text("remote".into()))
        .await
        .unwrap();
    tokio::time::sleep(POLL * 5).await;
    assert!(is_empty(&mut outgoing));
    assert_eq!(
        a.clip.text().as_deref(),
        Some("secret"),
        "the remote text was not written: the sync is off"
    );
    a.enabled.send(true).unwrap();
    // 打开开关时在剪贴板里的内容不算新变化，不发
    tokio::time::sleep(POLL * 5).await;
    assert!(is_empty(&mut outgoing));
    a.clip.user_copies("later");
    assert_eq!(
        next(&mut outgoing).await,
        ClipboardMessage::Text("later".into())
    );
}

#[tokio::test]
async fn text_present_before_enabling_is_not_sent() {
    let (outgoing_tx, mut outgoing) = mpsc::channel(16);
    let (_incoming_tx, incoming) = mpsc::channel(16);
    let a = start(Some("old"), false, outgoing_tx, incoming).await;
    a.enabled.send(true).unwrap();
    tokio::time::sleep(POLL * 5).await;
    assert!(is_empty(&mut outgoing));
}

#[tokio::test]
async fn changes_between_two_polls_send_only_the_latest() {
    let (outgoing_tx, mut outgoing) = mpsc::channel(16);
    let (_incoming_tx, incoming) = mpsc::channel(16);
    let a = start(None, true, outgoing_tx, incoming).await;
    a.clip.user_copies("first");
    a.clip.user_copies("second");
    assert_eq!(
        next(&mut outgoing).await,
        ClipboardMessage::Text("second".into())
    );
    tokio::time::sleep(POLL * 5).await;
    assert!(is_empty(&mut outgoing));
}

#[tokio::test]
async fn oversized_text_is_not_sent() {
    let (outgoing_tx, mut outgoing) = mpsc::channel(16);
    let (_incoming_tx, incoming) = mpsc::channel(16);
    let a = start(None, true, outgoing_tx, incoming).await;
    a.clip.user_copies(&"x".repeat(CLIPBOARD_MAX_LEN + 1));
    tokio::time::sleep(POLL * 5).await;
    assert!(is_empty(&mut outgoing));
    // 之后正常的复制照发
    a.clip.user_copies("ok");
    assert_eq!(
        next(&mut outgoing).await,
        ClipboardMessage::Text("ok".into())
    );
}

#[tokio::test]
async fn a_failed_read_is_tried_again_on_the_next_poll() {
    let (outgoing_tx, mut outgoing) = mpsc::channel(16);
    let (_incoming_tx, incoming) = mpsc::channel(16);
    let a = start(None, true, outgoing_tx, incoming).await;
    // 剪贴板被别的程序占着：这一轮读不到文字。
    a.clip.fail_next_read();
    a.clip.user_copies("kept");
    // 读失败的那一轮不记序列号，下一轮再读，照发。
    assert_eq!(
        next(&mut outgoing).await,
        ClipboardMessage::Text("kept".into())
    );
    assert_eq!(a.done.available_permits(), 0);
}
