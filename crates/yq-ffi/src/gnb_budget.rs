//! Bound signed, fixed-port discovery separately from native GNB engine traffic.
//! Windows service agents and interactive clients share kernel object names.
//! No user-writable files, blocking waits, network sockets or persistent IP logs.

use std::{net::Ipv4Addr, time::Duration};

pub(super) const BATCH: usize = 8;
pub(super) const OUTSTANDING: usize = 64;
pub(super) const INTERVAL: Duration = Duration::from_secs(8);

#[cfg(windows)]
type Slot = std::os::windows::io::OwnedHandle;

#[cfg(windows)]
fn claim_with_prefix(prefix: &str, name: &str) -> Result<Option<Slot>, windows::core::Error> {
    use std::os::windows::io::FromRawHandle;
    use windows::Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
        System::Threading::CreateMutexW,
    };
    use windows::core::PCWSTR;
    let wide: Vec<_> = format!(r"{prefix}\YQdesk.Gnb.{name}")
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: the NUL-terminated name lives through the call. On success
    // we own exactly one handle, even for an existing (busy) object.
    unsafe {
        let handle = CreateMutexW(None, false, PCWSTR(wide.as_ptr()))?;
        let busy = GetLastError() == ERROR_ALREADY_EXISTS;
        let owned = Slot::from_raw_handle(handle.0);
        Ok((!busy).then_some(owned))
    }
}

#[cfg(windows)]
fn claim(name: &str) -> Option<Slot> {
    use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
    match claim_with_prefix("Global", name) {
        Ok(slot) => slot,
        Err(err) if err.code() == ERROR_ACCESS_DENIED.to_hresult() => {
            // Standard (non-elevated) Windows users lack SeCreateGlobalPrivilege
            // or access to LocalSystem-owned Global\ mutexes; fall back cleanly
            // to a session-scoped Local\ mutex instead of disabling GNB dials.
            claim_with_prefix("Local", name).ok().flatten()
        }
        Err(_) => None,
    }
}

// Other platforms have a single app host. Use the same nonblocking limits
// across all of its sessions without creating filesystem state.
#[cfg(not(windows))]
struct Slot(String);
#[cfg(not(windows))]
fn slots() -> std::sync::MutexGuard<'static, std::collections::HashSet<String>> {
    static SLOTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    SLOTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
#[cfg(not(windows))]
fn claim(name: &str) -> Option<Slot> {
    slots()
        .insert(name.to_owned())
        .then(|| Slot(name.to_owned()))
}
#[cfg(not(windows))]
impl Drop for Slot {
    fn drop(&mut self) {
        slots().remove(&self.0);
    }
}

fn one_of(scope: &str, count: usize) -> Option<Slot> {
    (0..count).find_map(|n| claim(&format!("{scope}.{n}")))
}

fn cooldown(slots: (Slot, Slot)) {
    // Keep reservations through IO cancellation and room changes. The OS
    // also releases them if a process crashes or exits.
    tokio::spawn(async move {
        tokio::time::sleep(INTERVAL).await;
        drop(slots);
    });
}

pub(super) struct Outstanding {
    _owner: Slot,
    attempts: Vec<Slot>,
}

impl Outstanding {
    pub(super) fn reserve(scope: &str, ip: Ipv4Addr, current: &mut Option<Self>) -> bool {
        if !ip.is_private() {
            return false;
        }
        let peer = format!("{scope}.peer.{ip}");
        let owner = if current.is_none() {
            let Some(slot) = claim(&peer) else {
                return false;
            };
            Some(slot)
        } else {
            None
        };
        let Some(batch) = one_of(&format!("{scope}.batch"), BATCH) else {
            return false;
        };
        let Some(interval) = claim(&format!("{peer}.cooldown")) else {
            return false;
        };
        let Some(attempt) = one_of(&format!("{scope}.outstanding"), OUTSTANDING) else {
            return false;
        };
        if let Some(slot) = owner {
            *current = Some(Self {
                _owner: slot,
                attempts: Vec::new(),
            });
        }
        current
            .as_mut()
            .expect("owner reserved")
            .attempts
            .push(attempt);
        cooldown((batch, interval));
        true
    }
}

// Explicit connects and port recovery share a separate fixed allowance.
// A silent peer cannot consume it through background refreshes.
pub(super) fn allow_dial(ip: Ipv4Addr) -> bool {
    if ip.is_loopback() {
        return true;
    }
    if !ip.is_private() {
        return false;
    }
    let Some(peer) = one_of(&format!("dial.{ip}"), 2) else {
        return false;
    };
    let Some(slot) = one_of("dial.batch", BATCH) else {
        return false;
    };
    cooldown((peer, slot));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn background_cannot_multiply_across_hosts_or_after_reload() {
        let scope = format!("test.{}", std::process::id());
        let mut held = Vec::new();
        for n in 1..=8 {
            let ip = Ipv4Addr::new(10, 199, 0, n);
            let mut lease = None;
            assert!(Outstanding::reserve(&scope, ip, &mut lease));
            assert!(!Outstanding::reserve(&scope, ip, &mut None));
            held.push(lease);
        }
        let next = Ipv4Addr::new(10, 199, 0, 9);
        assert!(!Outstanding::reserve(&scope, next, &mut None));
        drop(held);
        assert!(!Outstanding::reserve(&scope, next, &mut None));
        assert!(!allow_dial(Ipv4Addr::new(203, 0, 113, 12)));
    }
    #[cfg(windows)]
    #[test]
    fn slots_are_exclusive_across_windows_processes() {
        const VAR: &str = "YQ_TEST_BUDGET_OWNER";
        if let Ok(scope) = std::env::var(VAR) {
            assert!(one_of(&scope, 8).is_none());
            return;
        }
        let scope = format!("test.windows.{}", std::process::id());
        let slots: Vec<_> = (0..8).map(|_| one_of(&scope, 8).unwrap()).collect();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "gnb_budget::tests::slots_are_exclusive_across_windows_processes",
            ])
            .env(VAR, &scope)
            .output()
            .unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed")
        );
        drop(slots);
        assert!(one_of(&scope, 8).is_some());
    }
}
