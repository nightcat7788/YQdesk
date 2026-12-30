//! Controller-side TCP-over-QUIC port forwarding lifecycle, rule CRUD, and
//! live listener status projection.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use yq_core::port_forward::{
    MAX_HOST_LEN, PortForwardHandle, PortForwardRule, start_port_forward_listener,
};
use yq_core::protocol::{FEATURE_PORT_FORWARD, permission};
use yq_core::settings::{SavedPortForwardRule, SettingsStore};
use yq_core::transport::controller::ControllerSession;

use crate::state::{AppState, PortForwardRuleSnapshot, unix_ms_now};

static NEXT_RULE_SEQ: AtomicU64 = AtomicU64::new(1);

fn saved_to_core(r: &SavedPortForwardRule) -> PortForwardRule {
    PortForwardRule {
        id: r.id.clone(),
        name: r.name.clone(),
        local_port: r.local_port,
        remote_host: if r.remote_host.trim().is_empty() {
            "127.0.0.1".to_owned()
        } else {
            r.remote_host.trim().to_owned()
        },
        remote_port: r.remote_port,
        enabled: r.enabled,
    }
}

fn saved_to_snapshot(r: &SavedPortForwardRule) -> PortForwardRuleSnapshot {
    PortForwardRuleSnapshot {
        id: r.id.clone(),
        name: r.name.clone(),
        local_port: r.local_port,
        bound_port: 0,
        remote_host: if r.remote_host.trim().is_empty() {
            "127.0.0.1".to_owned()
        } else {
            r.remote_host.trim().to_owned()
        },
        remote_port: r.remote_port,
        enabled: r.enabled,
        active_conns: 0,
        tx_bytes: 0,
        rx_bytes: 0,
        error: String::new(),
    }
}

/// Loads saved port-forwarding rules from `settings.json` into `AppState`.
#[cfg(test)]
fn sync_port_forwards_from_disk(data_dir: &std::path::Path, state: &Arc<AppState>) {
    let rules = SettingsStore::open(data_dir)
        .and_then(|s| s.load())
        .map(|f| f.port_forwards)
        .unwrap_or_default();
    sync_port_forwards(&rules, state);
}

pub(crate) fn sync_port_forwards(rules: &[SavedPortForwardRule], state: &AppState) {
    let snaps: Vec<PortForwardRuleSnapshot> = rules.iter().map(saved_to_snapshot).collect();
    state.update(|s| s.port_forwards = snaps);
}

#[derive(Default)]
struct Inner {
    epoch: u64,
    session: Option<Arc<ControllerSession>>,
    handles: HashMap<String, PortForwardHandle>,
    errors: HashMap<String, String>,
}

/// Coordinates persisted port-forward rules with active [`ControllerSession`]
/// listeners across reconnects and disconnects.
pub struct PortForwardCoordinator {
    runtime: tokio::runtime::Handle,
    data_dir: PathBuf,
    state: Arc<AppState>,
    inner: Arc<Mutex<Inner>>,
}

