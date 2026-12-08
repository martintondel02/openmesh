//! Atomic, private file writes for configuration that can contain secrets.
//!
//! Backbone/gateway configuration is rewritten in place today: a crash, a short write or a
//! concurrent reader can observe a truncated file, and a lost update can drop another request's
//! change. Write to a same-directory temp file, fsync it, and rename it over the target so readers
//! see either the old or the new complete document. Files are created with mode 0600 on Unix.

use std::io::Write;
use std::path::Path;

/// Write `bytes` to `path` atomically with owner-only permissions.
pub(crate) fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)?;
        // Persist the directory entry (best effort: not all platforms support this).
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn writes_complete_private_file_and_cleans_temp() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("nested/backbone.json");
        write_private_atomic(&path, br#"{"first":1}"#).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), br#"{"first":1}"#);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "config must be owner-only");
        }
        let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("nested"))
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains("tmp-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary files must not be left behind"
        );
    }

    #[test]
    fn concurrent_rewrites_never_leave_a_partial_document() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("links.json");
        let bodies: Vec<String> = (0..32)
            .map(|index| {
                format!(
                    r#"{{"version":1,"writer":{index},"padding":"{}"}}"#,
                    "x".repeat(4096)
                )
            })
            .collect();
        std::thread::scope(|scope| {
            for body in &bodies {
                let path = &path;
                scope.spawn(move || {
                    for _ in 0..8 {
                        write_private_atomic(path, body.as_bytes()).unwrap();
                    }
                });
            }
        });
        let final_bytes = std::fs::read(&path).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&final_bytes)
            .expect("the final file must be one complete JSON document");
        assert!(value["writer"].as_u64().is_some());
    }
}
