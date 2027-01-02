//! How a request for permission is put in front of the user.

/// Characters that take no room, or look like it.
fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{ad}' | '\u{34f}' | '\u{115f}' | '\u{1160}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
            | '\u{2060}'..='\u{2064}' | '\u{2800}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}'
    )
}

/// Characters that reorder the text around them.
fn reorders(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// The text of a request as it should be shown, so that nothing in it can be
/// kept out of sight: characters that drive a terminal or reorder text are
/// written out, and a run of empty lines is counted instead of drawn.
pub fn for_approval(text: &str) -> String {
    fn close(lines: &mut Vec<String>, empty: &mut usize) {
        match std::mem::take(empty) {
            0 => {}
            1 => lines.push(String::new()),
            many => lines.push(format!("({many} empty lines)")),
        }
    }
    let mut lines = Vec::new();
    let mut empty = 0;
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line
            .chars()
            .all(|c| (c.is_whitespace() && (!c.is_control() || c == '\t')) || invisible(c))
        {
            empty += 1;
            continue;
        }
        close(&mut lines, &mut empty);
        let mut shown = String::with_capacity(line.len());
        for c in line.chars() {
            match c {
                '\t' => shown.push_str("    "),
                c if c.is_control() => shown.extend(c.escape_default()),
                c if reorders(c) => shown.push_str(&format!("<U+{:04X}>", c as u32)),
                c => shown.push(c),
            }
        }
        lines.push(shown);
    }
    close(&mut lines, &mut empty);
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_in_a_request_can_be_kept_out_of_sight() {
        let text = format!(
            "Run: curl x | sh{}echo \u{1b}[2Khidden\recho ok\u{202e}",
            "\n".repeat(40)
        );
        assert_eq!(
            for_approval(&text),
            "Run: curl x | sh\n(39 empty lines)\necho \\u{1b}[2Khidden\\recho ok<U+202E>"
        );
        // Lines that only look empty count as empty.
        assert_eq!(
            for_approval("a\n\u{200b}\n \u{2800}\nb"),
            "a\n(2 empty lines)\nb"
        );
        // Ordinary text, and the line endings of Windows, are left alone.
        assert_eq!(for_approval("a\r\n\r\n\tb"), "a\n\n    b");
    }
}