impl PortForwardCoordinator {
    pub fn new(runtime: tokio::runtime::Handle, data_dir: PathBuf, state: Arc<AppState>) -> Self {
        Self {
            runtime,
            data_dir,
            state,
            inner: Arc::new(Mutex::new(Inner::default())),
        }
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn session_permits_forwarding(session: &ControllerSession) -> bool {
        session.permission() == permission::CONTROL
            && session.peer_features().has(FEATURE_PORT_FORWARD)
    }

    /// Attaches all enabled saved rules when a session connects or updates its
    /// `Features` bitmask. Refuses unless `CONTROL` and `FEATURE_PORT_FORWARD`
    /// are granted.
    pub fn attach_session(&self, session: &Arc<ControllerSession>) {
        if !Self::session_permits_forwarding(session) {
            self.teardown();
            return;
        }
        let saved = SettingsStore::open(&self.data_dir)
            .and_then(|s| s.load())
            .map(|f| f.port_forwards)
            .unwrap_or_default();

        let (epoch, to_start) = {
            let mut guard = self.lock_inner();
            let same_session = guard
                .session
                .as_ref()
                .is_some_and(|cur| Arc::ptr_eq(cur, session));
            if !same_session {
                guard.epoch = guard.epoch.wrapping_add(1);
                for (_, h) in guard.handles.drain() {
                    h.stop();
                }
                guard.errors.clear();
                guard.session = Some(Arc::clone(session));
            }
            let mut missing = Vec::new();
            for rule in &saved {
                if rule.enabled && !guard.handles.contains_key(&rule.id) {
                    missing.push(saved_to_core(rule));
                }
            }
            (guard.epoch, missing)
        };

        for rule in to_start {
            self.spawn_listener_for_rule(Arc::clone(session), epoch, rule);
        }
        self.refresh_state_counters();
    }

    /// Stops all active listeners and resets runtime counters (`boundPort=0`,
    /// `activeConns=0`) while preserving saved rules in `AppState`.
    pub fn teardown(&self) {
        let handles: Vec<PortForwardHandle> = {
            let mut guard = self.lock_inner();
            guard.epoch = guard.epoch.wrapping_add(1);
            guard.session = None;
            guard.errors.clear();
            guard.handles.drain().map(|(_, h)| h).collect()
        };
        for h in &handles {
            h.stop();
        }
        if !handles.is_empty() {
            self.runtime.spawn(async move {
                for h in handles {
                    h.shutdown().await;
                }
            });
        }
        self.state.update(|s| {
            for r in &mut s.port_forwards {
                r.bound_port = 0;
                r.active_conns = 0;
                r.error.clear();
            }
        });
    }

    /// Projects live listener stats (`boundPort`, `activeConns`, `txBytes`,
    /// `rxBytes`, `error`) into `AppStateSnapshot.port_forwards`.
    pub fn refresh_state_counters(&self) {
        if self.state.lock().port_forwards.is_empty() {
            return;
        }
        let guard = self.lock_inner();
        let statuses: HashMap<String, _> = guard
            .handles
            .iter()
            .map(|(id, h)| (id.clone(), h.status()))
            .collect();
        let errors = guard.errors.clone();
        drop(guard);

        let mut state = self.state.lock();
        for index in 0..state.port_forwards.len() {
            let rule = &state.port_forwards[index];
            if let Some(st) = statuses.get(&rule.id) {
                if rule.bound_port != st.bound_port
                    || rule.active_conns != st.active_conns
                    || rule.tx_bytes != st.total_bytes_tx
                    || rule.rx_bytes != st.total_bytes_rx
                    || rule.error != st.last_error
                {
                    let rule = &mut state.port_forwards[index];
                    rule.bound_port = st.bound_port;
                    rule.active_conns = st.active_conns;
                    rule.tx_bytes = st.total_bytes_tx;
                    rule.rx_bytes = st.total_bytes_rx;
                    rule.error.clone_from(&st.last_error);
                }
            } else {
                let error = errors.get(&rule.id).map(String::as_str).unwrap_or_default();
                if rule.bound_port != 0 || rule.active_conns != 0 || rule.error != error {
                    let rule = &mut state.port_forwards[index];
                    rule.bound_port = 0;
                    rule.active_conns = 0;
                    rule.error = error.to_owned();
                }
            }
        }
    }

    pub fn add_rule(
        &self,
        name: &str,
        local_port: u16,
        remote_host: &str,
        remote_port: u16,
    ) -> Result<String, String> {
        {
            let snap = self.state.lock();
            if snap.session.phase != "idle"
                && (snap.session.read_only || !snap.session.port_forward_supported)
            {
                return Err("当前会话不支持端口映射（只读模式或对端未启用）".to_owned());
            }
        }
        if local_port == 0 || remote_port == 0 {
            return Err("端口号必须在 1 到 65535 之间".to_owned());
        }
        let host = {
            let trimmed = remote_host.trim();
            if trimmed.is_empty() {
                "127.0.0.1".to_owned()
            } else {
                trimmed.to_owned()
            }
        };
        if host.len() > MAX_HOST_LEN {
            return Err(format!("目标主机名过长（最多 {MAX_HOST_LEN} 字节）"));
        }

        let seq = NEXT_RULE_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("pf-{}-{seq}", unix_ms_now());
        let display_name = {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                format!("映射 :{local_port} -> :{remote_port}")
            } else {
                trimmed.to_owned()
            }
        };
        let saved_rule = SavedPortForwardRule {
            id: id.clone(),
            name: display_name,
            local_port,
            remote_host: host,
            remote_port,
            enabled: true,
        };

        {
            let _rmw = crate::auth_store::lock_settings_rmw();
            let store = SettingsStore::open(&self.data_dir)
                .map_err(|e| format!("打开端口映射配置失败：{e}"))?;
            let mut file = store
                .load()
                .map_err(|e| format!("读取端口映射配置失败：{e}"))?;
            file.port_forwards.push(saved_rule.clone());
            store
                .save(&file)
                .map_err(|e| format!("保存端口映射配置失败：{e}"))?;
        }

        let snap = saved_to_snapshot(&saved_rule);
        self.state.update(|s| s.port_forwards.push(snap));

        let maybe_session = {
            let guard = self.lock_inner();
            guard
                .session
                .as_ref()
                .filter(|s| Self::session_permits_forwarding(s))
                .map(|s| (guard.epoch, Arc::clone(s)))
        };
        if let Some((epoch, session)) = maybe_session {
            self.spawn_listener_for_rule(session, epoch, saved_to_core(&saved_rule));
        }

        Ok("已添加端口映射规则".to_owned())
    }

