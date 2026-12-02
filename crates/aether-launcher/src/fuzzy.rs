//! Case-insensitive subsequence fuzzy scoring.

/// Scores `candidate` against `query`; `None` when not every query char appears in order.
///
/// Favors exact/prefix matches, word-boundary hits and consecutive runs.
pub fn score_match(query: &str, candidate: &str) -> Option<i32> {
    let query: Vec<char> = query.trim().to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    if query.is_empty() {
        return Some(0);
    }
    let lower = candidate.to_lowercase();
    let cand: Vec<char> = lower.chars().collect();
    let q: String = query.iter().collect();

    let mut score = 0;
    if lower == q {
        score += 1000;
    } else if lower.starts_with(&q) {
        score += 500;
    } else if lower.contains(&q) {
        score += 200;
    }

    let mut qi = 0;
    let mut run = 0;
    let mut prev_match: Option<usize> = None;
    for (i, &c) in cand.iter().enumerate() {
        if qi == query.len() {
            break;
        }
        if c != query[qi] {
            continue;
        }
        let boundary = i == 0 || matches!(cand[i - 1], ' ' | '-' | '_' | '.' | '(');
        score += 10;
        if boundary {
            score += 30;
        }
        if prev_match == Some(i.wrapping_sub(1)) {
            run += 1;
            score += 15 * run;
        } else {
            run = 0;
            if let Some(p) = prev_match {
                score -= ((i - p - 1) as i32).min(10);
            }
        }
        prev_match = Some(i);
        qi += 1;
    }
    if qi < query.len() {
        return None;
    }
    Some(score - (cand.len() as i32 / 4))
}

#[cfg(test)]
mod tests {
    use super::score_match;

    #[test]
    fn empty_query_matches() {
        assert_eq!(score_match("", "anything"), Some(0));
    }

    #[test]
    fn rejects_missing_chars() {
        assert!(score_match("xyz", "Steam").is_none());
    }

    #[test]
    fn ranking_order() {
        let exact = score_match("steam", "Steam").unwrap();
        let prefix = score_match("ste", "Steam").unwrap();
        let scattered = score_match("ste", "Settings Tree Editor").unwrap();
        assert!(exact > prefix);
        assert!(prefix > scattered);
    }

    #[test]
    fn word_boundary_beats_mid_word() {
        let boundary = score_match("vc", "Visual Code").unwrap();
        let middle = score_match("vc", "avocado").unwrap();
        assert!(boundary > middle);
    }

    #[test]
    fn case_insensitive() {
        assert_eq!(score_match("FIRE", "firefox"), score_match("fire", "Firefox"));
    }
}
