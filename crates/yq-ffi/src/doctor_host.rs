//! Asynchronous FFI and CLI diagnostics for the application's two allowed routes.

use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use yq_core::discovery::BEACON_PORT;
use yq_core::doctor::{DoctorItem, DoctorReport, IntranetProbes, probe_intranet};

use crate::gnb_dial::allows_gnb;
use crate::state::{
    AppState, DispatchResponse, DoctorItemSnapshot, GnbSnapshot, NetworkDoctorSnapshot, unix_ms_now,
};

pub struct DoctorHost {
    runtime: tokio::runtime::Handle,
    state: Arc<AppState>,
    in_flight: Arc<AtomicBool>,
    lan_beacon_port: u16,
}

struct DoctorRunningGuard {
    in_flight: Arc<AtomicBool>,
    state: Arc<AppState>,
}

impl Drop for DoctorRunningGuard {
    fn drop(&mut self) {
        let mut state = self.state.lock();
        if state.doctor.running {
            state.doctor.running = false;
        }
        self.in_flight.store(false, Ordering::Release);
    }
}

impl DoctorHost {
    pub(crate) fn new(runtime: tokio::runtime::Handle, state: Arc<AppState>) -> Self {
        Self {
            runtime,
            state,
            in_flight: Arc::new(AtomicBool::new(false)),
            lan_beacon_port: BEACON_PORT,
        }
    }

    #[cfg(test)]
    fn with_lan_beacon_port(mut self, port: u16) -> Self {
        self.lan_beacon_port = port;
        self
    }

    pub fn run(&self) -> DispatchResponse {
        if self.state.lock().doctor.running
            || self
                .in_flight
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return DispatchResponse::ok_msg("网络诊断正在进行中，请稍候…");
        }

        let (server, discovery) = {
            let mut s = self.state.lock();
            s.doctor.running = true;
            (s.server_url.clone(), s.lan_discovery)
        };
        let guard = DoctorRunningGuard {
            in_flight: Arc::clone(&self.in_flight),
            state: Arc::clone(&self.state),
        };
        let port = self.lan_beacon_port;
        self.runtime.spawn(async move {
            let probes = probe_intranet(&server, discovery, port).await;
            // Sample the overlay only after network I/O, since membership can
            // change while waiting for a directory response.
            let (mode, gnb) = {
                let s = guard.state.lock();
                (s.network_route_mode.clone(), s.gnb.clone())
            };
            let report = finish_report(probes, &mode, &gnb, Some(&server));
            guard.state.update(|s| {
                if s.server_url != server
                    || s.lan_discovery != discovery
                    || s.network_route_mode != mode
                    || s.gnb.generation != gnb.generation
                {
                    s.doctor = NetworkDoctorSnapshot {
                        grade: "fair".into(),
                        summary: "诊断期间网络设置发生变化".into(),
                        advice: "请使用当前配置重新诊断。".into(),
                        checked_unix_ms: unix_ms_now(),
                        ..Default::default()
                    };
                } else {
                    s.doctor = report_to_snapshot(report);
                }
            });
        });

        DispatchResponse::ok_msg("正在探测网络链路…")
    }
}

/// The CLI can use only a live, matching service sample, never another
/// process's cached GUI observations or a standalone GNB process.
pub async fn run_headless_doctor(
    server_url: &str,
    lan_discovery: bool,
    route_mode: &str,
) -> DoctorReport {
    let probes = probe_intranet(server_url, lan_discovery, BEACON_PORT).await;
    let state = AppState::default();
    state.update(|s| s.network_route_mode = route_mode.to_owned());
    if allows_gnb(route_mode) {
        crate::intranet::refresh_headless_network(&state);
    }
    let s = state.lock();
    finish_report(probes, &s.network_route_mode, &s.gnb, None)
}

fn virtual_ip(raw: &str) -> Option<Ipv4Addr> {
    raw.trim()
        .parse::<Ipv4Addr>()
        .ok()
        .filter(|ip| ip.is_private() || ip.is_link_local())
}

