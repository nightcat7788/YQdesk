//! `relay_mode_for`：主控端的中继模式跟着票据走。票据带中继地址就走默认
//! （公共中继 + DNS 查询）端点；不带就从禁用中继的端点拨号——被控端用
//! `--relay disabled` 时，主控端也一个包都不发给公共网络。

use iroh::{EndpointAddr, SecretKey};
use yq_app_desktop::controller::relay_mode_for;
use yq_core::ticket::{TICKET_TTL, generate_token, new_ticket};
use yq_core::transport::RelayOpt;

#[test]
fn ticket_without_a_relay_keeps_the_controller_off_the_network() {
    let addr = EndpointAddr::new(SecretKey::generate().public());
    let ticket = new_ticket(addr, generate_token().unwrap(), TICKET_TTL).unwrap();
    assert_eq!(relay_mode_for(&ticket), RelayOpt::Disabled);
}

#[test]
fn ticket_with_a_relay_dials_from_the_default_endpoint() {
    let addr = EndpointAddr::new(SecretKey::generate().public())
        .with_relay_url("https://relay.example.com".parse().unwrap());
    let ticket = new_ticket(addr, generate_token().unwrap(), TICKET_TTL).unwrap();
    assert_eq!(relay_mode_for(&ticket), RelayOpt::Default);
}
