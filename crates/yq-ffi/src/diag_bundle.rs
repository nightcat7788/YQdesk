//! One-click redacted diagnostic bundle exporter (`yqdesk-diag-<ts>.zip`).
//!
//! Packages sanitized runtime state, latest Network Doctor report, redacted
//! settings/service status, and bounded tails of local log files into a
//! standard ZIP archive (CRC-32 verified via `flate2::Crc`, zero extra crates)
//! while stripping all tokens, passwords, device codes, registration codes,
//! cookies, share secrets, and node keys.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::Crc;
use serde_json::Value;

use crate::file_host;
use crate::state::AppStateSnapshot;

const MAX_LOG_TAIL_BYTES: usize = 128 * 1024;
const REDACTED_MARKER: &str = "<REDACTED>";

/// Recursively strips secret fields from any JSON document before bundling.
pub fn redact_sensitive_json(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if is_sensitive_key(k) {
                    *v = Value::String(REDACTED_MARKER.to_owned());
                } else {
                    redact_sensitive_json(v);
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                redact_sensitive_json(item);
            }
        }
        Value::String(s) => {
            let scrubbed = redact_sensitive_text(s);
            if scrubbed != *s {
                *s = scrubbed;
            }
        }
        _ => {}
    }
}

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "devicecode"
            | "device_code"
            | "tempcode"
            | "temp_code"
            | "fixedpassword"
            | "fixed_password"
            | "password"
            | "passcode"
            | "registrationcode"
            | "registration_code"
            | "token"
            | "accesstoken"
            | "access_token"
            | "refreshtoken"
            | "refresh_token"
            | "sessionsecret"
            | "session_secret"
            | "secret"
            | "cookie"
            | "authorization"
            | "shareurl"
            | "share_url"
            | "sharetoken"
            | "share_token"
            | "ticket"
            | "nodekey"
            | "node_key"
            | "privatekey"
            | "private_key"
            | "gnbpasscode"
            | "gnb_passcode"
            | "key"
            | "hash"
    ) || lower.ends_with("secret")
        || lower.ends_with("password")
        || lower.ends_with("token")
}

/// Scrubs inline secrets (`Bearer ...`, `passcode=...`, `code=...`,
/// `token=...`, `password=...`, share links `/s/<token>`) from plain-text logs.
pub fn redact_sensitive_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.split_inclusive('\n') {
        out.push_str(&scrub_line(line));
    }
    out
}

fn scrub_line(line: &str) -> String {
    let mut result = line.to_owned();
    for prefix in [
        "Bearer ",
        "bearer ",
        "Authorization: ",
        "authorization: ",
        "passcode=",
        "password=",
        "registration_code=",
        "registrationCode=",
        "device_code=",
        "deviceCode=",
        "token=",
        "secret=",
        "/s/",
    ] {
        result = redact_after_prefix(&result, prefix);
    }
    result
}