fn gnb_checks(gnb: &GnbSnapshot, enabled: bool, headless: bool) -> (DoctorItem, DoctorItem) {
    let mut runtime = DoctorItem {
        id: "gnb_runtime".into(),
        label: "GNB 运行状态".into(),
        ..Default::default()
    };
    let mut peer = DoctorItem {
        id: "gnb_peer".into(),
        label: "GNB 对端节点".into(),
        status: "warn".into(),
        detail: "本机 GNB 未就绪，暂不能确认对端状态。".into(),
        ..Default::default()
    };
    let (status, detail) = if !enabled {
        peer.detail = "当前仅使用局域网，已跳过 GNB 对端检查。".into();
        ("warn", "当前策略仅允许局域网直连。")
    } else if !gnb.supported {
        ("warn", "此平台不支持内置 GNB，请检查平台组网支持。")
    } else if headless && !gnb.running {
        (
            "warn",
            "未读取到有效的服务组网状态，请检查系统服务、账号和租约。",
        )
    } else if gnb.busy {
        ("warn", "正在更新 GNB 配置，请稍后重新诊断。")
    } else if cfg!(target_os = "macos") && !gnb.running && !gnb.binary_found {
        (
            "error",
            "缺少 Mac 版 OpenGNB 组件，请使用包含 GNB 的 YQdesk 版本。",
        )
    } else if !cfg!(target_os = "macos")
        && !gnb.running
        && !gnb.service_managed
        && (!gnb.binary_found || !gnb.wintun_found)
    {
        (
            "error",
            "缺少 OpenGNB 或 Wintun 组件，请使用完整安装包修复。",
        )
    } else if !gnb.enabled {
        ("warn", "尚未启用 GNB，跨网前请先在组网页加入专网。")
    } else if !gnb.running {
        // Only known, static guidance is safe to include in a shared report.
        let detail = "GNB 未运行，请检查组网状态并重新启动。";
        #[cfg(any(target_os = "macos", test))]
        let detail = if crate::macos_gnb::AUTH_MESSAGES.contains(&gnb.status_message.as_str()) {
            gnb.status_message.as_str()
        } else if cfg!(target_os = "macos") {
            "GNB 未运行，请查看「设置 → 网络」中的组网提示。"
        } else {
            detail
        };
        ("error", detail)
    } else if gnb.local_node_id == 0 || virtual_ip(&gnb.virtual_ip).is_none() {
        ("error", "GNB 尚无有效的本机节点或虚拟地址，请重新入网。")
    } else {
        ("ok", "GNB 已运行，本机已获得虚拟地址。")
    };
    runtime.status = status.into();
    runtime.detail = detail.into();
    if status != "ok" {
        return (runtime, peer);
    }

    // Report tunnel observations only. A lease alone is never reachability
    // evidence, and a live tunnel alone does not authenticate the desktop.
    let local = virtual_ip(&gnb.virtual_ip);
    let mut bindings = HashMap::new();
    let mut ips = HashSet::new();
    for binding in gnb.lease_peers.iter() {
        let Some(ip) = virtual_ip(&binding.virtual_ip) else {
            continue;
        };
        if binding.node_id == gnb.local_node_id && Some(ip) == local {
            continue;
        }
        if binding.node_id == gnb.local_node_id
            || Some(ip) == local
            || bindings.insert(binding.node_id, ip).is_some()
            || !ips.insert(ip)
        {
            peer.status = "error".into();
            peer.detail = "GNB 租约中的节点或地址冲突，请重新入网。".into();
            return (runtime, peer);
        }
    }
    ips.clear();
    let mut nodes = HashSet::new();
    let mut direct = false;
    for p in &gnb.peers {
        let Some(ip) = virtual_ip(&p.virtual_ip) else {
            continue;
        };
        if p.node_id == 0 || (p.node_id == gnb.local_node_id && Some(ip) == local) {
            continue;
        }
        if p.node_id == gnb.local_node_id
            || Some(ip) == local
            || !nodes.insert(p.node_id)
            || !ips.insert(ip)
        {
            peer.status = "error".into();
            peer.detail = "GNB 节点或地址映射冲突，请重新验证组网配置。".into();
            return (runtime, peer);
        }
        if p.direct
            && (bindings.get(&p.node_id) == Some(&ip)
                || (gnb.mode == "custom_conf" && gnb.lease_peers.is_empty()))
        {
            direct = true;
        }
    }
    peer.detail = if direct {
        peer.status = "ok".into();
        "GNB 报告有已打通的节点，连接时仍需核验目标设备身份。"
    } else if gnb.mode != "custom_conf" && bindings.is_empty() {
        "未取得对端租约，请确认两端已加入同一专网并刷新。"
    } else {
        "尚未确认已打通的对端，请检查两端组网设置和 UDP 防火墙规则。"
    }
    .into();
    (runtime, peer)
}

