use std::path::PathBuf;
use std::sync::Arc;

use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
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
    if !name.is_ascii() {
        return u64::MAX;
    }
    let mut mask = 0u64;
    for b in name.bytes() {
        mask |= ascii_alnum_bit(b);
    }
    mask
}

/// Computes a sound 64-bit ASCII alphanumeric prefilter mask for a fuzzy query.
/// Returns 0 (disable prefilter) if the query contains non-ASCII characters so
/// Unicode normalization stays identical to `Pattern::score`.
fn compute_query_mask(query: &str) -> u64 {
    let mut mask = 0u64;
    for b in query.bytes() {
        if !b.is_ascii() {
            return 0;
        }
        mask |= ascii_alnum_bit(b);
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
    scratch: Vec<(u32, usize)>,
}

impl Default for FuzzyRanker {
    fn default() -> Self {
        let mut config = Config::DEFAULT;
        config.prefer_prefix = true;
        Self {
            matcher: Matcher::new(config),
            scratch: Vec::with_capacity(256),
        }
    }
}

impl FuzzyRanker {
    /// Filters and ranks `catalog` for `query` using prefix-preferring fuzzy matching.
    pub fn rank_and_filter(&mut self, query: &str, catalog: &[Arc<AppEntry>]) -> Vec<RankedMatch> {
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
                self.rank_slice_empty(&rex_entries)
            } else {
                self.rank_slice_fuzzy(cmd, &rex_entries)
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
            self.rank_slice_empty(catalog)
        } else {
            self.rank_slice_fuzzy(trimmed, catalog)
        }
    }

    fn rank_slice_empty(&mut self, catalog: &[Arc<AppEntry>]) -> Vec<RankedMatch> {
        catalog
            .iter()
            .map(|app| RankedMatch {
                app: Arc::clone(app),
                score: 0,
            })
            .collect()
    }

    fn rank_slice_fuzzy(&mut self, trimmed: &str, catalog: &[Arc<AppEntry>]) -> Vec<RankedMatch> {
        self.scratch.clear();
        let query_mask = compute_query_mask(trimmed);
        let pattern = Pattern::new(
            trimmed,
            CaseMatching::Ignore,
            Normalization::Smart,
            AtomKind::Fuzzy,
        );
        for (idx, app) in catalog.iter().enumerate() {
            if (app.ascii_mask & query_mask) != query_mask {
                continue;
            }
            let haystack = app.name_utf32.slice(..);
            if let Some(match_score) = pattern.score(haystack, &mut self.matcher) {
                self.scratch.push((match_score, idx));
            }
        }
        self.scratch.sort_unstable_by(|a, b| {
            let app_a = &catalog[a.1];
            let app_b = &catalog[b.1];
            b.0.cmp(&a.0)
                .then_with(|| app_a.name.len().cmp(&app_b.name.len()))
                .then_with(|| app_a.name_lower.cmp(&app_b.name_lower))
                .then_with(|| app_a.id.cmp(&app_b.id))
        });

        self.scratch
            .iter()
            .map(|&(score, idx)| RankedMatch {
                app: Arc::clone(&catalog[idx]),
                score,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> Arc<AppEntry> {
        let path = PathBuf::from(format!("/Applications/{name}.app"));
        Arc::new(AppEntry::new(
            path.to_string_lossy().into_owned(),
            name.to_string(),
            path,
            "/Applications".to_string(),
        ))
    }

    #[test]
    fn prefix_match_outranks_shorter_second_word_match() {
        let catalog = vec![app("Keychain Access"), app("Activity Monitor")];
        let mut ranker = FuzzyRanker::default();
        let results = ranker.rank_and_filter("ac", &catalog);

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].app.name, "Activity Monitor");
        assert_eq!(results[1].app.name, "Keychain Access");
        assert!(results[0].score > results[1].score);
    }

    #[test]
    fn shorter_prefix_match_wins_tie() {
        let catalog = vec![app("Safari Technology Preview"), app("Safari")];
        let mut ranker = FuzzyRanker::default();
        let results = ranker.rank_and_filter("saf", &catalog);

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].app.name, "Safari");
        assert_eq!(results[1].app.name, "Safari Technology Preview");
    }

    #[test]
    fn case_insensitive_matching_for_capitalized_and_caps_lock_queries() {
        let catalog = vec![
            app("zoom.us"),
            app("Visual Studio Code"),
            app("Keychain Access"),
            app("Activity Monitor"),
        ];
        let mut ranker = FuzzyRanker::default();

        let zoom = ranker.rank_and_filter("Zoom", &catalog);
        assert_eq!(zoom.len(), 1);
        assert_eq!(zoom[0].app.name, "zoom.us");

        let vsc = ranker.rank_and_filter("Vsc", &catalog);
        assert_eq!(vsc.len(), 1);
        assert_eq!(vsc[0].app.name, "Visual Studio Code");

        let ac = ranker.rank_and_filter("AC", &catalog);
        assert_eq!(ac.len(), 3);
        assert_eq!(ac[0].app.name, "Activity Monitor");
        assert_eq!(ac[1].app.name, "Keychain Access");
        assert_eq!(ac[2].app.name, "Visual Studio Code");
    }

    #[test]
    fn accented_names_match_ascii_queries() {
        let catalog = vec![app("Café"), app("Calendar")];
        let mut ranker = FuzzyRanker::default();
        let results = ranker.rank_and_filter("cafe", &catalog);

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].app.name, "Café");
    }

    #[test]
    fn punctuation_is_matched_literally_not_as_fzf_operators() {
        let catalog = vec![app("foo !bar"), app("can't stop")];
        let mut ranker = FuzzyRanker::default();

        let bang = ranker.rank_and_filter("foo !bar", &catalog);
        assert_eq!(bang.len(), 1);
        assert_eq!(bang[0].app.name, "foo !bar");

        let quote = ranker.rank_and_filter("can't", &catalog);
        assert_eq!(quote.len(), 1);
        assert_eq!(quote[0].app.name, "can't stop");
    }
}
