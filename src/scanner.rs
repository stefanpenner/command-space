use std::collections::HashSet;
use std::ffi::{c_void, CString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::core::AppEntry;

const O_EVTONLY: i32 = 0x0000_8000;
const O_CLOEXEC: i32 = 0x0100_0000;
const F_SETFD: i32 = 2;
const FD_CLOEXEC: i32 = 1;
const EVFILT_VNODE: i16 = -4;
const EV_ADD: u16 = 0x0001;
const EV_ENABLE: u16 = 0x0004;
const EV_CLEAR: u16 = 0x0020;
const NOTE_DELETE: u32 = 0x0000_0001;
const NOTE_WRITE: u32 = 0x0000_0002;
const NOTE_EXTEND: u32 = 0x0000_0004;
const NOTE_RENAME: u32 = 0x0000_0020;
const EINTR: i32 = 4;

#[repr(C)]
#[derive(Clone, Copy)]
struct Kevent {
    ident: usize,
    filter: i16,
    flags: u16,
    fflags: u32,
    data: isize,
    udata: *mut c_void,
}

impl Default for Kevent {
    fn default() -> Self {
        Self {
            ident: 0,
            filter: 0,
            flags: 0,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        }
    }
}

#[repr(C)]
struct Timespec {
    tv_sec: isize,
    tv_nsec: isize,
}

unsafe extern "C" {
    fn kqueue() -> i32;
    fn kevent(
        kq: i32,
        changelist: *const Kevent,
        nchanges: i32,
        eventlist: *mut Kevent,
        nevents: i32,
        timeout: *const Timespec,
    ) -> i32;
    fn open(path: *const i8, oflag: i32, ...) -> i32;
    fn close(fd: i32) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
}

/// Outcome of waiting on a [`DirWatcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchEvent {
    Changed,
    Timeout,
    Error,
}

/// RAII macOS `kqueue` (`EVFILT_VNODE`) watcher over a set of directories.
///
/// All directory descriptors and the kqueue descriptor are opened with `CLOEXEC`
/// and closed unconditionally in `Drop`.
pub struct DirWatcher {
    kq: i32,
    dir_fds: Vec<i32>,
}

impl DirWatcher {
    pub fn new(dirs: &[PathBuf]) -> std::io::Result<Self> {
        let kq = unsafe { kqueue() };
        if kq < 0 {
            return Err(std::io::Error::last_os_error());
        }
        unsafe {
            let _ = fcntl(kq, F_SETFD, FD_CLOEXEC);
        }

        let mut dir_fds = Vec::with_capacity(dirs.len());
        for dir in dirs {
            let Ok(c_path) = CString::new(dir.as_os_str().as_bytes()) else {
                continue;
            };
            let fd = unsafe { open(c_path.as_ptr(), O_EVTONLY | O_CLOEXEC) };
            if fd < 0 {
                continue;
            }
            let change = Kevent {
                ident: fd as usize,
                filter: EVFILT_VNODE,
                flags: EV_ADD | EV_ENABLE | EV_CLEAR,
                fflags: NOTE_DELETE | NOTE_WRITE | NOTE_EXTEND | NOTE_RENAME,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            let rc = unsafe {
                kevent(
                    kq,
                    &change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                )
            };
            if rc < 0 {
                unsafe {
                    let _ = close(fd);
                }
            } else {
                dir_fds.push(fd);
            }
        }

        Ok(Self { kq, dir_fds })
    }

    pub fn watched_count(&self) -> usize {
        self.dir_fds.len()
    }

    /// Blocks until any watched directory changes or `timeout` expires.
    pub fn wait(&self, timeout: Option<Duration>) -> WatchEvent {
        let deadline = timeout.map(|d| Instant::now() + d);
        let mut event = Kevent::default();

        loop {
            let ts = deadline.map(|dl| {
                let rem = dl.saturating_duration_since(Instant::now());
                Timespec {
                    tv_sec: rem.as_secs() as isize,
                    tv_nsec: rem.subsec_nanos() as isize,
                }
            });
            let ts_ptr = ts
                .as_ref()
                .map_or(std::ptr::null(), |t| t as *const Timespec);

            let n = unsafe { kevent(self.kq, std::ptr::null(), 0, &mut event, 1, ts_ptr) };
            if n > 0 {
                return WatchEvent::Changed;
            }
            if n == 0 {
                return WatchEvent::Timeout;
            }
            if std::io::Error::last_os_error().raw_os_error() == Some(EINTR) {
                continue;
            }
            return WatchEvent::Error;
        }
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        for &fd in &self.dir_fds {
            unsafe {
                let _ = close(fd);
            }
        }
        if self.kq >= 0 {
            unsafe {
                let _ = close(self.kq);
            }
        }
    }
}

/// Returns `~/Library/Application Support/command-space/catalog.tsv`.
pub fn default_catalog_cache_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("command-space")
            .join("catalog.tsv"),
    )
}