fn finish_report(
    probes: IntranetProbes,
    mode: &str,
    gnb: &GnbSnapshot,
    // Configuration snippets are local UI tools. Keep private service
    // addresses out of CLI reports, which can be redirected to log files.
    ui_server: Option<&str>,
) -> DoctorReport {
    let allowed = allows_gnb(mode);
    let (runtime, peer) = gnb_checks(gnb, allowed, ui_server.is_none());
    let lan = probes.lan_interface.status == "ok";
    let overlay = peer.status == "ok";
    let (grade, summary, advice) = if !lan && !overlay {
        (
            "poor",
            "未确认物理局域网 IPv4 或已打通的 GNB 节点",
            "请先检查本机网络和组网设置，再重新诊断。",
        )
    } else if probes.directory.status == "error" {
        (
            "fair",
            "目录服务不可用",
            "请核对目录地址。局域网内仍可尝试选择已发现的设备。",
        )
    } else if !lan
        || (allowed && !overlay)
        || probes.lan_beacon.status != "ok"
        || probes.directory.status != "ok"
        || probes.proxy_tun.status != "ok"
    {
        (
            "fair",
            "部分网络检查需要关注",
            "请查看下方提示。连接后可在会话中确认实际线路。",
        )
    } else if !allowed {
        (
            "good",
            "局域网检查通过，已按策略跳过 GNB",
            "连接后可在会话中确认实际线路。",
        )
    } else {
        ("good", "本机网络检查通过", "连接后可在会话中确认实际线路。")
    };
    let tun_summary = if probes.tun_detected {
        probes.proxy_tun.detail.clone()
    } else {
        String::new()
    };
    let items = vec![
        probes.lan_interface,
        probes.lan_beacon,
        probes.directory,
        runtime,
        peer,
        probes.proxy_tun,
    ];
    let checks = items
        .iter()
        .map(|it| format!("{} {}", it.label, it.status))
        .collect::<Vec<_>>()
        .join("，");
    let proxy_rules_snippet = ui_server
        .map(|server| {
            let index = yq_core::gnb::normalize_and_validate_gnb_index_addr(&gnb.index_addr).ok();
            let safe_server = yq_core::doctor::parse_http_url_host_port(server)
                .ok()
                .filter(|(_, host, _)| {
                    host.bytes().all(|c| {
                        c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_' | b':')
                    })
                })
                .map_or("", |_| server);
            yq_core::net_iface::build_proxy_direct_rules_with_gnb(
                safe_server,
                None,
                index.as_deref().and_then(|s| s.split(',').next()),
            )
        })
        .unwrap_or_default();
    DoctorReport {
        grade: grade.into(),
        summary: summary.into(),
        advice: advice.into(),
        checked_unix_ms: unix_ms_now(),
        items,
        tun_detected: probes.tun_detected,
        tun_summary,
        proxy_rules_snippet,
        router_ai_prompt: format!(
            "YQdesk 仅使用局域网直连和 GNB 跨网。本机检查结果为 {checks}。请按步骤排查同网段发现、目录服务与 GNB 组网。"
        ),
    }
}

