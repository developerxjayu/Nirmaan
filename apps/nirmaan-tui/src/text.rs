use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Model and tool output must not be able to drive the terminal or reorder text.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub fn width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// Word wrap to display columns, keeping indentation.
pub fn wrap(text: &str, max: usize) -> Vec<String> {
    let max = max.max(1);
    let mut lines = Vec::new();
    for source in clean(text).split('\n') {
        let mut line = String::new();
        let mut used = 0;
        for word in source.split_inclusive(' ') {
            let size = width(word.trim_end());
            if used + size > max && !line.trim().is_empty() {
                lines.push(line.trim_end().to_string());
                line.clear();
                used = 0;
            }
            for c in word.chars() {
                let w = c.width().unwrap_or(0);
                if used + w > max {
                    if c == ' ' {
                        continue;
                    }
                    lines.push(std::mem::take(&mut line));
                    used = 0;
                }
                line.push(c);
                used += w;
            }
        }
        lines.push(line.trim_end().to_string());
    }
    lines
}

/// One line, ending in an ellipsis if it had to be cut.
pub fn fit(text: &str, max: usize) -> String {
    let text = clean(text).replace('\n', " ");
    if width(&text) <= max {
        return text;
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// A highlight that sweeps left to right.
pub fn shimmer(text: &str, tick: u64, moving: bool) -> Vec<Span<'static>> {
    if !moving {
        return vec![Span::styled(text.to_string(), Style::new().fg(Color::Cyan))];
    }
    let length = text.chars().count() as i64;
    let centre = (tick as i64 * 2) % (length + 16) - 8;
    text.chars()
        .enumerate()
        .map(|(i, c)| {
            let style = match (i as i64 - centre).abs() {
                0..=2 => Style::new().fg(Color::White).add_modifier(Modifier::BOLD),
                3..=5 => Style::new().fg(Color::Gray),
                _ => Style::new().fg(Color::DarkGray),
            };
            Span::styled(c.to_string(), style)
        })
        .collect()
}