/// Loads the warm `.app` catalog cache in a single file read (<0.2ms).
pub fn load_catalog_cache(path: &Path) -> Option<Vec<AppEntry>> {
    let contents = fs::read_to_string(path).ok()?;
    let mut apps = Vec::with_capacity(256);
    for line in contents.lines() {
        let mut parts = line.splitn(4, '\t');
        let (Some(id), Some(name), Some(app_path), Some(subtitle)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if id.is_empty() || name.is_empty() {
            continue;
        }
        apps.push(AppEntry::new(
            id.to_string(),
            name.to_string(),
            PathBuf::from(app_path),
            subtitle.to_string(),
        ));
    }
    if apps.is_empty() {
        None
    } else {
        Some(apps)
    }
}

/// Atomically persists the scanned catalog to disk for sub-millisecond next startup.
pub fn save_catalog_cache(path: &Path, apps: &[AppEntry]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut out = String::with_capacity(apps.len() * 80);
    for app in apps {
        let p = app.path.to_string_lossy();
        if app.id.contains('\t')
            || app.id.contains('\n')
            || app.name.contains('\t')
            || app.name.contains('\n')
            || p.contains('\t')
            || p.contains('\n')
        {
            continue;
        }
        out.push_str(&app.id);
        out.push('\t');
        out.push_str(&app.name);
        out.push('\t');
        out.push_str(&p);
        out.push('\t');
        out.push_str(&app.subtitle);
        out.push('\n');
    }
    crate::core::atomic_fs::atomic_write_string(path, &out)
}

/// Directories scanned for `.app` bundles on macOS.
pub fn default_app_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Applications/Utilities"),
        PathBuf::from("/System/Library/CoreServices/Applications"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        let user_apps = PathBuf::from(home).join("Applications");
        dirs.push(user_apps);
    }
    dirs
}

/// Computes a cheap directory mtime fingerprint to detect installed/removed apps
/// without rescanning everything unnecessarily.
pub fn dir_fingerprint(dirs: &[PathBuf]) -> Vec<(PathBuf, Option<SystemTime>)> {
    let mut fp = Vec::with_capacity(dirs.len());
    for dir in dirs {
        let mtime = fs::metadata(dir).and_then(|m| m.modified()).ok();
        fp.push((dir.clone(), mtime));
    }
    fp
}

/// Scans standard macOS application folders using `d_type` (`DirEntry::file_type`)
/// to avoid per-entry `stat()` and `canonicalize()` syscalls.
pub fn scan_applications() -> Vec<AppEntry> {
    let dirs = default_app_dirs();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut seen_ids = HashSet::with_capacity(256);
    let mut apps = Vec::with_capacity(256);

    for dir in &dirs {
        scan_dir(dir, 0, home.as_deref(), &mut seen_ids, &mut apps);
    }

    let finder = PathBuf::from("/System/Library/CoreServices/Finder.app");
    if finder.exists() {
        maybe_push_app(&finder, false, home.as_deref(), &mut seen_ids, &mut apps);
    }

    apps.sort_unstable_by(|a, b| a.name_lower.cmp(&b.name_lower));
    apps
}

fn scan_dir(
    dir: &Path,
    depth: usize,
    home: Option<&Path>,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<AppEntry>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let subtitle = shorten_home(dir, home);
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        if name_str.is_empty() || name_str.starts_with('.') {
            continue;
        }

        if let Some(stem) = name_str
            .strip_suffix(".app")
            .or_else(|| name_str.strip_suffix(".APP"))
        {
            let is_symlink = entry.file_type().map(|ft| ft.is_symlink()).unwrap_or(false);
            let path = entry.path();
            push_app_with_subtitle(&path, stem, is_symlink, &subtitle, seen_ids, out);
            continue;
        }

        if depth == 0 {
            if let Ok(ft) = entry.file_type() {
                if ft.is_dir() {
                    scan_dir(&entry.path(), depth + 1, home, seen_ids, out);
                }
            }
        }
    }
}

