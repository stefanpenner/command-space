use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::core::AppEntry;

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
    let tmp = path.with_extension("tsv.tmp");
    fs::write(&tmp, out)?;
    fs::rename(&tmp, path)?;
    Ok(())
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
}
