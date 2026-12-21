//! 节点身份的持久性：同一个数据目录，两次启动，节点公钥必须不变。
//! 需要桌面会话和显卡，默认忽略：
//! `cargo test -p yq-app-desktop --test node_key -- --ignored --nocapture`。

mod common;
use common::*;

#[test]
#[ignore = "需要桌面会话和显卡"]
fn the_node_key_survives_a_second_start() {
    let exe = env!("CARGO_BIN_EXE_yq-app-desktop");
    let data_dir = test_data_dir();
    let first = node_id(exe, data_dir.path());
    let again = node_id(exe, data_dir.path());
    assert_eq!(
        first, again,
        "the node id changed between two starts with the same data dir"
    );
}

/// 起一次被控端，从它打印的票据里取节点公钥，然后结束进程。
fn node_id(exe: &str, data_dir: &std::path::Path) -> String {
    let mut controlled = start_controlled(exe, &[], &[("YQDESK_DATA_DIR", data_dir)]);
    let ticket =
        yq_core::ticket::Ticket::decode_from_string(&read_ticket(&mut controlled)).unwrap();
    ticket.addr.id.to_string()
}
