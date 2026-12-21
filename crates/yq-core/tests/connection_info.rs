mod common;
use yq_core::testutil::{connected_pair, settle_clock};
use yq_core::transport::controller::PathKind;

#[tokio::test]
async fn a_loopback_connection_is_direct_with_an_rtt() {
    let (_remote, session) = connected_pair().await;
    settle_clock(&session).await;
    let info = session.connection_info();
    assert_eq!(info.path, PathKind::Direct);
    assert!(
        info.rtt_ms.is_some_and(|ms| ms >= 0.0),
        "rtt: {:?}",
        info.rtt_ms
    );
    assert_eq!(info.lost_fraction, Some(0.0));
}
