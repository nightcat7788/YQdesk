//! Asynchronous FFI host for one-click Network Doctor (`{"op": "network_doctor_run"}`),
//! bridging [`yq_core::doctor`] into [`AppStateSnapshot::doctor`] with strict
//! anti-reentrancy and RAII `running` flag cleanup.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use iroh::SecretKey;
use yq_core::discovery::BEACON_PORT;
use yq_core::doctor::{DOCTOR_MAX_DURATION, DoctorConfig, DoctorReport, run_network_doctor};
use yq_core::settings::{AccountSessionStore, SettingsStore};

use crate::auth_store::effective_registration_code;
use crate::state::{
    AppState, DispatchResponse, DoctorItemSnapshot, NetworkDoctorSnapshot, current_platform,
    local_host_name,
};

pub struct DoctorHost {
    runtime: tokio::runtime::Handle,
    data_dir: PathBuf,
    secret_key: SecretKey,
    state: Arc<AppState>,
    in_flight: Arc<AtomicBool>,
    lan_beacon_port: u16,
}

struct DoctorRunningGuard {
    in_flight: Arc<AtomicBool>,
    state: Arc<AppState>,
    finished_explicitly: bool,
}

impl DoctorRunningGuard {
    fn mark_completed(&mut self) {
        self.finished_explicitly = true;
    }
}

impl Drop for DoctorRunningGuard {
    fn drop(&mut self) {
        self.in_flight.store(false, Ordering::Release);
        if !self.finished_explicitly {
            self.state.update(|s| {
                s.doctor.running = false;
            });
        }
    }
}

impl DoctorHost {
    pub(crate) fn new(
        runtime: tokio::runtime::Handle,
        data_dir: PathBuf,
        secret_key: SecretKey,
        state: Arc<AppState>,
    ) -> Self {
        Self {
            runtime,
            data_dir,
            secret_key,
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

    /// Triggers an asynchronous 5-item Network Doctor pass.
    /// If a diagnostic run is already active (`running == true`), returns an
    /// informational response immediately without spawning a duplicate task.
    pub fn run(&self) -> DispatchResponse {
        if self.state.lock().doctor.running
            || self
                .in_flight
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return DispatchResponse::ok_msg("网络诊断正在进行中，请稍候…");
        }

        let (state_url, state_reg, state_name, lan_discovery) = {
            let mut s = self.state.lock();
            s.doctor.running = true;
            (
                s.server_url.trim().to_owned(),
                s.registration_code.trim().to_owned(),
                s.device_name.trim().to_owned(),
                s.lan_discovery,
            )
        };

        let guard = DoctorRunningGuard {
            in_flight: Arc::clone(&self.in_flight),
            state: Arc::clone(&self.state),
            finished_explicitly: false,
        };

        let data_dir = self.data_dir.clone();
        let secret_key = self.secret_key.clone();
        let state = Arc::clone(&self.state);
        let lan_beacon_port = self.lan_beacon_port;

        self.runtime.spawn(async move {
            let mut guard = guard;
            let disk_settings = SettingsStore::open(&data_dir)
                .and_then(|s| s.load())
                .unwrap_or_default();
            let server_url = if state_url.is_empty() {
                disk_settings.server_url.trim().to_owned()
            } else {
                state_url
            };
            let raw_reg = if state_reg.is_empty() {
                disk_settings.registration_code.trim()
            } else {
                state_reg.as_str()
            };
            let registration_code = effective_registration_code(&server_url, raw_reg);
            let account_token = AccountSessionStore::open(&data_dir)
                .and_then(|s| s.load())
                .ok()
                .filter(|acct| {
                    acct.is_logged_in()
                        && acct.server_url.trim().trim_end_matches('/')
                            == server_url.trim_end_matches('/')
                })
                .map(|acct| acct.session_token);
            let device_name = if state_name.is_empty() {
                local_host_name()
            } else {
                state_name
            };

            let mut report = run_network_doctor(DoctorConfig {
                server_url: server_url.clone(),
                registration_code,
                account_token,
                secret_key: Some(secret_key),
                device_name,
                platform: current_platform().to_owned(),
                lan_discovery_enabled: lan_discovery,
                lan_beacon_port,
                direct_physical_nic: disk_settings.direct_physical_nic,
                overall_timeout: DOCTOR_MAX_DURATION,
            })
            .await;

            let gnb_settings = crate::gnb_host::load_gnb_settings(&data_dir);
            let gnb_index_opt = (!gnb_settings.index_addr.trim().is_empty())
                .then_some(gnb_settings.index_addr.as_str());
            report.proxy_rules_snippet = yq_core::net_iface::build_proxy_direct_rules_with_gnb(
                &server_url,
                None,
                gnb_index_opt,
            );

            let snapshot = report_to_snapshot(report);
            state.update(|s| {
                s.doctor = snapshot;
            });
            guard.mark_completed();
        });

        DispatchResponse::ok_msg("正在探测网络链路…")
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
    use crate::state::AppStateSnapshot;
    use std::time::Duration;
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
        });

        let host = DoctorHost::new(
            tokio::runtime::Handle::current(),
            tmp.path().to_path_buf(),
            SecretKey::from([88u8; 32]),
            Arc::clone(&state),
        )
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