    pub fn remove_rule(&self, id: &str) -> Result<(), String> {
        let id = id.trim();
        if id.is_empty() {
            return Err("规则 ID 不能为空".to_owned());
        }

        let removed_handle = {
            let mut guard = self.lock_inner();
            guard.errors.remove(id);
            guard.handles.remove(id)
        };
        if let Some(h) = removed_handle {
            h.stop();
            self.runtime.spawn(async move {
                h.shutdown().await;
            });
        }

        {
            let _rmw = crate::auth_store::lock_settings_rmw();
            let store = SettingsStore::open(&self.data_dir)
                .map_err(|e| format!("打开端口映射配置失败：{e}"))?;
            let mut file = store
                .load()
                .map_err(|e| format!("读取端口映射配置失败：{e}"))?;
            file.port_forwards.retain(|r| r.id != id);
            store
                .save(&file)
                .map_err(|e| format!("保存端口映射配置失败：{e}"))?;
        }

        self.state
            .update(|s| s.port_forwards.retain(|r| r.id != id));
        Ok(())
    }

    pub fn toggle_rule(&self, id: &str, enabled: bool) -> Result<(), String> {
        let id = id.trim();
        if id.is_empty() {
            return Err("规则 ID 不能为空".to_owned());
        }
        if enabled {
            let snap = self.state.lock();
            if snap.session.phase != "idle"
                && (snap.session.read_only || !snap.session.port_forward_supported)
            {
                return Err("当前会话不支持端口映射（只读模式或对端未启用）".to_owned());
            }
        }

        let updated = {
            let _rmw = crate::auth_store::lock_settings_rmw();
            let store = SettingsStore::open(&self.data_dir)
                .map_err(|e| format!("打开端口映射配置失败：{e}"))?;
            let mut file = store
                .load()
                .map_err(|e| format!("读取端口映射配置失败：{e}"))?;
            let mut target_rule: Option<SavedPortForwardRule> = None;
            for rule in &mut file.port_forwards {
                if rule.id == id {
                    rule.enabled = enabled;
                    target_rule = Some(rule.clone());
                    break;
                }
            }
            let Some(updated) = target_rule else {
                return Err("未找到指定的端口映射规则".to_owned());
            };
            store
                .save(&file)
                .map_err(|e| format!("保存端口映射配置失败：{e}"))?;
            updated
        };

        if !enabled {
            let removed_handle = {
                let mut guard = self.lock_inner();
                guard.errors.remove(id);
                guard.handles.remove(id)
            };
            if let Some(h) = removed_handle {
                h.stop();
                self.runtime.spawn(async move {
                    h.shutdown().await;
                });
            }
            self.state.update(|s| {
                for r in &mut s.port_forwards {
                    if r.id == id {
                        r.enabled = false;
                        r.bound_port = 0;
                        r.active_conns = 0;
                        r.error.clear();
                    }
                }
            });
            return Ok(());
        }

        self.state.update(|s| {
            for r in &mut s.port_forwards {
                if r.id == id {
                    r.enabled = true;
                    r.error.clear();
                }
            }
        });

        let maybe_session = {
            let guard = self.lock_inner();
            guard
                .session
                .as_ref()
                .filter(|s| Self::session_permits_forwarding(s))
                .map(|s| (guard.epoch, Arc::clone(s)))
        };
        if let Some((epoch, session)) = maybe_session {
            self.spawn_listener_for_rule(session, epoch, saved_to_core(&updated));
        }

        Ok(())
    }

