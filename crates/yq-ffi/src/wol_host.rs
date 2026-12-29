//! Wake-on-LAN (WOL) binding persistence, state projection, local broadcast,
//! and controlled-side LAN relay handler.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use yq_core::protocol::{ControlMessage, permission};
use yq_core::settings::{SettingsStore, WolBinding};
use yq_core::transport::controlled::ControlledSession;
use yq_core::wol::{format_mac, parse_broadcast_targets, parse_mac, send_magic_packet};

use crate::auth_store::{remove_wol_binding, save_wol_binding};
use crate::state::{AppState, WolTargetSnapshot, normalize_short_id};

/// Synchronizes persisted `wol_bindings` into `devices`, `recent_devices`, and
/// the top-level `wol_targets` snapshot list.
pub fn sync_wol_state(state: &Arc<AppState>, bindings: &BTreeMap<String, WolBinding>) {
    state.update(|s| {
        let mut device_info: HashMap<String, (String, bool)> = HashMap::new();
        for dev in &mut s.devices {
            let key = normalize_short_id(&dev.id);
            device_info.insert(key.clone(), (dev.name.clone(), dev.online));
            if let Some(binding) = bindings.get(&key).or_else(|| bindings.get(&dev.id)) {
                dev.mac = binding.mac.clone();
                dev.broadcast = binding.broadcast.clone();
            } else {
                dev.mac.clear();
                dev.broadcast.clear();
            }
        }
        for rec in &mut s.recent_devices {
            let key = normalize_short_id(&rec.id);
            device_info
                .entry(key.clone())
                .or_insert_with(|| (rec.name.clone(), rec.online));
            if let Some(binding) = bindings.get(&key).or_else(|| bindings.get(&rec.id)) {
                rec.mac = binding.mac.clone();
                rec.broadcast = binding.broadcast.clone();
            } else {
                rec.mac.clear();
                rec.broadcast.clear();
            }
        }

        s.wol_targets = bindings
            .iter()
            .map(|(id, binding)| {
                let (fallback_name, online) = device_info
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| (String::new(), false));
                let name = if !binding.name.trim().is_empty() {
                    binding.name.trim().to_owned()
                } else if !fallback_name.trim().is_empty() {
                    fallback_name
                } else {
                    id.clone()
                };
                WolTargetSnapshot {
                    id: id.clone(),
                    name,
                    mac: binding.mac.clone(),
                    broadcast: binding.broadcast.clone(),
                    online,
                }
            })
            .collect();
    });
}

/// Validates and persists a WOL MAC binding for `id`, updating `AppState`.
pub fn bind_wol(
    data_dir: &Path,
    state: &Arc<AppState>,
    id: &str,
    name: &str,
    raw_mac: &str,
    raw_broadcast: &str,
) -> Result<String, String> {
    let key = normalize_short_id(id);
    if key.is_empty() {
        return Err("设备标识不能为空".to_owned());
    }
    let mac = parse_mac(raw_mac)?;
    let canonical_mac = format_mac(mac);
    let broadcast = raw_broadcast.trim().to_owned();
    if !broadcast.is_empty() {
        parse_broadcast_targets(Some(&broadcast))?;
    }

    let binding = WolBinding {
        mac: canonical_mac.clone(),
        broadcast,
        name: name.trim().to_owned(),
    };
    let updated = save_wol_binding(data_dir, &key, binding)?;
    sync_wol_state(state, &updated.wol_bindings);
    Ok(format!("已绑定 MAC 地址 {canonical_mac}"))
}

/// Removes a persisted WOL MAC binding for `id`, updating `AppState`.
pub fn unbind_wol(data_dir: &Path, state: &Arc<AppState>, id: &str) -> Result<(), String> {
    let key = normalize_short_id(id);
    if key.is_empty() {
        return Err("设备标识不能为空".to_owned());
    }
    let updated = remove_wol_binding(data_dir, &key)?;
    sync_wol_state(state, &updated.wol_bindings);
    Ok(())
}

