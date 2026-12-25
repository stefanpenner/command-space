use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Atomically writes `contents` to `path` using a unique per-write temp file in the
/// same directory, `sync_all()`, and `fs::rename()`.
///
/// Unique temp names prevent concurrent writers from colliding on a shared `.tmp` file,
/// and any write/sync/rename failure removes the temporary file before returning.
pub fn atomic_write_string(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let tmp_path = unique_temp_path(path);
    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

fn unique_temp_path(path: &Path) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp_name = format!(".{file_name}.{pid}.{seq}.tmp");
    match path.parent() {
        Some(parent) => parent.join(tmp_name),
        None => PathBuf::from(tmp_name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn concurrent_atomic_writes_never_collide_or_leak_tmp_files() {
        let dir = std::env::temp_dir().join(format!(
            "command-space-atomic-fs-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        let target = Arc::new(dir.join("priorities.tsv"));

        let mut handles = Vec::new();
        for tid in 0..8 {
            let p = Arc::clone(&target);
            handles.push(std::thread::spawn(move || {
                for iter in 0..25 {
                    let body = format!("{tid}\tentry-{iter}\n");
                    atomic_write_string(&p, &body).expect("atomic write must succeed");
                }
            }));
        }
        for h in handles {
            h.join().expect("writer thread panicked");
        }

        let final_body = fs::read_to_string(&*target).expect("final file readable");
        assert!(
            final_body.ends_with('\n') && final_body.contains('\t'),
            "final file must contain a complete line, got: {final_body:?}"
        );

        let leftovers: Vec<_> = fs::read_dir(&dir)
            .expect("read temp dir")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "expected zero leftover .tmp files, found: {leftovers:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
