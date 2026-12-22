//! The local directory browser: one [`FileListing`] per directory —
//! subdirectories first, names ascending, capped at the listing bound —
//! and single-level directory creation. Neither touches the network; the
//! caller decides which paths a peer may name.

use std::fs;
use std::io;
use std::path::Path;
use std::time::UNIX_EPOCH;

use crate::protocol::{FILE_LIST_MAX_ENTRIES, FileEntry, FileListing};

/// Lists `path` into a [`FileListing`]. Never panics: a failure to read
/// the directory itself (missing, unreadable, not a directory) lands in
/// the `error` field with `entries` left empty, and an entry whose own
/// metadata cannot be read is skipped. Subdirectories come first and both
/// groups are sorted by name in ascending byte order, so the cut at
/// [`FILE_LIST_MAX_ENTRIES`] is deterministic; past the cap `truncated`
/// is set.
pub fn list_dir(path: &Path) -> FileListing {
    let mut listing = FileListing {
        path: path.to_string_lossy().into_owned(),
        error: String::new(),
        truncated: false,
        entries: Vec::new(),
    };
    let read = match fs::read_dir(path) {
        Ok(read) => read,
        Err(err) => {
            listing.error = err.to_string();
            return listing;
        }
    };
    for entry in read {
        let Ok(entry) = entry else { continue };
        let Ok(md) = entry.metadata() else { continue };
        let is_dir = md.is_dir();
        listing.entries.push(FileEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            is_dir,
            // A directory's byte size is meaningless for the browser; the
            // plan pins it to 0.
            size: if is_dir { 0 } else { md.len() },
            modified_ms: modified_ms(&md),
        });
    }
    listing
        .entries
        .sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
    if listing.entries.len() > FILE_LIST_MAX_ENTRIES {
        listing.entries.truncate(FILE_LIST_MAX_ENTRIES);
        listing.truncated = true;
    }
    listing
}

/// Creates one directory at `path`. One level only — silently creating
/// parents would hide typos — and creating it twice is
/// [`io::ErrorKind::AlreadyExists`], not a shrug.
pub fn make_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// Modification time in Unix milliseconds; `0` when the platform cannot
/// provide it or it predates the epoch.
fn modified_ms(md: &fs::Metadata) -> u64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0))
}
