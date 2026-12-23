//! The Windows clipboard test. It replaces the clipboard's content and, at
//! the end, puts back only the text that was there before — an image or a
//! file list that was on the clipboard is gone afterwards. So it never runs
//! by default:
//! `cargo test -p yq-platform-windows -j 6 --test clipboard -- --ignored --nocapture`
//! Run it only on an unlocked desktop with the user away.
use yq_core::platform::Clipboard;
use yq_platform_windows::clipboard::WinClipboard;

#[test]
#[ignore = "会改写系统剪贴板"]
fn text_written_by_one_handle_is_read_by_another_and_bumps_the_sequence() {
    let writer = WinClipboard::new();
    let reader = WinClipboard::new();
    let before = reader.sequence().unwrap();
    let previous = reader.text().unwrap();
    let marker = format!("YQdesk 剪贴板测试 {}", std::process::id());
    writer.set_text(&marker).unwrap();
    assert_ne!(
        reader.sequence().unwrap(),
        before,
        "the sequence number did not change"
    );
    assert_eq!(reader.text().unwrap().as_deref(), Some(marker.as_str()));
    if let Some(text) = previous {
        writer.set_text(&text).unwrap();
    }
}
