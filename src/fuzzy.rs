use std::cmp::Reverse;

// Per-hit weights ordered by priority; the length penalty (1 per char) is the weakest term.
const WORD_START: i64 = 1000;
const CONSECUTIVE: i64 = 500;
const FILE_NAME: i64 = 200;
// Per query char, for a whole-query contiguous run (m >= n is guaranteed once dp matched).
const CONTIGUOUS: i64 = WORD_START + FILE_NAME;

fn lower(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    c.to_lowercase().next().unwrap_or(c)
}

/// Sublime-style fuzzy match. Returns (score, matched char indices in `candidate`),
/// or None if `query` is not a case-insensitive subsequence of `candidate`.
pub fn score(query: &str, candidate: &str) -> Option<(i64, Vec<usize>)> {
    let q: Vec<char> = query.chars().map(lower).collect();
    if q.is_empty() {
        return Some((0, vec![]));
    }
    // Cheap rejection before building the tables: most candidates are not a subsequence.
    let mut want = q.iter().peekable();
    for ch in candidate.chars() {
        if want.peek().is_some_and(|&&w| lower(ch) == w) {
            want.next();
        }
    }
    if want.peek().is_some() {
        return None;
    }
    // Lowercased chars and per-char bonus in one pass.
    let mut lc: Vec<char> = Vec::with_capacity(candidate.len());
    let mut bonus: Vec<i64> = Vec::with_capacity(candidate.len());
    let mut name_start = 0;
    let mut prev: Option<char> = None;
    for (j, ch) in candidate.chars().enumerate() {
        let word = prev.is_none_or(|p| {
            matches!(p, '/' | '\\' | '_' | '-' | '.' | ' ')
                || (p.is_lowercase() && ch.is_uppercase())
        });
        bonus.push(if word { WORD_START } else { 0 });
        lc.push(lower(ch));
        if ch == '/' || ch == '\\' {
            name_start = j + 1;
        }
        prev = Some(ch);
    }
    for b in &mut bonus[name_start..] {
        *b += FILE_NAME;
    }
    let (n, m) = (q.len(), lc.len());

    // dp[i*m + j]: best score with q[i] matched at char j (NONE: impossible);
    // from[i*m + j]: where q[i-1] matched.
    const NONE: i64 = i64::MIN;
    let mut dp = vec![NONE; n * m];
    let mut from = vec![0usize; if n > 1 { n * m } else { 0 }];
    for (j, &ch) in lc.iter().enumerate() {
        if ch == q[0] {
            dp[j] = bonus[j];
        }
    }
    for i in 1..n {
        let (done, rest) = dp.split_at_mut(i * m);
        let (prev, cur) = (&done[(i - 1) * m..], &mut rest[..m]);
        let mut best: Option<(i64, usize)> = None; // best prev[k] for k <= j-2
        for j in 1..m {
            if j >= 2 && prev[j - 2] != NONE && !matches!(best, Some((b, _)) if b >= prev[j - 2]) {
                best = Some((prev[j - 2], j - 2));
            }
            if lc[j] != q[i] {
                continue;
            }
            let consec = (prev[j - 1] != NONE).then(|| (prev[j - 1] + CONSECUTIVE, j - 1));
            let pick = match (consec, best) {
                (Some(a), Some(b)) => Some(if a.0 >= b.0 { a } else { b }),
                (a, b) => a.or(b),
            };
            if let Some((v, k)) = pick {
                cur[j] = v + bonus[j];
                from[i * m + j] = k;
            }
        }
    }

    let last = &dp[(n - 1) * m..];
    let (mut j, total) = (0..m)
        .filter(|&j| last[j] != NONE)
        .map(|j| (j, last[j]))
        .max_by_key(|&(j, v)| (v, Reverse(j)))?;

    // A contiguous occurrence of the whole query starting at a word start outranks any
    // scattered alignment: the bonus exceeds the most a scatter can gain per char.
    // Mid-word runs get no bonus, so acronyms (fb -> foo_bar) still beat surfboard.
    let run = (0..=m - n)
        .filter(|&s| bonus[s] >= WORD_START && lc[s..s + n] == q[..])
        .map(|s| {
            let v = bonus[s..s + n].iter().sum::<i64>() + (n as i64 - 1) * CONSECUTIVE;
            (s, v + CONTIGUOUS * n as i64)
        })
        .max_by_key(|&(s, v)| (v, Reverse(s)));
    if let Some((s, v)) = run
        && v > total
    {
        return Some((v - m as i64, (s..s + n).collect()));
    }

    let mut idx = vec![j];
    for i in (1..n).rev() {
        j = from[i * m + j];
        idx.push(j);
    }
    idx.reverse();
    Some((total - m as i64, idx))
}

