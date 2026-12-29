//! Shared OCR line-joining & reflow helpers used by both Host (`ocr.rs`) and `OcrApp` (`ocr_ui.rs`).

fn is_cjk(ch: char) -> bool {
    matches!(
        ch,
        '\u{3000}'..='\u{303F}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FF00}'..='\u{FFEF}'
    )
}

fn is_line_break_hyphen(ch: char, prev: Option<char>) -> bool {
    match ch {
        '-' | '\u{2010}' | '\u{2011}' | '\u{00AD}' => true,
        // Windows.Media.Ocr frequently renders thin PDF hyphens as '•' at end of line (e.g. "pre•\ndicts").
        '•' => prev.map(|p| p.is_ascii_alphabetic()).unwrap_or(false),
        _ => false,
    }
}

pub fn join_ocr_lines(lines: &[String], merge_lines: bool) -> String {
    if !merge_lines {
        return lines.join("\n");
    }
    let mut out = String::new();
    for line in lines {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if out.is_empty() {
            out.push_str(t);
            continue;
        }
        let mut rev = out.chars().rev();
        let last = rev.next().unwrap_or(' ');
        let prev = rev.next();
        let first = t.chars().next().unwrap_or(' ');
        if is_cjk(last) && is_cjk(first) {
            out.push_str(t);
        } else if is_line_break_hyphen(last, prev) && first.is_ascii_lowercase() {
            out.pop();
            out.push_str(t);
        } else {
            out.push(' ');
            out.push_str(t);
        }
    }
    out
}

pub fn merge_ocr_lines(raw: &str) -> String {
    let lines: Vec<String> = raw.lines().map(str::to_string).collect();
    join_ocr_lines(&lines, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_cjk_hyphens_and_pdf_bullet_hyphens() {
        let cjk = vec!["这是第一".to_string(), "行测试文字".to_string()];
        assert_eq!(join_ocr_lines(&cjk, false), "这是第一\n行测试文字");
        assert_eq!(join_ocr_lines(&cjk, true), "这是第一行测试文字");

        let en = vec![
            "This change empir-".to_string(),
            "ically reduces".to_string(),
            "overhead.".to_string(),
        ];
        assert_eq!(join_ocr_lines(&en, true), "This change empirically reduces overhead.");

        let pdf = vec![
            "which pre•".to_string(),
            "dicts deploy•".to_string(),
            "ment and base•".to_string(),
            "lines.".to_string(),
        ];
        assert_eq!(
            join_ocr_lines(&pdf, true),
            "which predicts deployment and baselines."
        );

        assert_eq!(
            merge_ocr_lines("• first item\n• second item"),
            "• first item • second item"
        );
    }
}
