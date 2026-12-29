//! Lightweight word/punctuation-level LCS diff for English practice before/after comparison.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "text", rename_all = "lowercase")]
pub enum DiffSpan {
    Equal(String),
    Delete(String),
    Insert(String),
}

/// Tokenize text preserving whitespace and punctuation as separate tokens so output reconstructs verbatim.
fn tokenize(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut chars = s.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        let cls = if ch.is_whitespace() {
            0
        } else if ch.is_alphanumeric() || ch == '\'' || ch == '-' {
            1
        } else {
            2
        };
        let mut end = start + ch.len_utf8();
        if cls != 2 {
            while let Some(&(idx, next)) = chars.peek() {
                let ncls = if next.is_whitespace() {
                    0
                } else if next.is_alphanumeric() || next == '\'' || next == '-' {
                    1
                } else {
                    2
                };
                if ncls == cls {
                    chars.next();
                    end = idx + next.len_utf8();
                } else {
                    break;
                }
            }
        }
        out.push(&s[start..end]);
    }
    out
}

pub fn word_diff(before: &str, after: &str) -> Vec<DiffSpan> {
    let a = tokenize(before);
    let b = tokenize(after);
    let n = a.len();
    let m = b.len();

    // Trim common prefix/suffix to keep LCS table tiny.
    let mut pref = 0;
    while pref < n && pref < m && a[pref] == b[pref] {
        pref += 1;
    }
    let mut suf = 0;
    while suf < (n - pref) && suf < (m - pref) && a[n - 1 - suf] == b[m - 1 - suf] {
        suf += 1;
    }

    let am = &a[pref..n - suf];
    let bm = &b[pref..m - suf];
    let an = am.len();
    let bn = bm.len();

    let mut raw: Vec<DiffSpan> = Vec::new();
    if pref > 0 {
        raw.push(DiffSpan::Equal(a[..pref].concat()));
    }

    if an == 0 && bn > 0 {
        raw.push(DiffSpan::Insert(bm.concat()));
    } else if bn == 0 && an > 0 {
        raw.push(DiffSpan::Delete(am.concat()));
    } else if an > 0 && bn > 0 {
        if an * bn > 160_000 {
            // Very long text fallback
            raw.push(DiffSpan::Delete(am.concat()));
            raw.push(DiffSpan::Insert(bm.concat()));
        } else {
            let cols = bn + 1;
            let mut dp = vec![0u32; (an + 1) * cols];
            for i in (0..an).rev() {
                for j in (0..bn).rev() {
                    dp[i * cols + j] = if am[i] == bm[j] {
                        dp[(i + 1) * cols + j + 1] + 1
                    } else {
                        dp[(i + 1) * cols + j].max(dp[i * cols + j + 1])
                    };
                }
            }
            let (mut i, mut j) = (0, 0);
            while i < an && j < bn {
                if am[i] == bm[j] {
                    push_span(&mut raw, DiffSpan::Equal(am[i].to_string()));
                    i += 1;
                    j += 1;
                } else if dp[(i + 1) * cols + j] >= dp[i * cols + j + 1] {
                    push_span(&mut raw, DiffSpan::Delete(am[i].to_string()));
                    i += 1;
                } else {
                    push_span(&mut raw, DiffSpan::Insert(bm[j].to_string()));
                    j += 1;
                }
            }
            while i < an {
                push_span(&mut raw, DiffSpan::Delete(am[i].to_string()));
                i += 1;
            }
            while j < bn {
                push_span(&mut raw, DiffSpan::Insert(bm[j].to_string()));
                j += 1;
            }
        }
    }

    if suf > 0 {
        push_span(&mut raw, DiffSpan::Equal(a[n - suf..].concat()));
    }
    raw
}

fn push_span(out: &mut Vec<DiffSpan>, next: DiffSpan) {
    match (out.last_mut(), &next) {
        (Some(DiffSpan::Equal(a)), DiffSpan::Equal(b)) => a.push_str(b),
        (Some(DiffSpan::Delete(a)), DiffSpan::Delete(b)) => a.push_str(b),
        (Some(DiffSpan::Insert(a)), DiffSpan::Insert(b)) => a.push_str(b),
        _ => out.push(next),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_diff_highlights_phrase_replacement() {
        let spans = word_diff(
            "This change made the idle memory usage drop down very much.",
            "This change significantly reduced idle memory usage.",
        );
        let before_rebuilt: String = spans
            .iter()
            .filter_map(|s| match s {
                DiffSpan::Equal(t) | DiffSpan::Delete(t) => Some(t.as_str()),
                DiffSpan::Insert(_) => None,
            })
            .collect();
        let after_rebuilt: String = spans
            .iter()
            .filter_map(|s| match s {
                DiffSpan::Equal(t) | DiffSpan::Insert(t) => Some(t.as_str()),
                DiffSpan::Delete(_) => None,
            })
            .collect();
        assert_eq!(
            before_rebuilt,
            "This change made the idle memory usage drop down very much."
        );
        assert_eq!(
            after_rebuilt,
            "This change significantly reduced idle memory usage."
        );
        assert!(spans.iter().any(|s| matches!(s, DiffSpan::Insert(t) if t.contains("significantly"))));
        assert!(spans.iter().any(|s| matches!(s, DiffSpan::Delete(t) if t.contains("made"))));
    }
}
