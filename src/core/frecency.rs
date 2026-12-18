use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Returns `~/Library/Application Support/command-space/frecency.tsv`.
pub fn default_frecency_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("command-space")
            .join("frecency.tsv"),
    )
}

pub fn load_frecency(path: &Path) -> HashMap<String, u32> {
    let mut map = HashMap::new();
    let Ok(contents) = fs::read_to_string(path) else {
        return map;
    };
    for line in contents.lines() {
        let Some((count_str, id)) = line.split_once('\t') else {
            continue;
        };
        if let Ok(count) = count_str.parse::<u32>() {
            if !id.is_empty() && count > 0 {
                map.insert(id.to_string(), count);
            }
        }
    }
    map
}

/// Atomically persists frecency scores using write-to-temp + rename.
pub fn save_frecency(path: &Path, frecency: &HashMap<String, u32>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut entries: Vec<(&String, &u32)> = frecency.iter().collect();
    entries.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));

    let mut out = String::with_capacity(entries.len() * 48);
    for (id, count) in entries {
        if *count > 0 && !id.contains('\n') && !id.contains('\t') {
            out.push_str(&count.to_string());
            out.push('\t');
            out.push_str(id);
            out.push('\n');
        }
    }

    let tmp_path = path.with_extension("tsv.tmp");
    fs::write(&tmp_path, out)?;
    fs::rename(&tmp_path, path)?;
    Ok(())
}
