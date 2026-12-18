use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32String};

#[inline]
fn ascii_alnum_bit(b: u8) -> u64 {
    match b {
        b'a'..=b'z' => 1u64 << (b - b'a'),
        b'A'..=b'Z' => 1u64 << (b - b'A'),
        b'0'..=b'9' => 1u64 << (26 + (b - b'0')),
        _ => 0,
    }
}

fn compute_name_mask(name: &str) -> u64 {
    let mut mask = 0u64;
    for b in name.bytes() {
        mask |= ascii_alnum_bit(b);
    }
    mask
}

/// Computes a sound 64-bit ASCII alphanumeric prefilter mask for a nucleo query.
/// Returns 0 (disable prefilter) if the query uses nucleo special operators (`!`, `|`, `'`, `^`, `$`)
/// or non-ASCII characters so semantics stay 100% identical to `Pattern::score`.
fn compute_query_mask(query: &str) -> u64 {
    let mut mask = 0u64;
    for b in query.bytes() {
        if !b.is_ascii() {
            return 0;
        }
        match b {
            b'!' | b'|' | b'\'' | b'^' | b'$' => return 0,
            b' ' | b'\t' => {}
            _ => mask |= ascii_alnum_bit(b),
        }
    }
    mask
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchTarget {
    AppBundle(PathBuf),
    RexWindow {
        session_id: String,
        window_id: String,
        block_id: Option<String>,
        app_path: PathBuf,
    },
    RexRun {
        command: String,
        app_path: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEntry {
    /// Canonical identifier (normalized path string or `rex:<session>:<window>`).
    pub id: String,
    /// Display name shown in the launcher (e.g. "Visual Studio Code" or "Bazel delta").
    pub name: String,
    /// Pre-lowercased name for zero-allocation deterministic sorting.
    pub name_lower: String,
    /// 64-bit ASCII alphanumeric character presence bitmask for 1-cycle prefiltering.
    pub ascii_mask: u64,
    /// Pre-converted UTF-32 haystack so keystrokes avoid UTF-8 -> UTF-32 conversion.
    pub name_utf32: Utf32String,
    /// Path used for icon lookup (the `.app` bundle, or `/Applications/Rex.app` for Rex tabs).
    pub path: PathBuf,
    /// Compact right-aligned label (e.g. "/Applications" or "Rex · starlift-flywheel").
    pub subtitle: String,
    /// Action executed when confirmed.
    pub target: LaunchTarget,
}

impl AppEntry {
    pub fn new(id: String, name: String, path: PathBuf, subtitle: String) -> Self {
        let target = LaunchTarget::AppBundle(path.clone());
        Self::new_with_target(id, name, path, subtitle, target)
    }

    pub fn new_with_target(
        id: String,
        name: String,
        path: PathBuf,
        subtitle: String,
        target: LaunchTarget,
    ) -> Self {
        let name_lower = name.to_lowercase();
        let ascii_mask = compute_name_mask(&name_lower);
        let name_utf32 = Utf32String::from(name.as_str());
        Self {
            id,
            name,
            name_lower,
            ascii_mask,
            name_utf32,
            path,
            subtitle,
            target,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankedMatch {
    pub app: Arc<AppEntry>,
    pub score: u32,
}

pub struct FuzzyRanker {
    matcher: Matcher,
    scratch: Vec<(u32, u32, usize)>,
}

impl Default for FuzzyRanker {
    fn default() -> Self {
        Self {
            matcher: Matcher::new(Config::DEFAULT),
            scratch: Vec::with_capacity(256),
        }
    }
}

impl FuzzyRanker {
    /// Mirrors `RankAndFilter(q, cat, frec)` in `spec/Launcher.tla`.
    pub fn rank_and_filter(
        &mut self,
        query: &str,
        catalog: &[Arc<AppEntry>],
        frecency: &HashMap<String, u32>,
    ) -> Vec<RankedMatch> {
        let trimmed = query.trim();
        self.scratch.clear();

        // `!<query>` autocompletes existing Rex tabs/panes AND offers running `<query>` in a new Rex pane.
        if let Some(rest) = trimmed.strip_prefix('!') {
            let cmd = rest.trim();
            let rex_entries: Vec<Arc<AppEntry>> = catalog
                .iter()
                .filter(|e| matches!(e.target, LaunchTarget::RexWindow { .. }))
                .cloned()
                .collect();

            let mut out = if cmd.is_empty() {
                self.rank_slice_empty(&rex_entries, frecency)
            } else {
                self.rank_slice_fuzzy(cmd, &rex_entries, frecency)
            };

            if !cmd.is_empty() {
                let rex_app = catalog
                    .iter()
                    .find_map(|e| match &e.target {
                        LaunchTarget::RexWindow { app_path, .. } => Some(app_path.clone()),
                        LaunchTarget::AppBundle(p)
                            if p.file_name().and_then(|n| n.to_str()) == Some("Rex.app") =>
                        {
                            Some(p.clone())
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| PathBuf::from("/Applications/Rex.app"));
                let entry = AppEntry::new_with_target(
                    format!("rex-run:{cmd}"),
                    cmd.to_string(),
                    rex_app.clone(),
                    "Rex · new pane".to_string(),
                    LaunchTarget::RexRun {
                        command: cmd.to_string(),
                        app_path: rex_app,
                    },
                );
                out.push(RankedMatch {
                    app: Arc::new(entry),
                    score: 0,
                });
            }
            return out;
        }

        if trimmed.is_empty() {
            self.rank_slice_empty(catalog, frecency)
        } else {
            self.rank_slice_fuzzy(trimmed, catalog, frecency)
        }
    }

    fn rank_slice_empty(
        &mut self,
        catalog: &[Arc<AppEntry>],
        frecency: &HashMap<String, u32>,
    ) -> Vec<RankedMatch> {
        self.scratch.clear();
        if frecency.is_empty() {
            return catalog
                .iter()
                .map(|app| RankedMatch {
                    app: Arc::clone(app),
                    score: 0,
                })
                .collect();
        }
        for (idx, app) in catalog.iter().enumerate() {
            if let Some(&frec) = frecency.get(&app.id) {
                if frec > 0 {
                    self.scratch.push((frec, frec, idx));
                }
            }
        }
        self.scratch.sort_unstable_by(|a, b| {
            let app_a = &catalog[a.2];
            let app_b = &catalog[b.2];
            b.1.cmp(&a.1)
                .then_with(|| app_a.name_lower.cmp(&app_b.name_lower))
                .then_with(|| app_a.id.cmp(&app_b.id))
        });
        let mut out = Vec::with_capacity(catalog.len());
        for &(score, _, idx) in &self.scratch {
            out.push(RankedMatch {
                app: Arc::clone(&catalog[idx]),
                score,
            });
        }
        for app in catalog {
            if frecency.get(&app.id).copied().unwrap_or(0) == 0 {
                out.push(RankedMatch {
                    app: Arc::clone(app),
                    score: 0,
                });
            }
        }
        out
    }

    fn rank_slice_fuzzy(
        &mut self,
        trimmed: &str,
        catalog: &[Arc<AppEntry>],
        frecency: &HashMap<String, u32>,
    ) -> Vec<RankedMatch> {
        self.scratch.clear();
        let query_mask = compute_query_mask(trimmed);
        let pattern = Pattern::parse(trimmed, CaseMatching::Smart, Normalization::Smart);
        for (idx, app) in catalog.iter().enumerate() {
            if (app.ascii_mask & query_mask) != query_mask {
                continue;
            }
            let haystack = app.name_utf32.slice(..);
            if let Some(match_score) = pattern.score(haystack, &mut self.matcher) {
                let frec = frecency.get(&app.id).copied().unwrap_or(0);
                let boosted = match_score.saturating_add(frec.min(64).saturating_mul(6));
                self.scratch.push((boosted, frec, idx));
            }
        }
        self.scratch.sort_unstable_by(|a, b| {
            let app_a = &catalog[a.2];
            let app_b = &catalog[b.2];
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| app_a.name.len().cmp(&app_b.name.len()))
                .then_with(|| app_a.name_lower.cmp(&app_b.name_lower))
                .then_with(|| app_a.id.cmp(&app_b.id))
        });

        self.scratch
            .iter()
            .map(|&(score, _, idx)| RankedMatch {
                app: Arc::clone(&catalog[idx]),
                score,
            })
            .collect()
    }
}