fn redact_after_prefix(input: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(prefix) {
        let after_prefix = idx + prefix.len();
        out.push_str(&rest[..after_prefix]);
        let tail = &rest[after_prefix..];
        let stop = tail
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '&' | '"' | '\'' | ',' | ';' | ')' | ']' | '}')
            })
            .unwrap_or(tail.len());
        if stop > 0 {
            out.push_str(REDACTED_MARKER);
            rest = &tail[stop..];
        } else {
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

/// Exports a redacted diagnostic ZIP bundle to `<receive_dir>/yqdesk-diag-<ts>.zip`
/// (falling back to `<data_dir>/diagnostics/yqdesk-diag-<ts>.zip`).
pub fn export_diagnostic_bundle(
    data_dir: &Path,
    snapshot: &AppStateSnapshot,
) -> Result<PathBuf, String> {
    export_diagnostic_bundle_to(data_dir, &default_export_dir(data_dir), snapshot)
}

/// Export helper with explicit destination directory (used by unit tests).
pub fn export_diagnostic_bundle_to(
    data_dir: &Path,
    dest_dir: &Path,
    snapshot: &AppStateSnapshot,
) -> Result<PathBuf, String> {
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("无法创建诊断包输出目录 {}：{e}", dest_dir.display()))?;

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();

    let readme = format!(
        "YQdesk Diagnostic Bundle (Redacted)\n\
         Exported At (UTC unix secs): {now_secs}\n\
         OS / Arch: {} / {}\n\
         Version: {}\n\
         Redaction: All device codes, passwords, tokens, registration codes, share URLs, and node keys have been stripped.\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        env!("CARGO_PKG_VERSION"),
    );
    entries.push(("README.txt".to_owned(), readme.into_bytes()));

    let mut state_val =
        serde_json::to_value(snapshot).map_err(|e| format!("序列化运行状态失败：{e}"))?;
    redact_sensitive_json(&mut state_val);
    let state_bytes =
        serde_json::to_vec_pretty(&state_val).map_err(|e| format!("编码脱敏运行状态失败：{e}"))?;
    entries.push(("state_redacted.json".to_owned(), state_bytes));

    let mut doctor_val =
        serde_json::to_value(&snapshot.doctor).map_err(|e| format!("序列化诊断报告失败：{e}"))?;
    redact_sensitive_json(&mut doctor_val);
    if let Ok(bytes) = serde_json::to_vec_pretty(&doctor_val) {
        entries.push(("doctor_report.json".to_owned(), bytes));
    }

    for (file_name, bundle_name) in [
        ("settings.json", "settings_redacted.json"),
        ("service_status.json", "service_status_redacted.json"),
        ("window_fit_recovery.json", "window_fit_recovery.json"),
    ] {
        let p = data_dir.join(file_name);
        if let Ok(raw) = fs::read_to_string(&p) {
            let content = match serde_json::from_str::<Value>(&raw) {
                Ok(mut parsed) => {
                    redact_sensitive_json(&mut parsed);
                    serde_json::to_vec_pretty(&parsed).unwrap_or_default()
                }
                Err(_) => redact_sensitive_text(&raw).into_bytes(),
            };
            entries.push((bundle_name.to_owned(), content));
        }
    }

    let logs = collect_redacted_logs_tail(data_dir, MAX_LOG_TAIL_BYTES);
    entries.push(("logs_tail.txt".to_owned(), logs.into_bytes()));

    let zip_bytes = build_stored_zip(&entries);
    let final_path = dest_dir.join(format!("yqdesk-diag-{now_secs}.zip"));
    let tmp_path = dest_dir.join(format!(
        ".yqdesk-diag-{now_secs}-{}.tmp",
        std::process::id()
    ));
    let mut f = fs::File::create(&tmp_path)
        .map_err(|e| format!("无法创建诊断包临时文件 {}：{e}", tmp_path.display()))?;
    f.write_all(&zip_bytes)
        .and_then(|()| f.sync_all())
        .map_err(|e| format!("写入诊断包失败：{e}"))?;
    drop(f);
    fs::rename(&tmp_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("保存诊断包失败：{e}")
    })?;
    Ok(final_path)
}

fn default_export_dir(data_dir: &Path) -> PathBuf {
    file_host::receive_dir().unwrap_or_else(|_| data_dir.join("diagnostics"))
}