/// Matches of `query` in `items` as (item index, score, matched indices), best first;
/// ties go to the shorter item, then the original order.
pub fn filter(query: &str, items: &[String]) -> Vec<(usize, i64, Vec<usize>)> {
    let scan = |from: usize, part: &[String]| -> Vec<_> {
        part.iter()
            .enumerate()
            .filter_map(|(i, s)| score(query, s).map(|(sc, idx)| (from + i, sc, idx)))
            .collect()
    };
    // Big lists (a project's files) are scored on every core: one-letter queries match nearly
    // everything and took ~25 ms on 50k paths on one thread.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut out: Vec<_> = if items.len() < 4096 || threads < 2 {
        scan(0, items)
    } else {
        let size = items.len().div_ceil(threads);
        std::thread::scope(|s| {
            let parts: Vec<_> = items
                .chunks(size)
                .enumerate()
                .map(|(k, part)| s.spawn(move || scan(k * size, part)))
                .collect();
            parts
                .into_iter()
                .flat_map(|h| h.join().expect("fuzzy scorer panicked"))
                .collect()
        })
    };
    // Cached: counting chars per comparison dominated large lists. The index keeps ties stable.
    out.sort_by_cached_key(|&(i, sc, _)| (Reverse(sc), items[i].chars().count(), i));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn test_filter_big_list_matches_single_pass() {
        let items: Vec<String> = (0..10_000)
            .map(|i| format!("src/dir{}/file_{i}.rs", i % 37))
            .collect();
        let got = filter("f1r", &items);
        let mut want: Vec<_> = items
            .iter()
            .enumerate()
            .filter_map(|(i, s)| score("f1r", s).map(|(sc, idx)| (i, sc, idx)))
            .collect();
        want.sort_by_key(|&(i, sc, _)| (Reverse(sc), items[i].chars().count(), i));
        assert!(!want.is_empty());
        assert_eq!(got, want);
    }

    #[test]
    fn test_score_non_subsequence_is_none() {
        assert!(score("xyz", "main.rs").is_none());
        assert!(score("nm", "main.rs").is_none());
    }

    #[test]
    fn test_score_case_insensitive() {
        assert_eq!(score("MAIN", "main.rs").unwrap().1, vec![0, 1, 2, 3]);
        assert_eq!(score("mr", "Main.RS").unwrap().1, vec![0, 5]);
    }

    #[test]
    fn test_score_empty_query() {
        assert_eq!(score("", "anything"), Some((0, vec![])));
        assert_eq!(score("", ""), Some((0, vec![])));
    }

    #[test]
    fn test_score_indices_are_char_indices() {
        let c = "caf\u{e9}_main.rs";
        assert_eq!(score("main", c).unwrap().1, vec![5, 6, 7, 8]);
        assert_eq!(score("\u{c9}m", c).unwrap().1, vec![3, 5]);
    }

    #[test]
    fn test_score_prefers_word_start_over_leftmost() {
        // leftmost greedy would take the mid-word 'b' at index 2
        assert_eq!(score("fb", "fab_bar").unwrap().1, vec![0, 4]);
    }

    #[test]
    fn test_score_word_start_beats_mid_word() {
        let a = score("fb", "foo_bar.rs").unwrap().0;
        let b = score("fb", "fabric.rs").unwrap().0;
        assert!(a > b, "{a} vs {b}");
    }

    #[test]
    fn test_score_camel_case_is_word_start() {
        assert_eq!(score("fb", "fooBar").unwrap().1, vec![0, 3]);
        let a = score("fb", "fooBar").unwrap().0;
        let b = score("fb", "foobar").unwrap().0;
        assert!(a > b, "{a} vs {b}");
    }

    #[test]
    fn test_score_consecutive_beats_scattered() {
        let a = score("abc", "xabcxx").unwrap().0;
        let b = score("abc", "xaxbxc").unwrap().0;
        assert!(a > b, "{a} vs {b}");
    }

    #[test]
    fn test_score_word_start_beats_consecutive() {
        // "ab": word starts a_b vs consecutive mid-word ab, same length
        let a = score("ab", "xa_bx").unwrap().0;
        let b = score("ab", "xxabx").unwrap().0;
        assert!(a > b, "{a} vs {b}");
    }

    #[test]
    fn test_score_word_start_run_beats_scatter_and_mid_word() {
        let w = score("ab", "x_abx").unwrap().0;
        let a = score("ab", "xa_bx").unwrap().0;
        let b = score("ab", "xxabx").unwrap().0;
        assert!(w > a && w > b, "{w} vs {a}, {b}");
    }

    #[test]
    fn test_score_acronym_beats_mid_word_run() {
        assert_eq!(order("fb", &["surfboard", "foo_bar"])[0], "foo_bar");
    }

    fn order(query: &str, items: &[&str]) -> Vec<String> {
        let items = s(items);
        filter(query, &items)
            .into_iter()
            .map(|m| items[m.0].clone())
            .collect()
    }

    #[test]
    fn test_score_exact_word_beats_scattered_word_starts() {
        let r = order(
            "bounds",
            &[
                "fn test_window_opened_from_bounds_observer_uses_new_bounds",
                "fn test_scale_factor_change_preserves_bounds_and_survives_resize",
                "fn bounds",
                "fn snap_bounds",
                "struct TooltipBounds",
            ],
        );
        assert_eq!(r[0], "fn bounds", "{r:?}");
        let pos = |x: &str| r.iter().position(|y| y == x).unwrap();
        assert!(
            pos("fn snap_bounds")
                < pos("fn test_window_opened_from_bounds_observer_uses_new_bounds"),
            "{r:?}"
        );
        assert!(
            pos("fn snap_bounds")
                < pos("fn test_scale_factor_change_preserves_bounds_and_survives_resize"),
            "{r:?}"
        );
        let idx = score(
            "bounds",
            "fn test_window_opened_from_bounds_observer_uses_new_bounds",
        )
        .unwrap()
        .1;
        assert!(idx.windows(2).all(|w| w[1] == w[0] + 1), "{idx:?}");

        let r = order(
            "draw",
            &[
                "fn file_drag_is_promoted_once_and_restored_in_source_window",
                "fn draw",
            ],
        );
        assert_eq!(r[0], "fn draw", "{r:?}");
    }

    #[test]
    fn test_score_file_name_beats_directory() {
        let a = score("main", "src/main.rs").unwrap().0;
        let b = score("main", "main_dir/x.rs").unwrap().0;
        assert!(a > b, "{a} vs {b}");
        let a = score("main", "src\\main.rs").unwrap().0;
        assert!(a > b, "{a} vs {b}");
        assert_eq!(score("main", "main/main.rs").unwrap().1, vec![5, 6, 7, 8]);
    }

    #[test]
    fn test_score_shorter_candidate_wins() {
        let a = score("main", "main.rs").unwrap().0;
        let b = score("main", "main.rsxx").unwrap().0;
        assert!(a > b, "{a} vs {b}");
    }

    #[test]
    fn test_score_filter_orders_best_first() {
        let items = s(&["fabric.rs", "zzz", "foo_bar.rs"]);
        let r = filter("fb", &items);
        let idx: Vec<usize> = r.iter().map(|m| m.0).collect();
        assert_eq!(idx, vec![2, 0]);
        assert_eq!(r[0].2, vec![0, 4]);
    }

    #[test]
    fn test_score_filter_ties_shorter_then_original_order() {
        let items = s(&["bbbb", "aa", "cc", "d"]);
        let idx: Vec<usize> = filter("", &items).iter().map(|m| m.0).collect();
        assert_eq!(idx, vec![3, 1, 2, 0]);
    }
}
