use std::collections::HashMap;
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
    pub priority: i32,
}

pub struct FuzzyRanker {
    matcher: Matcher,
    scratch: Vec<(i32, u32, usize)>,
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

/// Converts sorted UTF-32 char indices in `text` into coalesced UTF-16
/// `(location, length)` ranges suitable for `NSRange` / `NSAttributedString`.
pub fn utf16_match_ranges(text: &str, char_indices: &[u32]) -> Vec<(usize, usize)> {
    if char_indices.is_empty() || text.is_empty() {
        return Vec::new();
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut idx_pos = 0usize;
    let mut utf16_offset = 0usize;

    for (char_idx, ch) in text.chars().enumerate() {
        let ch_utf16_len = ch.len_utf16();
        while idx_pos < char_indices.len() && (char_indices[idx_pos] as usize) < char_idx {
            idx_pos += 1;
        }
        if idx_pos < char_indices.len() && (char_indices[idx_pos] as usize) == char_idx {
            if let Some(last) = ranges.last_mut() {
                if last.0 + last.1 == utf16_offset {
                    last.1 += ch_utf16_len;
                } else {
                    ranges.push((utf16_offset, ch_utf16_len));
                }
            } else {
                ranges.push((utf16_offset, ch_utf16_len));
            }
            idx_pos += 1;
        }
        utf16_offset += ch_utf16_len;
        if idx_pos >= char_indices.len() {
            break;
        }
    }

    ranges
}

impl FuzzyRanker {
    /// Filters and ranks `catalog` for `query` using user priorities first,
    /// then prefix-preferring fuzzy matching.
    pub fn rank_and_filter(
        &mut self,
        query: &str,
        catalog: &[Arc<AppEntry>],
        priorities: &HashMap<String, i32>,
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
                self.rank_slice_empty(&rex_entries, priorities)
            } else {
                self.rank_slice_fuzzy(cmd, &rex_entries, priorities)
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
                    priority: 0,
                });
            }
            return out;
        }

        if trimmed.is_empty() {
            self.rank_slice_empty(catalog, priorities)
        } else {
            self.rank_slice_fuzzy(trimmed, catalog, priorities)
        }
    }

    /// Returns sorted, deduplicated UTF-32 character indices in `entry.name` that
    /// matched `query`, or an empty vector when the query is empty or synthetic.
    pub fn match_indices(&mut self, query: &str, entry: &AppEntry) -> Vec<u32> {
        if matches!(entry.target, LaunchTarget::RexRun { .. }) {
            return Vec::new();
        }
        let trimmed = query.trim();
        let effective = match trimmed.strip_prefix('!') {
            Some(rest) => rest.trim(),
            None => trimmed,
        };
        if effective.is_empty() {
            return Vec::new();
        }

        let pattern = Pattern::new(
            effective,
            CaseMatching::Ignore,
            Normalization::Smart,
            AtomKind::Fuzzy,
        );
        let mut indices = Vec::with_capacity(effective.len());
        if pattern
            .indices(entry.name_utf32.slice(..), &mut self.matcher, &mut indices)
            .is_some()
        {
            indices.sort_unstable();
            indices.dedup();
            indices
        } else {
            Vec::new()
        }
    }

    fn rank_slice_empty(
        &mut self,
        catalog: &[Arc<AppEntry>],
        priorities: &HashMap<String, i32>,
    ) -> Vec<RankedMatch> {
        if priorities.is_empty() {
            return catalog
                .iter()
                .map(|app| RankedMatch {
                    app: Arc::clone(app),
                    score: 0,
                    priority: 0,
                })
                .collect();
        }

        self.scratch.clear();
        for (idx, app) in catalog.iter().enumerate() {
            let prio = priorities.get(&app.id).copied().unwrap_or(0);
            self.scratch.push((prio, 0, idx));
        }
        self.scratch.sort_unstable_by(|a, b| {
            let app_a = &catalog[a.2];
            let app_b = &catalog[b.2];
            b.0.cmp(&a.0)
                .then_with(|| app_a.name_lower.cmp(&app_b.name_lower))
                .then_with(|| app_a.id.cmp(&app_b.id))
        });
        self.scratch
            .iter()
            .map(|&(priority, score, idx)| RankedMatch {
                app: Arc::clone(&catalog[idx]),
                score,
                priority,
            })
            .collect()
    }

    fn rank_slice_fuzzy(
        &mut self,
        trimmed: &str,
        catalog: &[Arc<AppEntry>],
        priorities: &HashMap<String, i32>,
    ) -> Vec<RankedMatch> {
        self.scratch.clear();
        let has_priorities = !priorities.is_empty();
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
                let prio = if has_priorities {
                    priorities.get(&app.id).copied().unwrap_or(0)
                } else {
                    0
                };
                self.scratch.push((prio, match_score, idx));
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
            .map(|&(priority, score, idx)| RankedMatch {
                app: Arc::clone(&catalog[idx]),
                score,
                priority,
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
        let results = ranker.rank_and_filter("ac", &catalog, &HashMap::new());

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].app.name, "Activity Monitor");
        assert_eq!(results[1].app.name, "Keychain Access");
        assert!(results[0].score > results[1].score);
    }

    #[test]
    fn shorter_prefix_match_wins_tie() {
        let catalog = vec![app("Safari Technology Preview"), app("Safari")];
        let mut ranker = FuzzyRanker::default();
        let results = ranker.rank_and_filter("saf", &catalog, &HashMap::new());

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
        let empty = HashMap::new();

        let zoom = ranker.rank_and_filter("Zoom", &catalog, &empty);
        assert_eq!(zoom.len(), 1);
        assert_eq!(zoom[0].app.name, "zoom.us");

        let vsc = ranker.rank_and_filter("Vsc", &catalog, &empty);
        assert_eq!(vsc.len(), 1);
        assert_eq!(vsc[0].app.name, "Visual Studio Code");

        let ac = ranker.rank_and_filter("AC", &catalog, &empty);
        assert_eq!(ac.len(), 3);
        assert_eq!(ac[0].app.name, "Activity Monitor");
        assert_eq!(ac[1].app.name, "Keychain Access");
        assert_eq!(ac[2].app.name, "Visual Studio Code");
    }

    #[test]
    fn accented_names_match_ascii_queries() {
        let catalog = vec![app("Café"), app("Calendar")];
        let mut ranker = FuzzyRanker::default();
        let results = ranker.rank_and_filter("cafe", &catalog, &HashMap::new());

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].app.name, "Café");
    }

    #[test]
    fn punctuation_is_matched_literally_not_as_fzf_operators() {
        let catalog = vec![app("foo !bar"), app("can't stop")];
        let mut ranker = FuzzyRanker::default();
        let empty = HashMap::new();

        let bang = ranker.rank_and_filter("foo !bar", &catalog, &empty);
        assert_eq!(bang.len(), 1);
        assert_eq!(bang[0].app.name, "foo !bar");

        let quote = ranker.rank_and_filter("can't", &catalog, &empty);
        assert_eq!(quote.len(), 1);
        assert_eq!(quote[0].app.name, "can't stop");
    }

    #[test]
    fn priority_boost_places_google_chrome_first_for_chr() {
        let chrome = app("Google Chrome");
        let crd = app("Chrome Remote Desktop");
        let uninstaller = app("Chrome Remote Desktop Host Uninstaller");
        let chirp = app("Chirp");
        let catalog = vec![
            Arc::clone(&crd),
            Arc::clone(&uninstaller),
            Arc::clone(&chrome),
            Arc::clone(&chirp),
        ];

        let mut ranker = FuzzyRanker::default();
        let empty = HashMap::new();
        let default_res = ranker.rank_and_filter("chr", &catalog, &empty);
        assert_eq!(default_res[0].app.name, "Chrome Remote Desktop");

        let mut priorities = HashMap::new();
        priorities.insert(chrome.id.clone(), 1);
        priorities.insert(uninstaller.id.clone(), -1);

        let boosted = ranker.rank_and_filter("chr", &catalog, &priorities);
        assert_eq!(boosted[0].app.name, "Google Chrome");
        assert_eq!(boosted[0].priority, 1);
        assert_eq!(boosted.last().unwrap().app.name, "Chrome Remote Desktop Host Uninstaller");
        assert_eq!(boosted.last().unwrap().priority, -1);
    }

    #[test]
    fn match_indices_and_utf16_ranges_highlight_matched_segments() {
        let mut ranker = FuzzyRanker::default();

        let chrome = app("Google Chrome");
        let idx = ranker.match_indices("chr", &chrome);
        assert_eq!(idx, vec![7, 8, 9]);
        assert_eq!(utf16_match_ranges(&chrome.name, &idx), vec![(7, 3)]);

        let chirp = app("Chirp");
        let idx = ranker.match_indices("chr", &chirp);
        assert_eq!(idx, vec![0, 1, 3]);
        assert_eq!(utf16_match_ranges(&chirp.name, &idx), vec![(0, 2), (3, 1)]);

        // Non-BMP emoji (2 UTF-16 code units) + accented character
        assert_eq!(utf16_match_ranges("🚀 Café", &[0, 2, 5]), vec![(0, 2), (3, 1), (6, 1)]);
        assert_eq!(utf16_match_ranges("🚀 Café", &[0, 1, 2]), vec![(0, 4)]);
    }
}