/// Resolves `(mac_bytes, canonical_mac, effective_broadcast)` from either
/// explicit arguments or a persisted binding for `id`.
pub fn resolve_wol_target(
    data_dir: &Path,
    id: &str,
    raw_mac: &str,
    raw_broadcast: &str,
) -> Result<([u8; 6], String, String), String> {
    let explicit_mac = raw_mac.trim();
    let explicit_broadcast = raw_broadcast.trim();

    if !explicit_mac.is_empty() {
        let mac = parse_mac(explicit_mac)?;
        if !explicit_broadcast.is_empty() {
            parse_broadcast_targets(Some(explicit_broadcast))?;
        }
        return Ok((mac, format_mac(mac), explicit_broadcast.to_owned()));
    }

    let key = normalize_short_id(id);
    if key.is_empty() {
        return Err("请先输入或绑定目标设备的 MAC 地址".to_owned());
    }
    let settings = SettingsStore::open(data_dir)
        .and_then(|s| s.load())
        .map_err(|e| format!("读取 WOL 绑定失败：{e}"))?;
    let binding = settings
        .wol_bindings
        .get(&key)
        .or_else(|| settings.wol_bindings.get(id.trim()))
        .ok_or_else(|| "该设备尚未绑定 MAC 地址".to_owned())?;
    let mac = parse_mac(&binding.mac)?;
    let broadcast = if !explicit_broadcast.is_empty() {
        explicit_broadcast.to_owned()
    } else {
        binding.broadcast.trim().to_owned()
    };
    if !broadcast.is_empty() {
        parse_broadcast_targets(Some(&broadcast))?;
    }
    Ok((mac, format_mac(mac), broadcast))
}

/// Sends a WOL magic packet directly from the local machine.
pub fn send_local_wol(mac: [u8; 6], broadcast: &str) -> Result<String, String> {
    let custom = (!broadcast.trim().is_empty()).then_some(broadcast.trim());
    let sent = send_magic_packet(mac, custom)?;
    Ok(format!(
        "已向 {} 发送 WOL 魔术包（{} 个目标端口）",
        format_mac(mac),
        sent.len()
    ))
}

/// Controlled-side handler for `ControlMessage::WolRelayRequest`.
pub async fn handle_wol_relay_request(
    session: &Arc<ControlledSession>,
    mac: [u8; 6],
    broadcast: String,
) {
    if session.granted() != permission::CONTROL {
        let _ = session
            .send_control(ControlMessage::WolRelayResult {
                ok: false,
                message: "只读观摩模式不允许通过远控节点代发 WOL 唤醒包".to_owned(),
            })
            .await;
        return;
    }

    let result = tokio::task::spawn_blocking(move || send_local_wol(mac, &broadcast)).await;
    let (ok, message) = match result {
        Ok(Ok(msg)) => (true, format!("远控节点代发成功：{msg}")),
        Ok(Err(err)) => (false, err),
        Err(err) => (false, format!("代发 WOL 任务失败：{err}")),
    };
    let _ = session
        .send_control(ControlMessage::WolRelayResult { ok, message })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::DeviceSnapshot;

    #[test]
    fn bind_unbind_and_resolve_sync_state_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::default());
        state.update(|s| {
            s.devices.push(DeviceSnapshot {
                id: "123456789".to_owned(),
                name: "Workstation".to_owned(),
                alias: String::new(),
                hostname: "Workstation".to_owned(),
                platform: "windows".to_owned(),
                online: false,
                controlled: false,
                is_self: false,
                account_bound: false,
                last_seen_unix_ms: 0,
                mac: String::new(),
                broadcast: String::new(),
                is_lan: false,
                lan_addr: String::new(),
                lan_target: String::new(),
                tags: Vec::new(),
                health_summary: String::new(),
                gnb_ip: String::new(),
                gnb_direct: false,
            });
        });

        let msg = bind_wol(
            dir.path(),
            &state,
            "123 456 789",
            "Workstation",
            "aa-bb-cc-dd-ee-ff",
            "192.168.1.255",
        )
        .unwrap();
        assert!(msg.contains("AA:BB:CC:DD:EE:FF"));

        let snap = state.snapshot();
        assert_eq!(snap.devices[0].mac, "AA:BB:CC:DD:EE:FF");
        assert_eq!(snap.devices[0].broadcast, "192.168.1.255");
        assert_eq!(snap.wol_targets.len(), 1);
        assert_eq!(snap.wol_targets[0].id, "123456789");
        assert_eq!(snap.wol_targets[0].mac, "AA:BB:CC:DD:EE:FF");

        let (mac_bytes, canonical, bcast) =
            resolve_wol_target(dir.path(), "123-456-789", "", "").unwrap();
        assert_eq!(mac_bytes, [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        assert_eq!(canonical, "AA:BB:CC:DD:EE:FF");
        assert_eq!(bcast, "192.168.1.255");

        unbind_wol(dir.path(), &state, "123456789").unwrap();
        let after = state.snapshot();
        assert!(after.devices[0].mac.is_empty());
        assert!(after.wol_targets.is_empty());
    }
}