fn maybe_push_app(
    path: &Path,
    is_symlink: bool,
    home: Option<&Path>,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<AppEntry>,
) {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return;
    };
    if stem.is_empty() || stem.starts_with('.') {
        return;
    }
    let subtitle = path
        .parent()
        .map(|p| shorten_home(p, home))
        .unwrap_or_else(|| "/Applications".to_string());
    push_app_with_subtitle(path, stem, is_symlink, &subtitle, seen_ids, out);
}

fn push_app_with_subtitle(
    path: &Path,
    stem: &str,
    is_symlink: bool,
    subtitle: &str,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<AppEntry>,
) {
    let id = if is_symlink {
        fs::canonicalize(path)
            .unwrap_or_else(|_| path.to_path_buf())
            .to_string_lossy()
            .into_owned()
    } else {
        path.to_string_lossy().into_owned()
    };

    if !seen_ids.insert(id.clone()) {
        return;
    }

    out.push(AppEntry::new(
        id,
        stem.to_string(),
        path.to_path_buf(),
        subtitle.to_string(),
    ));
}

fn shorten_home(path: &Path, home: Option<&Path>) -> String {
    if let Some(home_path) = home {
        if let Ok(rel) = path.strip_prefix(home_path) {
            return format!("~/{}", rel.display());
        }
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::FuzzyRanker;
    use std::sync::Arc;
    use std::time::Instant;

    #[test]
    fn scans_macos_applications() {
        let t0 = Instant::now();
        let apps = scan_applications();
        let elapsed = t0.elapsed();
        eprintln!("scan_applications: {} apps in {:.2} ms", apps.len(), elapsed.as_secs_f64() * 1000.0);
        assert!(!apps.is_empty(), "expected at least one macOS .app bundle");
        assert!(
            apps.iter().any(|a| a.name == "Finder" || a.name == "Safari"),
            "expected system apps like Finder or Safari in scan results"
        );
    }

    #[test]
    fn fuzzy_query_benchmark_on_real_catalog() {
        let apps: Vec<Arc<AppEntry>> = scan_applications().into_iter().map(Arc::new).collect();
        let mut ranker = FuzzyRanker::default();
        let empty_priorities = std::collections::HashMap::new();
        let queries = ["", "s", "sa", "saf", "vsc", "term", "gho", "xcode"];

        for q in queries {
            let _ = ranker.rank_and_filter(q, &apps, &empty_priorities);
        }

        let iters = 1000;
        let t0 = Instant::now();
        for _ in 0..iters {
            for q in queries {
                let _ = ranker.rank_and_filter(q, &apps, &empty_priorities);
            }
        }
        let elapsed = t0.elapsed();
        let per_query_us = elapsed.as_secs_f64() * 1_000_000.0 / (iters * queries.len()) as f64;
        eprintln!(
            "catalog={} apps | avg fuzzy query: {:.1} µs",
            apps.len(),
            per_query_us
        );
    }

    #[test]
    fn dir_watcher_wakes_promptly_on_file_creation_and_times_out_when_idle() {
        let unique = format!(
            "command-space-watch-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let tmp_dir = std::env::temp_dir().join(unique);
        fs::create_dir_all(&tmp_dir).expect("create temp dir");

        let watcher = DirWatcher::new(std::slice::from_ref(&tmp_dir)).expect("create DirWatcher");
        assert_eq!(watcher.watched_count(), 1);

        // Idle timeout should sleep cleanly and return Timeout.
        let t_idle = Instant::now();
        let idle_ev = watcher.wait(Some(Duration::from_millis(60)));
        let idle_elapsed = t_idle.elapsed();
        assert_eq!(idle_ev, WatchEvent::Timeout);
        assert!(
            idle_elapsed >= Duration::from_millis(40),
            "idle wait returned too early: {idle_elapsed:?}"
        );

        // File creation should wake kqueue in < 100ms.
        let (tx, rx) = std::sync::mpsc::channel();
        let dir_for_writer = tmp_dir.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            let created_at = Instant::now();
            fs::write(dir_for_writer.join("TestApp.app"), b"").expect("create file");
            let _ = tx.send(created_at);
        });

        let ev = watcher.wait(Some(Duration::from_secs(2)));
        let woke_at = Instant::now();
        let created_at = rx.recv().expect("writer timestamp");
        writer.join().expect("writer thread");

        assert_eq!(ev, WatchEvent::Changed);
        let latency = woke_at.saturating_duration_since(created_at);
        assert!(
            latency < Duration::from_millis(100),
            "DirWatcher wake latency exceeded 100ms: {latency:?}"
        );

        drop(watcher);
        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
