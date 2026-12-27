//! The local, file-system half of file transfer: peer-name safety, the
//! receiving sink with its resume sidecar, the sending source, the
//! directory browser, and the engine that joins them to the wire. Nothing
//! here writes outside the receive directory.

pub mod archive;
pub mod browse;
pub mod engine;
pub mod fast_hash;
pub mod names;
pub mod sink;
pub mod source;
pub mod tree_sync;
mod worker;

pub use archive::{
    ArchiveError, DirectoryStats, FOLDER_BUNDLE_EXT, FOLDER_BUNDLE_MAGIC, FOLDER_MAX_ENTRIES,
    TempBundleGuard, bundle_file_name_for_dir, bundle_file_name_for_name, is_folder_bundle_name,
    is_real_directory, is_symlink_or_reparse, pack_directory_to_bundle,
    pack_directory_to_bundle_with_limits, safe_bundle_stem, scan_directory_stats,
    scan_directory_stats_with_limits, stage_directory_bundle, unpack_bundle_to_dir,
    unpack_bundle_to_dir_with_limits, validate_archive_component, validate_archive_rel_path,
};
pub use browse::{list_dir, make_dir};
pub use engine::{
    Direction, FileEngine, FileEngineConfig, FileError, FileEvent, FileTransport, TransferState,
    TransferView,
};
pub use fast_hash::{
    FAST_ID_MAGIC, FAST_ID_SAMPLE_BYTES, ULTRA_FAST_THRESHOLD, ULTRA_SEGMENT_BYTES,
    compute_fast_file_id, hash_file_range, plan_ultra_transfer, segment_count, segment_range,
    set_ultra_fast_threshold_for_test, set_ultra_segment_bytes_for_test, ultra_fast_threshold,
    ultra_segment_bytes,
};
pub use names::{check_peer_name, collision_free};
pub use sink::{OfferMeta, Sink, SinkError};
pub use source::{hash_file, plan_transfer, send_stream, send_stream_into};
pub use tree_sync::{
    TREE_LARGE_FILE_THRESHOLD, TREE_MANIFEST_MAGIC, TREE_STATE_FILE, TreeManifestEntry, TreeScan,
    scan_tree_manifest, scan_tree_manifest_with_limits,
};
