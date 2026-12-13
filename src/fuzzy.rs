use std::cmp::Reverse;

// Per-hit weights ordered by priority; the length penalty (1 per char) is the weakest term.
const WORD_START: i64 = 1000;
const CONSECUTIVE: i64 = 500;
const FILE_NAME: i64 = 200;
// Per query char, for a whole-query contiguous run (m >= n is guaranteed once dp matched).
const CONTIGUOUS: i64 = WORD_START + FILE_NAME;

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Sublime-style fuzzy match. Returns (score, matched char indices in `candidate`),
/// or None if `query` is not a case-insensitive subsequence of `candidate`.
pub fn score(query: &str, candidate: &str) -> Option<(i64, Vec<usize>)> {
    let q: Vec<char> = query.chars().map(lower).collect();
    if q.is_empty() {
        return Some((0, vec![]));
    }
    let c: Vec<char> = candidate.chars().collect();
    let (n, m) = (q.len(), c.len());
    let name_start = c
        .iter()
        .rposition(|&ch| ch == '/' || ch == '\\')
        .map_or(0, |p| p + 1);
    let bonus: Vec<i64> = (0..m)
        .map(|j| {
            let word = j == 0
                || "/\\_-. ".contains(c[j - 1])
                || (c[j - 1].is_lowercase() && c[j].is_uppercase());
            (if word { WORD_START } else { 0 }) + (if j >= name_start { FILE_NAME } else { 0 })
        })
        .collect();

    // dp[i][j]: best score with q[i] matched at c[j]; from[i][j]: where q[i-1] matched.
    let mut dp = vec![vec![None::<i64>; m]; n];
    let mut from = vec![vec![0usize; m]; n];
    for (j, &ch) in c.iter().enumerate() {
        if lower(ch) == q[0] {
            dp[0][j] = Some(bonus[j]);
        }
    }
    for i in 1..n {
        let mut best: Option<(i64, usize)> = None; // best dp[i-1][k] for k <= j-2
        for j in 1..m {
            if j >= 2
                && let Some(v) = dp[i - 1][j - 2]
                && !matches!(best, Some((b, _)) if b >= v)
            {
                best = Some((v, j - 2));
            }
            if lower(c[j]) != q[i] {
                continue;
            }
            let consec = dp[i - 1][j - 1].map(|v| (v + CONSECUTIVE, j - 1));
            let pick = match (consec, best) {
                (Some(a), Some(b)) => Some(if a.0 >= b.0 { a } else { b }),
                (a, b) => a.or(b),
            };
            if let Some((v, k)) = pick {
                dp[i][j] = Some(v + bonus[j]);
                from[i][j] = k;
            }
        }
    }

    let (mut j, total) = (0..m)
        .filter_map(|j| dp[n - 1][j].map(|v| (j, v)))
        .max_by_key(|&(j, v)| (v, Reverse(j)))?;

    // A contiguous occurrence of the whole query starting at a word start outranks any
    // scattered alignment: the bonus exceeds the most a scatter can gain per char.
    // Mid-word runs get no bonus, so acronyms (fb -> foo_bar) still beat surfboard.
    let run = (0..=m - n)
        .filter(|&s| bonus[s] >= WORD_START && (0..n).all(|k| lower(c[s + k]) == q[k]))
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
        j = from[i][j];
        idx.push(j);
    }
    idx.reverse();
    Some((total - m as i64, idx))
}

/// Matches of `query` in `items` as (item index, score, matched indices), best first;
/// ties go to the shorter item, then the original order.
pub fn filter(query: &str, items: &[String]) -> Vec<(usize, i64, Vec<usize>)> {
    let mut out: Vec<_> = items
        .iter()
        .enumerate()
        .filter_map(|(i, s)| score(query, s).map(|(sc, idx)| (i, sc, idx)))
        .collect();
    out.sort_by_key(|&(i, sc, _)| (Reverse(sc), items[i].chars().count()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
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
