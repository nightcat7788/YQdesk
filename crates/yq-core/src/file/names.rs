//! Peer-name safety: a name that arrives on the wire is hostile input.
//!
//! A peer-supplied name is accepted only as a single, Windows-safe path
//! component; everything else is refused with [`FileReject::NameRejected`],
//! never silently rewritten. The rules apply on every platform: the peer
//! may send a Windows-hostile name to a receiver on any OS, and the write
//! boundary is the safety boundary.

use std::fs;
use std::path::{Path, PathBuf};

use crate::protocol::{FILE_NAME_MAX, FileReject};

/// Windows reserves these device names, with or without an extension,
/// case-insensitively (`CON`, `con.txt`, `LPT9.zip` are all taken).
const RESERVED_DEVICE_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Checks a peer-supplied file name; every rejection is
/// [`FileReject::NameRejected`]. The checks run in the order the task pins:
/// empty; over [`FILE_NAME_MAX`] bytes; a path separator, a drive colon, a
/// control character, or one of the punctuation marks Windows forbids
/// (`< > " | ? *`); `.` or `..`; a reserved device name; a trailing dot or
/// space. Refuse, never rewrite.
pub fn check_peer_name(name: &str) -> Result<(), FileReject> {
    if name.is_empty() {
        return Err(FileReject::NameRejected);
    }
    if name.len() > FILE_NAME_MAX {
        return Err(FileReject::NameRejected);
    }
    for ch in name.chars() {
        if matches!(ch, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*') || ch.is_control() {
            return Err(FileReject::NameRejected);
        }
    }
    if name == "." || name == ".." {
        return Err(FileReject::NameRejected);
    }
    // The device-name lookup uses the stem before the first dot, so
    // `con.txt` is refused but `console.txt` is fine.
    let stem = match name.split_once('.') {
        Some((stem, _)) => stem,
        None => name,
    };
    if RESERVED_DEVICE_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        return Err(FileReject::NameRejected);
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err(FileReject::NameRejected);
    }
    Ok(())
}

/// Returns the path inside `dir` where `name` may land without overwriting
/// anything: the name itself when it is free, else `stem (2).ext`,
/// `stem (3).ext`, ... The comparison is case-insensitive (`a.txt` blocks
/// `A.TXT` too): a received file never overwrites, whatever file system
/// the receive directory sits on.
pub fn collision_free(dir: &Path, name: &str) -> PathBuf {
    let taken: Vec<String> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
            .collect(),
        // A missing or unreadable directory cannot collide with anything;
        // the sink has already created it by the time this runs.
        Err(_) => Vec::new(),
    };
    let is_free = |candidate: &str| !taken.iter().any(|t| *t == candidate.to_lowercase());
    if is_free(name) {
        return dir.join(name);
    }
    // Each existing entry can block at most one suffix value, so the scan
    // below always finds a free name; `wrapping_add` keeps it panic-free
    // in principle.
    let mut n: u64 = 2;
    loop {
        let candidate = match name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
            _ => format!("{name} ({n})"),
        };
        if is_free(&candidate) {
            return dir.join(candidate);
        }
        n = n.wrapping_add(1);
    }
}