fn collect_redacted_logs_tail(data_dir: &Path, max_bytes: usize) -> String {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for dir in [data_dir.to_path_buf(), data_dir.join("logs")] {
        if let Ok(rd) = fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("log"))
                {
                    candidates.push(p);
                }
            }
        }
    }
    candidates.sort();
    if candidates.is_empty() {
        return "No local .log files found in data directory.\n".to_owned();
    }

    let mut combined = String::new();
    for p in candidates.into_iter().rev().take(4) {
        if combined.len() >= max_bytes {
            break;
        }
        if let Ok(bytes) = fs::read(&p) {
            let slice = if bytes.len() > max_bytes {
                &bytes[bytes.len() - max_bytes..]
            } else {
                &bytes[..]
            };
            let text = String::from_utf8_lossy(slice);
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "app.log".to_owned());
            combined.push_str(&format!("===== {name} =====\n"));
            combined.push_str(&redact_sensitive_text(&text));
            if !combined.ends_with('\n') {
                combined.push('\n');
            }
        }
    }
    if combined.len() > max_bytes {
        let mut start = combined.len() - max_bytes;
        while !combined.is_char_boundary(start) {
            start += 1;
        }
        combined.drain(..start);
    }
    combined
}

/// Builds a standards-compliant stored (method 0) ZIP archive with exact
/// IEEE CRC-32 checksums via `flate2::Crc`.
fn build_stored_zip(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();

    for (name, data) in files {
        let name_bytes = name.as_bytes();
        let local_offset = out.len() as u32;
        let mut crc = Crc::new();
        crc.update(data);
        let crc32 = crc.sum();
        let size = data.len() as u32;

        // Local file header
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 filename flag
        out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc32.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
        central.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc32.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&local_offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let central_offset = out.len() as u32;
    let central_size = central.len() as u32;
    out.extend_from_slice(&central);

    // End of central directory record
    let count = files.len() as u16;
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // central dir disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_diagnostic_bundle_produces_valid_zip_with_zero_secret_leakage() {
        let data_dir = tempfile::tempdir().unwrap();
        let dest_dir = tempfile::tempdir().unwrap();

        fs::write(
            data_dir.path().join("settings.json"),
            r#"{"server_url":"https://desktop.homedns.net","registration_code":"SUPER_REG_SECRET_999","gnb_passcode":"GNB_PASS_777"}"#,
        )
        .unwrap();
        fs::write(
            data_dir.path().join("runtime.log"),
            "INFO auth header Authorization: Bearer MY_JWT_SECRET_TOKEN\n\
             WARN share link https://desktop.homedns.net/s/SECRET_SHARE_SLUG_XYZ expired\n\
             INFO dial passcode=RAW_PASS_456 ok\n",
        )
        .unwrap();

        let mut snap = AppStateSnapshot {
            device_code: "AB12CD34".to_owned(),
            registration_code: "REG_CODE_SECRET".to_owned(),
            ticket: "yqdesk:1:SECRET_TICKET_BLOB".to_owned(),
            ..AppStateSnapshot::default()
        };
        snap.share.share_url = "https://desktop.homedns.net/s/LIVE_SHARE_SECRET".to_owned();

        let zip_path = export_diagnostic_bundle_to(data_dir.path(), dest_dir.path(), &snap)
            .expect("export zip succeeds");
        assert!(zip_path.is_file());

        let raw = fs::read(&zip_path).unwrap();
        assert_eq!(
            &raw[0..4],
            b"PK\x03\x04",
            "must start with ZIP local header"
        );
        assert!(
            raw.windows(4).any(|w| w == b"PK\x05\x06"),
            "must contain ZIP EOCD record"
        );

        let haystack = String::from_utf8_lossy(&raw);
        for leaked in [
            "AB12CD34",
            "REG_CODE_SECRET",
            "SUPER_REG_SECRET_999",
            "GNB_PASS_777",
            "MY_JWT_SECRET_TOKEN",
            "SECRET_SHARE_SLUG_XYZ",
            "RAW_PASS_456",
            "LIVE_SHARE_SECRET",
            "SECRET_TICKET_BLOB",
        ] {
            assert!(
                !haystack.contains(leaked),
                "diagnostic bundle must NEVER leak secret `{leaked}`"
            );
        }
        assert!(haystack.contains("state_redacted.json"));
        assert!(haystack.contains("doctor_report.json"));
        assert!(haystack.contains("logs_tail.txt"));
        assert!(haystack.contains(REDACTED_MARKER));
    }
}
