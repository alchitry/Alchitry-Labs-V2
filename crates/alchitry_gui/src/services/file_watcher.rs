use std::{
    fs, io,
    path::Path,
    time::{Duration, Instant, SystemTime},
};

/// Window after recording a fingerprint during which an unchanged `(modified, len)` pair
/// still verifies content hashes, catching external edits within the same coarse
/// filesystem timestamp tick (e.g. fast scripts or tests).
const SAME_TICK_CONTENT_VERIFY_WINDOW: Duration = Duration::from_secs(3);

/// Lightweight on-disk identity for a watched file: modification timestamp, byte length,
/// and a deterministic 64-bit content hash.
#[derive(Clone, Debug)]
pub struct DiskFingerprint {
    pub modified: Option<SystemTime>,
    pub len: u64,
    pub content_hash: u64,
    recorded_at: Instant,
}

impl PartialEq for DiskFingerprint {
    fn eq(&self, other: &Self) -> bool {
        self.modified == other.modified
            && self.len == other.len
            && self.content_hash == other.content_hash
    }
}

impl Eq for DiskFingerprint {}

impl DiskFingerprint {
    /// Reads a UTF-8 file from disk and captures both its text and fingerprint.
    pub fn from_path(path: &Path) -> io::Result<(String, Self)> {
        let metadata = fs::metadata(path)?;
        let text = fs::read_to_string(path)?;
        let fingerprint = Self {
            modified: metadata.modified().ok(),
            len: metadata.len(),
            content_hash: hash_bytes(text.as_bytes()),
            recorded_at: Instant::now(),
        };
        Ok((text, fingerprint))
    }

    /// Captures a fingerprint for a file whose text is already known (e.g. right after
    /// loading or writing the file).
    pub fn from_path_and_text(path: &Path, text: &str) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        Some(Self {
            modified: metadata.modified().ok(),
            len: metadata.len(),
            content_hash: hash_bytes(text.as_bytes()),
            recorded_at: Instant::now(),
        })
    }

    /// Builds a fingerprint directly from metadata fields and text (primarily for tests).
    #[cfg(test)]
    pub(crate) fn from_parts(
        modified: Option<SystemTime>,
        len: u64,
        text: &str,
        recorded_at: Instant,
    ) -> Self {
        Self {
            modified,
            len,
            content_hash: hash_bytes(text.as_bytes()),
            recorded_at,
        }
    }
}

/// Result of probing a file on disk against its last recorded [`DiskFingerprint`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiskProbe {
    /// File on disk matches the expected fingerprint.
    Unchanged,
    /// Metadata (e.g. mtime) changed, but the content hash and length are identical.
    MetadataOnlyChanged(DiskFingerprint),
    /// File content changed on disk.
    Modified {
        text: String,
        fingerprint: DiskFingerprint,
    },
    /// File no longer exists on disk (`io::ErrorKind::NotFound`).
    Deleted,
    /// Transient I/O or UTF-8 error while probing (e.g. partial write or lock).
    Unreadable,
}

/// Computes a fast, deterministic 64-bit FNV-1a hash over raw bytes.
pub fn hash_bytes(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Probes `path` against `expected` without allocating or reading file content when
/// metadata proves the file is unchanged past the coarse-mtime safety window.
pub fn probe_file(path: &Path, expected: Option<&DiskFingerprint>) -> DiskProbe {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return DiskProbe::Deleted,
        Err(_) => return DiskProbe::Unreadable,
    };
    let modified = metadata.modified().ok();
    let len = metadata.len();

    if let Some(expected) = expected
        && expected.modified.is_some()
        && modified == expected.modified
        && len == expected.len
        && expected.recorded_at.elapsed() >= SAME_TICK_CONTENT_VERIFY_WINDOW
    {
        return DiskProbe::Unchanged;
    }

    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return DiskProbe::Deleted,
        Err(_) => return DiskProbe::Unreadable,
    };

    let fingerprint = DiskFingerprint {
        modified,
        len,
        content_hash: hash_bytes(text.as_bytes()),
        recorded_at: Instant::now(),
    };

    if let Some(expected) = expected
        && fingerprint.content_hash == expected.content_hash
        && fingerprint.len == expected.len
    {
        return if fingerprint.modified != expected.modified {
            DiskProbe::MetadataOnlyChanged(fingerprint)
        } else {
            DiskProbe::Unchanged
        };
    }

    DiskProbe::Modified { text, fingerprint }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
        time::{Duration, Instant},
    };

    use super::{DiskFingerprint, DiskProbe, hash_bytes, probe_file};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-file-watcher-test-{}-{id}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn hash_bytes_is_deterministic_and_distinguishes_edits() {
        assert_eq!(
            hash_bytes(b"module top () {}"),
            hash_bytes(b"module top () {}")
        );
        assert_ne!(
            hash_bytes(b"module top () {}"),
            hash_bytes(b"module bot () {}")
        );
    }

    #[test]
    fn probe_detects_same_length_edit_within_same_timestamp_tick() {
        let dir = TestDir::new();
        let file = dir.0.join("top.luc");
        fs::write(&file, "module aaa () {}\n").unwrap();
        let (text, fp) = DiskFingerprint::from_path(&file).unwrap();
        assert_eq!(text, "module aaa () {}\n");
        assert_eq!(probe_file(&file, Some(&fp)), DiskProbe::Unchanged);

        // Same byte length written immediately within the same filesystem mtime tick.
        fs::write(&file, "module bbb () {}\n").unwrap();
        match probe_file(&file, Some(&fp)) {
            DiskProbe::Modified {
                text: updated,
                fingerprint,
            } => {
                assert_eq!(updated, "module bbb () {}\n");
                assert_ne!(fingerprint.content_hash, fp.content_hash);
            }
            other => panic!("expected DiskProbe::Modified, got {other:?}"),
        }
    }

    #[test]
    fn probe_reports_metadata_only_change_when_content_is_identical() {
        let dir = TestDir::new();
        let file = dir.0.join("top.luc");
        let content = "module top () {}\n";
        fs::write(&file, content).unwrap();
        let (_, fp) = DiskFingerprint::from_path(&file).unwrap();
        let stale_mtime = fp
            .modified
            .map(|time| time.checked_sub(Duration::from_secs(10)).unwrap_or(time));
        let older_fp = DiskFingerprint::from_parts(
            stale_mtime,
            fp.len,
            content,
            Instant::now()
                .checked_sub(Duration::from_secs(10))
                .unwrap_or_else(Instant::now),
        );

        match probe_file(&file, Some(&older_fp)) {
            DiskProbe::MetadataOnlyChanged(refreshed) => {
                assert_eq!(refreshed.content_hash, older_fp.content_hash);
                assert_eq!(refreshed.len, older_fp.len);
            }
            other => panic!("expected DiskProbe::MetadataOnlyChanged, got {other:?}"),
        }
    }

    #[test]
    fn probe_detects_deletion() {
        let dir = TestDir::new();
        let file = dir.0.join("top.luc");
        fs::write(&file, "module top () {}\n").unwrap();
        let (_, fp) = DiskFingerprint::from_path(&file).unwrap();
        fs::remove_file(&file).unwrap();

        assert_eq!(probe_file(&file, Some(&fp)), DiskProbe::Deleted);
    }
}