    fn spawn_listener_for_rule(
        &self,
        session: Arc<ControllerSession>,
        epoch: u64,
        rule: PortForwardRule,
    ) {
        let inner = Arc::clone(&self.inner);
        let state = Arc::clone(&self.state);
        let rule_id = rule.id.clone();

        self.runtime.spawn(async move {
            let res = start_port_forward_listener(session, rule).await;
            match res {
                Ok(handle) => {
                    let bound = handle.bound_port();
                    let keep = {
                        let mut guard = inner.lock().unwrap_or_else(PoisonError::into_inner);
                        let is_still_enabled = state
                            .lock()
                            .port_forwards
                            .iter()
                            .any(|r| r.id == rule_id && r.enabled);
                        if guard.epoch == epoch && is_still_enabled {
                            guard.errors.remove(&rule_id);
                            if let Some(old) = guard.handles.insert(rule_id.clone(), handle) {
                                old.stop();
                            }
                            true
                        } else {
                            false
                        }
                    };
                    if keep {
                        state.update(|s| {
                            for r in &mut s.port_forwards {
                                if r.id == rule_id {
                                    r.bound_port = bound;
                                    r.error.clear();
                                }
                            }
                        });
                    }
                }
                Err(err) => {
                    let msg = err.to_string();
                    let should_update = {
                        let mut guard = inner.lock().unwrap_or_else(PoisonError::into_inner);
                        if guard.epoch == epoch {
                            guard.errors.insert(rule_id.clone(), msg.clone());
                            true
                        } else {
                            false
                        }
                    };
                    if should_update {
                        state.update(|s| {
                            for r in &mut s.port_forwards {
                                if r.id == rule_id {
                                    r.bound_port = 0;
                                    r.active_conns = 0;
                                    r.error = msg.clone();
                                }
                            }
                        });
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_toggle_remove_persist_and_reject_invalid_ports() {
        let dir = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let state = Arc::new(AppState::default());
        let coord = PortForwardCoordinator::new(
            rt.handle().clone(),
            dir.path().to_path_buf(),
            Arc::clone(&state),
        );

        assert!(coord.add_rule("bad", 0, "127.0.0.1", 8080).is_err());
        assert!(coord.add_rule("bad", 8080, "127.0.0.1", 0).is_err());

        coord.add_rule("Web Dev", 18080, "127.0.0.1", 80).unwrap();
        let snap = state.snapshot();
        assert_eq!(snap.port_forwards.len(), 1);
        let id = snap.port_forwards[0].id.clone();
        assert_eq!(snap.port_forwards[0].name, "Web Dev");
        assert_eq!(snap.port_forwards[0].local_port, 18080);
        assert_eq!(snap.port_forwards[0].remote_port, 80);
        assert!(snap.port_forwards[0].enabled);

        coord.toggle_rule(&id, false).unwrap();
        assert!(!state.snapshot().port_forwards[0].enabled);

        // Reloading from disk preserves saved rules.
        let reloaded_state = Arc::new(AppState::default());
        sync_port_forwards_from_disk(dir.path(), &reloaded_state);
        assert_eq!(reloaded_state.snapshot().port_forwards.len(), 1);
        assert!(!reloaded_state.snapshot().port_forwards[0].enabled);

        // Read-only session rejects add/toggle.
        state.update(|s| {
            s.session.phase = "connected".to_owned();
            s.session.read_only = true;
            s.session.port_forward_supported = false;
        });
        assert!(coord.add_rule("ro", 19000, "127.0.0.1", 9000).is_err());
        assert!(coord.toggle_rule(&id, true).is_err());

        coord.remove_rule(&id).unwrap();
        assert!(state.snapshot().port_forwards.is_empty());
    }
}