pub(crate) fn report_to_snapshot(report: DoctorReport) -> NetworkDoctorSnapshot {
    NetworkDoctorSnapshot {
        running: false,
        grade: report.grade,
        summary: report.summary,
        advice: report.advice,
        checked_unix_ms: report.checked_unix_ms,
        items: report
            .items
            .into_iter()
            .map(|item| DoctorItemSnapshot {
                id: item.id,
                label: item.label,
                status: item.status,
                latency_ms: item.latency_ms,
                detail: item.detail,
            })
            .collect(),
        tun_detected: report.tun_detected,
        tun_summary: report.tun_summary,
        proxy_rules_snippet: report.proxy_rules_snippet,
        router_ai_prompt: report.router_ai_prompt,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AppStateSnapshot, GnbPeerSnapshot};
    use std::time::Duration;
    use yq_core::gnb::GnbMeshPeer;
    use yq_server::api::{ServerOpts, run_api};
    use yq_server::relay::RelayOpts;

    #[test]
    fn app_state_snapshot_serializes_doctor_in_strict_camel_case() {
        let snap = AppStateSnapshot {
            doctor: NetworkDoctorSnapshot {
                running: false,
                grade: "good".to_owned(),
                summary: "全链路畅通".to_owned(),
                advice: "保持当前配置".to_owned(),
                checked_unix_ms: 1_766_688_000_123,
                items: vec![DoctorItemSnapshot {
                    id: "relay_udp".to_owned(),
                    label: "快速通道 (UDP 1380B)".to_owned(),
                    status: "ok".to_owned(),
                    latency_ms: 12,
                    detail: "1380B 无损".to_owned(),
                }],
                tun_detected: true,
                tun_summary: "TUN/虚拟网卡：Mihomo".to_owned(),
                proxy_rules_snippet: "rules:\n  - PROCESS-NAME,yqdesk_flutter.exe,DIRECT"
                    .to_owned(),
                router_ai_prompt: "请排查 IPv6".to_owned(),
            },
            ..AppStateSnapshot::default()
        };
        let json: serde_json::Value = serde_json::to_value(&snap).unwrap();
        let doc = json.get("doctor").expect("AppStateSnapshot.doctor field");
        assert_eq!(doc["running"], serde_json::json!(false));
        assert_eq!(doc["grade"], serde_json::json!("good"));
        assert_eq!(doc["summary"], serde_json::json!("全链路畅通"));
        assert_eq!(doc["advice"], serde_json::json!("保持当前配置"));
        assert_eq!(doc["tunDetected"], serde_json::json!(true));
        assert_eq!(doc["tunSummary"], serde_json::json!("TUN/虚拟网卡：Mihomo"));
        assert!(
            doc["proxyRulesSnippet"]
                .as_str()
                .unwrap()
                .contains("yqdesk_flutter.exe")
        );
        assert_eq!(doc["routerAiPrompt"], serde_json::json!("请排查 IPv6"));
        assert_eq!(
            doc["checkedUnixMs"],
            serde_json::json!(1_766_688_000_123u64)
        );
        let item = &doc["items"][0];
        assert_eq!(item["id"], serde_json::json!("relay_udp"));
        assert_eq!(item["label"], serde_json::json!("快速通道 (UDP 1380B)"));
        assert_eq!(item["status"], serde_json::json!("ok"));
        assert_eq!(item["latencyMs"], serde_json::json!(12));
        assert_eq!(item["detail"], serde_json::json!("1380B 无损"));
    }

    fn live_mesh() -> GnbSnapshot {
        GnbSnapshot {
            supported: true,
            enabled: true,
            binary_found: true,
            wintun_found: true,
            running: true,
            local_node_id: 1,
            virtual_ip: "10.199.0.1".into(),
            index_addr: "test.example.org/9374".into(),
            peers: vec![GnbPeerSnapshot {
                node_id: 2,
                virtual_ip: "10.199.0.2".into(),
                direct: true,
                label: "PRIVATE-ALIAS".into(),
                ..Default::default()
            }],
            lease_peers: vec![GnbMeshPeer {
                node_id: 2,
                virtual_ip: "10.199.0.2".into(),
                ..Default::default()
            }]
            .into(),
            ..Default::default()
        }
    }

    #[test]
    fn mac_gnb_authorization_guidance_is_specific_and_redacted() {
        let mut gnb = live_mesh();
        gnb.running = false;
        for message in crate::macos_gnb::AUTH_MESSAGES {
            gnb.status_message = message.into();
            let (runtime, peer) = gnb_checks(&gnb, true, false);
            assert_eq!(runtime.status, "error");
            assert_eq!(runtime.detail, message);
            assert_eq!(peer.status, "warn");
            assert!(gnb_checks(&gnb, true, true).0.detail.contains("服务"));
        }
        gnb.status_message.push_str(" PRIVATE-ERROR");
        assert!(
            !gnb_checks(&gnb, true, false)
                .0
                .detail
                .contains("PRIVATE-ERROR")
        );
    }

    #[test]
    fn gnb_checks_do_not_promote_a_stale_lease_or_disabled_route() {
        let mut gnb = live_mesh();
        assert_eq!(gnb_checks(&gnb, true, false).1.status, "ok");
        assert_eq!(gnb_checks(&gnb, false, false).1.status, "warn");
        gnb.busy = true;
        assert_eq!(gnb_checks(&gnb, true, false).1.status, "warn");
        gnb.busy = false;
        gnb.peers[0].direct = false;
        assert_eq!(gnb_checks(&gnb, true, false).1.status, "warn");
        gnb.peers[0].direct = true;
        gnb.peers[0].node_id = 3;
        assert_eq!(gnb_checks(&gnb, true, false).1.status, "warn");
        gnb.peers[0].node_id = 2;
        gnb.peers.push(gnb.peers[0].clone());
        assert_eq!(gnb_checks(&gnb, true, false).1.status, "error");
        gnb.running = false;
        gnb.wintun_found = false;
        assert_eq!(
            gnb_checks(&gnb, true, false).0.detail.contains("Wintun"),
            !cfg!(target_os = "macos")
        );
        gnb.binary_found = false;
        assert_eq!(gnb_checks(&gnb, true, false).0.status, "error");
        assert!(gnb_checks(&gnb, true, true).0.detail.contains("服务"));
        let mut duplicate = live_mesh();
        let original = duplicate.lease_peers[0].clone();
        duplicate.lease_peers = vec![
            original.clone(),
            GnbMeshPeer {
                node_id: 3,
                ..original
            },
        ]
        .into();
        assert_eq!(gnb_checks(&duplicate, true, false).1.status, "error");
    }

    #[tokio::test]
    async fn cli_report_redacts_service_urls_and_never_probes_disabled_overlay() {
        let doc = run_headless_doctor("bad://PRIVATE-URL", false, "standard").await;
        let json = serde_json::to_string(&doc).unwrap();
        for banned in [
            "PRIVATE-URL",
            "relay_tcp",
            "relay_udp",
            "dual_stack",
            "中继",
        ] {
            assert!(!json.contains(banned));
        }
        assert!(doc.proxy_rules_snippet.is_empty());
        assert!(
            doc.items
                .iter()
                .any(|i| i.id == "directory" && i.status == "error")
        );
        assert!(
            doc.items
                .iter()
                .any(|i| i.id == "gnb_runtime" && i.detail.contains("策略"))
        );
    }

    #[tokio::test]
    async fn doctor_host_prevents_reentrancy_and_updates_snapshot_when_done() {
        let tmp = tempfile::tempdir().unwrap();
        let reg_code = "yq-ffi-doctor-host-code";
        let (server, _) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().unwrap(),
            db_path: tmp.path().join("ffi_doc.sqlite"),
            registration_code: Some(reg_code.to_owned()),
            relay: Some(RelayOpts {
                http_bind: Some("127.0.0.1:0".parse().unwrap()),
                quic_bind: None,
                public_host: Some("127.0.0.1".to_owned()),
                restrict_relay: false,
            }),
            trust_proxy: false,
        })
        .await
        .unwrap();

        let free_udp_port = {
            let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            s.local_addr().unwrap().port()
        };

        let state = Arc::new(AppState::default());
        state.update(|s| {
            s.server_url = format!("http://{}", server.http_addr);
            s.registration_code = reg_code.to_owned();
            s.lan_discovery = true;
            s.gnb = live_mesh();
        });

        let host = DoctorHost::new(tokio::runtime::Handle::current(), Arc::clone(&state))
            .with_lan_beacon_port(free_udp_port);

        // Manually verify re-entrancy guard when `running == true`.
        state.update(|s| s.doctor.running = true);
        let reentrant = host.run();
        assert!(reentrant.ok);
        assert!(
            reentrant
                .message
                .as_deref()
                .unwrap_or("")
                .contains("正在进行中")
        );
        state.update(|s| s.doctor.running = false);

        // Start real diagnostic run.
        let started_resp = host.run();
        assert!(started_resp.ok);

        tokio::time::timeout(Duration::from_secs(4), async {
            while state.lock().doctor.running || state.lock().doctor.checked_unix_ms == 0 {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("doctor host run finished within 4s");

        let doc = state.snapshot().doctor;
        assert!(!doc.running);
        assert!(doc.checked_unix_ms > 0);
        assert_eq!(doc.items.len(), 6);
        for id in ["lan_beacon", "directory", "gnb_runtime", "gnb_peer"] {
            let it = doc.items.iter().find(|i| i.id == id).unwrap();
            assert_eq!(it.status, "ok", "unexpected status for {id}: {it:?}");
        }
        assert_eq!(doc.items[0].id, "lan_interface");
        assert_eq!(doc.items[5].id, "proxy_tun");
        assert!(doc.proxy_rules_snippet.contains("test.example.org"));
        assert!(doc.router_ai_prompt.contains("GNB"));
        let json = serde_json::to_string(&doc).unwrap();
        for banned in [
            reg_code,
            "PRIVATE-ALIAS",
            "10.199.0.2",
            "relay_tcp",
            "relay_udp",
            "中继",
        ] {
            assert!(!json.contains(banned));
        }
        if doc.items.iter().all(|i| i.status == "ok") {
            assert_eq!(doc.grade, "good");
        }

        // Keep the legacy service diagnostic assertions and time limit
        // independently of the client flow.
        let doc = report_to_snapshot(
            tokio::time::timeout(
                Duration::from_secs(4),
                yq_core::doctor::run_network_doctor(yq_core::doctor::DoctorConfig {
                    server_url: format!("http://{}", server.http_addr),
                    registration_code: reg_code.into(),
                    secret_key: Some(iroh::SecretKey::from([88u8; 32])),
                    lan_beacon_port: free_udp_port,
                    ..Default::default()
                }),
            )
            .await
            .expect("server checks completed within 4s"),
        );
        assert_eq!(doc.items.len(), 6);
        for id in ["directory", "relay_tcp", "relay_udp", "lan_beacon"] {
            let it = doc.items.iter().find(|i| i.id == id).unwrap();
            assert_eq!(it.status, "ok", "unexpected status for {id}: {it:?}");
        }
        assert!(doc.items.iter().any(|i| i.id == "proxy_tun"));
        assert!(doc.proxy_rules_snippet.contains("yqdesk_flutter.exe"));
        assert!(doc.router_ai_prompt.contains("YQdesk"));
        if doc.items[0].status == "ok" {
            assert_eq!(doc.grade, "good");
        }

        server.shutdown().await;
    }
}
