use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Returns `~/Library/Application Support/command-space/priorities.tsv`.
pub fn default_priority_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("command-space")
            .join("priorities.tsv"),
    )
}

/// Loads user-adjusted per-entry priorities from disk.
/// Non-zero integer priorities (positive = boosted, negative = demoted) are stored.
pub fn load_priorities(path: &Path) -> HashMap<String, i32> {
    let mut map = HashMap::new();
    let Ok(contents) = fs::read_to_string(path) else {
        return map;
    };
    for line in contents.lines() {
        let Some((prio_str, id)) = line.split_once('\t') else {
            continue;
        };
        if let Ok(prio) = prio_str.parse::<i32>() {
            if !id.is_empty() && prio != 0 {
                map.insert(id.to_string(), prio);
            }
        }
    }
    map
}

/// Atomically persists per-entry priorities using write-to-temp + rename.
pub fn save_priorities(path: &Path, priorities: &HashMap<String, i32>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut entries: Vec<(&String, &i32)> = priorities
        .iter()
        .filter(|(id, prio)| **prio != 0 && !id.is_empty() && !id.contains('\n') && !id.contains('\t'))
        .collect();
    entries.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));

    let mut out = String::with_capacity(entries.len() * 48);
    for (id, prio) in entries {
        out.push_str(&prio.to_string());
        out.push('\t');
        out.push_str(id);
        out.push('\n');
    }

    let tmp_path = path.with_extension("tsv.tmp");
    fs::write(&tmp_path, out)?;
    fs::rename(&tmp_path, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_positive_negative_and_zero_pruning() {
        let dir = std::env::temp_dir().join(format!(
            "command-space-priority-test-{}",
            std::process::id()
        ));
        let path = dir.join("priorities.tsv");

        let mut map = HashMap::new();
        map.insert("/Applications/Google Chrome.app".to_string(), 2);
        map.insert(
            "/Applications/Chrome Remote Desktop Host Uninstaller.app".to_string(),
            -1,
        );
        map.insert("/Applications/Safari.app".to_string(), 0);

        save_priorities(&path, &map).expect("save priorities");
        let loaded = load_priorities(&path);

        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.get("/Applications/Google Chrome.app"), Some(&2));
        assert_eq!(
            loaded.get("/Applications/Chrome Remote Desktop Host Uninstaller.app"),
            Some(&-1)
        );
        assert!(!loaded.contains_key("/Applications/Safari.app"));

        let _ = fs::remove_dir_all(&dir);
    }
}
