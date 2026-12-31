//! Finding the text an edit means when it is not byte for byte, without ever
//! guessing.
//!
//! Models often copy text with the wrong indentation, trailing spaces or
//! straight quotes where the file has typographic ones. Each difference has its
//! own step here, tried from strict to loose, and every step still needs all
//! lines to agree. There is deliberately no "similar enough" step: an edit that
//! lands in the wrong place costs far more than one that is sent again.

use std::collections::BTreeMap;
use std::ops::Range;

use similar::{capture_diff_slices, Algorithm, DiffTag, TextDiff};

/// How text was found when it was not an exact copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Loose {
    /// Typographic quotes, dashes or spaces, or other line endings.
    Characters,
    /// Trailing spaces.
    Spacing,
    /// Indentation.
    Indentation,
}

impl Loose {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Characters => "quotes, dashes or line endings",
            Self::Spacing => "trailing spaces",
            Self::Indentation => "indentation",
        }
    }
}

#[derive(Debug)]
pub(crate) struct Replaced {
    pub content: String,
    pub count: usize,
    pub loose: Option<Loose>,
    /// The new text's lines in `content`, counted from zero.
    pub lines: Range<usize>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Miss {
    NotFound,
    /// Line numbers, counted from one.
    Ambiguous(Vec<usize>),
    /// Only loose matches, several of them, with `replace_all`.
    LooseEverywhere,
    /// Found only when indentation is ignored, and the new text's indentation
    /// cannot be carried over without guessing.
    Indentation,
}

/// One character for another, so positions in characters stay the same.
fn plain(c: char) -> char {
    match c {
        '\u{2018}'..='\u{201B}' => '\'',
        '\u{201C}'..='\u{201F}' => '"',
        '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
        '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
        other => other,
    }
}

pub(crate) fn plain_text(text: &str) -> String {
    text.chars().map(plain).collect()
}

fn key(line: &str, level: Loose) -> String {
    match level {
        Loose::Indentation => plain_text(line.trim()),
        _ => plain_text(line.trim_end()),
    }
}

pub(crate) fn indent_of(line: &str) -> &str {
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// The starts of every run of `wanted` in `lines` at or after `from`.
pub(crate) fn windows(lines: &[&str], wanted: &[&str], from: usize, level: Loose) -> Vec<usize> {
    if wanted.is_empty() || wanted.len() > lines.len() || wanted.iter().all(|l| l.trim().is_empty())
    {
        return Vec::new();
    }
    let keys: Vec<String> = wanted.iter().map(|l| key(l, level)).collect();
    let have: Vec<String> = lines.iter().map(|l| key(l, level)).collect();
    let mut found = Vec::new();
    let mut at = from;
    while at + keys.len() <= have.len() {
        if have[at..at + keys.len()] == keys[..] {
            found.push(at);
            // Overlapping runs cannot both be replaced.
            at += keys.len();
        } else {
            at += 1;
        }
    }
    found
}

/// How one block's indentation became the file's.
struct Shift(BTreeMap<String, String>);

impl Shift {
    /// Learn it from lines that are otherwise equal. `None` if the same
    /// indentation would have to become two different things.
    fn learn(written: &[&str], actual: &[&str]) -> Option<Self> {
        let mut map = BTreeMap::new();
        for (mine, theirs) in written.iter().zip(actual) {
            if mine.trim().is_empty() {
                continue;
            }
            let to = indent_of(theirs).to_string();
            if *map
                .entry(indent_of(mine).to_string())
                .or_insert_with(|| to.clone())
                != to
            {
                return None;
            }
        }
        (!map.is_empty()).then_some(Self(map))
    }

    fn apply(&self, indent: &str) -> Option<String> {
        if let Some(known) = self.0.get(indent) {
            return Some(known.clone());
        }
        // Every line moved by the same amount.
        let mut added = self.0.iter().map(|(mine, theirs)| {
            theirs
                .strip_suffix(mine.as_str())
                .filter(|_| theirs.len() >= mine.len())
        });
        if let Some(Some(prefix)) = added.next() {
            if added.all(|a| a == Some(prefix)) {
                return Some(format!("{prefix}{indent}"));
            }
        }
        let mut removed = self
            .0
            .iter()
            .map(|(mine, theirs)| mine.strip_suffix(theirs.as_str()));
        if let Some(Some(prefix)) = removed.next() {
            if !prefix.is_empty() && removed.all(|r| r == Some(prefix)) {
                if let Some(rest) = indent.strip_prefix(prefix) {
                    return Some(rest.to_string());
                }
            }
        }
        // Deeper than anything seen: extend the nearest level.
        let (mine, theirs) = self
            .0
            .iter()
            .filter(|(mine, _)| indent.starts_with(mine.as_str()))
            .max_by_key(|(mine, _)| mine.len())?;
        let rest = &indent[mine.len()..];
        let file_tabs = self.0.values().any(|v| v.contains('\t'));
        let spaces = rest.bytes().all(|b| b == b' ');
        let tabs = rest.bytes().all(|b| b == b'\t');
        if file_tabs && spaces {
            let unit = self.0.iter().find_map(|(mine, theirs)| {
                let pure = !theirs.is_empty()
                    && theirs.bytes().all(|b| b == b'\t')
                    && mine.bytes().all(|b| b == b' ')
                    && mine.len() % theirs.len() == 0;
                pure.then(|| mine.len() / theirs.len()).filter(|n| *n > 0)
            })?;
            return rest
                .len()
                .is_multiple_of(unit)
                .then(|| format!("{theirs}{}", "\t".repeat(rest.len() / unit)));
        }
        if !file_tabs && tabs {
            let unit = self.0.iter().find_map(|(mine, theirs)| {
                let pure = !mine.is_empty()
                    && mine.bytes().all(|b| b == b'\t')
                    && theirs.bytes().all(|b| b == b' ')
                    && theirs.len() % mine.len() == 0;
                pure.then(|| theirs.len() / mine.len()).filter(|n| *n > 0)
            })?;
            return Some(format!("{theirs}{}", " ".repeat(unit * rest.len())));
        }
        (spaces || tabs).then(|| format!("{theirs}{rest}"))
    }
}

/// `new`, keeping the file's own typographic characters wherever the text
/// around them did not change.
fn keep_characters(actual: &str, new: &str) -> String {
    let plain = plain_text(actual);
    if plain == actual {
        return new.to_string();
    }
    let real: Vec<char> = actual.chars().collect();
    let wanted: Vec<char> = new.chars().collect();
    let mut out = String::with_capacity(new.len());
    for op in TextDiff::from_chars(plain.as_str(), new).ops() {
        match op.tag() {
            DiffTag::Equal => out.extend(&real[op.old_range()]),
            _ => out.extend(&wanted[op.new_range()]),
        }
    }
    out
}

/// The lines that replace `actual`, the file's lines that matched `old`.
/// Lines the edit leaves alone keep the file's own bytes.
pub(crate) fn rewrite(
    actual: &[&str],
    old: &[&str],
    new: &[&str],
    level: Loose,
) -> Option<Vec<String>> {
    let new: Vec<String> = if level == Loose::Indentation {
        let shift = Shift::learn(old, actual)?;
        new.iter()
            .map(|line| {
                if line.trim().is_empty() {
                    return Some((*line).to_string());
                }
                let indent = indent_of(line);
                Some(format!("{}{}", shift.apply(indent)?, &line[indent.len()..]))
            })
            .collect::<Option<_>>()?
    } else {
        new.iter().map(|l| (*l).to_string()).collect()
    };
    let theirs: Vec<String> = actual.iter().map(|l| plain_text(l.trim_end())).collect();
    let ours: Vec<String> = new.iter().map(|l| plain_text(l.trim_end())).collect();
    let mut out = Vec::with_capacity(new.len());
    for op in capture_diff_slices(Algorithm::Myers, &theirs, &ours) {
        let (tag, was, now) = op.as_tag_tuple();
        match tag {
            DiffTag::Equal => out.extend(actual[was].iter().map(|l| (*l).to_string())),
            // A changed line may still hold typographic characters to keep.
            DiffTag::Replace if was.len() == now.len() => {
                out.extend(
                    was.zip(now)
                        .map(|(a, b)| keep_characters(actual[a], &new[b])),
                );
            }
            _ => out.extend(new[now].iter().cloned()),
        }
    }
    Some(out)
}

/// The line number, from zero, of byte `at`.
fn line_of(content: &str, at: usize) -> usize {
    content.as_bytes()[..at]
        .iter()
        .filter(|b| **b == b'\n')
        .count()
}

struct Line<'a> {
    start: usize,
    /// Without the line ending.
    text: &'a str,
    /// Including it.
    end: usize,
}

fn lines_of(content: &str) -> Vec<Line<'_>> {
    let mut at = 0;
    content
        .split_inclusive('\n')
        .map(|full| {
            let start = at;
            at += full.len();
            let text = full.strip_suffix('\n').unwrap_or(full);
            Line {
                start,
                text: text.strip_suffix('\r').unwrap_or(text),
                end: at,
            }
        })
        .collect()
}

/// The ending most lines of `content` use.
pub(crate) fn ending_of(content: &str) -> &'static str {
    let crlf = content.matches("\r\n").count();
    if crlf * 2 > content.matches('\n').count() {
        "\r\n"
    } else {
        "\n"
    }
}

fn with_ending(text: &str, ending: &str) -> String {
    if ending == "\n" || text.contains("\r\n") {
        text.to_string()
    } else {
        text.replace('\n', ending)
    }
}

/// Replace each span, in order, and report where the first one ended up.
fn splice(content: &str, spans: &[(Range<usize>, String)], loose: Option<Loose>) -> Replaced {
    let mut out = String::with_capacity(content.len());
    let mut last = 0;
    let mut first = 0..0;
    for (index, (span, with)) in spans.iter().enumerate() {
        out.push_str(&content[last..span.start]);
        if index == 0 {
            let from = line_of(&out, out.len());
            let count = with.strip_suffix('\n').unwrap_or(with).split('\n').count();
            first = from..from + if with.is_empty() { 0 } else { count };
        }
        out.push_str(with);
        last = span.end;
    }
    out.push_str(&content[last..]);
    Replaced {
        content: out,
        count: spans.len(),
        loose,
        lines: first,
    }
}

fn settle(content: &str, starts: &[usize], all: bool, loose: Option<Loose>) -> Result<(), Miss> {
    match (starts.len(), all) {
        (0, _) => Err(Miss::NotFound),
        (1, _) => Ok(()),
        (_, false) => Err(Miss::Ambiguous(
            starts.iter().map(|at| line_of(content, *at) + 1).collect(),
        )),
        (_, true) if loose.is_some() => Err(Miss::LooseEverywhere),
        _ => Ok(()),
    }
}

/// Where a match starting at `at` really begins: one that opens with `\n`
/// must take the `\r` before it too, or the two come apart.
fn from_line_end(content: &str, at: usize) -> usize {
    let splits = content.as_bytes().get(at) == Some(&b'\n') && content[..at].ends_with('\r');
    at - usize::from(splits)
}

/// Every place `needle` occurs in `content` once typographic characters are
/// made plain and `\r\n` reads as `\n`, as spans of the original.
fn plain_occurrences(content: &str, needle: &str) -> Vec<Range<usize>> {
    let mut view = String::with_capacity(content.len());
    // For each byte position in `view`, where it came from.
    let mut origin = Vec::with_capacity(content.len() + 1);
    let mut chars = content.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c == '\r' && chars.peek().is_some_and(|(_, next)| *next == '\n') {
            continue;
        }
        let c = plain(c);
        origin.extend(std::iter::repeat_n(at, c.len_utf8()));
        view.push(c);
    }
    origin.push(content.len());
    let needle = plain_text(&needle.replace("\r\n", "\n"));
    view.match_indices(&needle)
        .map(|(at, found)| {
            let end = at + found.len();
            // The end of the last matched character, so a skipped `\r` that
            // follows stays in the file.
            let last = origin[end - 1];
            let width = content[last..].chars().next().map_or(0, char::len_utf8);
            from_line_end(content, origin[at])..last + width
        })
        .collect()
}

/// Replace `old` with `new`. `all` replaces every occurrence, which only exact
/// text may do when there is more than one.
pub(crate) fn replace(content: &str, old: &str, new: &str, all: bool) -> Result<Replaced, Miss> {
    if old.is_empty() {
        return Err(Miss::NotFound);
    }
    let ending = ending_of(content);

    // Exactly as given.
    let exact: Vec<usize> = content.match_indices(old).map(|(at, _)| at).collect();
    if !exact.is_empty() {
        settle(content, &exact, all, None)?;
        let with = with_ending(new, ending);
        let spans: Vec<_> = exact
            .iter()
            .map(|at| (from_line_end(content, *at)..at + old.len(), with.clone()))
            .collect();
        return Ok(splice(content, &spans, None));
    }

    // The same text in other characters or with other line endings.
    let similar = plain_occurrences(content, old);
    if !similar.is_empty() {
        let starts: Vec<usize> = similar.iter().map(|s| s.start).collect();
        // A file in CRLF read with LF text is not really a loose match.
        let only_endings = content
            .replace("\r\n", "\n")
            .contains(&old.replace("\r\n", "\n"));
        let loose = (!only_endings).then_some(Loose::Characters);
        settle(content, &starts, all, loose)?;
        let spans: Vec<_> = similar
            .into_iter()
            .map(|span| {
                let plain_new = new.replace("\r\n", "\n");
                let actual = content[span.clone()].replace("\r\n", "\n");
                let with = with_ending(&keep_characters(&actual, &plain_new), ending);
                (span, with)
            })
            .collect();
        return Ok(splice(content, &spans, loose));
    }

    // Whole lines, forgiving spacing and then indentation.
    let file = lines_of(content);
    let texts: Vec<&str> = file.iter().map(|l| l.text).collect();
    let old_lf = old.replace("\r\n", "\n");
    let new_lf = new.replace("\r\n", "\n");
    let mut wanted: Vec<&str> = old_lf.split('\n').collect();
    let whole = old_lf.ends_with('\n');
    if whole {
        wanted.pop();
    }
    let mut given: Vec<&str> = new_lf.split('\n').collect();
    let ends_line = new_lf.ends_with('\n');
    if ends_line || new_lf.is_empty() {
        given.pop();
    }
    for level in [Loose::Spacing, Loose::Indentation] {
        let found = windows(&texts, &wanted, 0, level);
        if found.is_empty() {
            continue;
        }
        let starts: Vec<usize> = found.iter().map(|i| file[*i].start).collect();
        settle(content, &starts, all, Some(level))?;
        let mut spans = Vec::new();
        for index in found {
            let last = &file[index + wanted.len() - 1];
            let actual = &texts[index..index + wanted.len()];
            let lines = rewrite(actual, &wanted, &given, level).ok_or(Miss::Indentation)?;
            let mut with = lines.join(ending);
            // Take the last line's ending only if `old` named it.
            let end = if whole {
                if ends_line && !lines.is_empty() {
                    with.push_str(ending);
                }
                last.end
            } else {
                if ends_line {
                    with.push_str(ending);
                }
                last.start + last.text.len()
            };
            spans.push((file[index].start..end, with));
        }
        return Ok(splice(content, &spans, Some(level)));
    }
    Err(Miss::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done(content: &str, old: &str, new: &str) -> Replaced {
        replace(content, old, new, false).unwrap_or_else(|miss| panic!("{miss:?}"))
    }

    #[test]
    fn exact_text_is_replaced_as_given() {
        let out = done("a\nfoo bar\nc\n", "foo", "baz");
        assert_eq!(out.content, "a\nbaz bar\nc\n");
        assert_eq!((out.loose, out.lines), (None, 1..2));
    }

    #[test]
    fn crlf_files_keep_their_endings() {
        let out = done("a\r\nb\r\nc\r\n", "a\nb", "a\nB\nB2");
        assert_eq!(out.content, "a\r\nB\r\nB2\r\nc\r\n");
        assert_eq!(out.loose, None);
        assert_eq!(done("a\r\nb\r\n", "\nb", "\nB").content, "a\r\nB\r\n");
        assert_eq!(done("a\r\nb\r\n", "a\n", "A\n").content, "A\r\nb\r\n");
        // A single-line `old` with a multi-line `new`.
        assert_eq!(done("x\r\ny\r\n", "y", "y\nz").content, "x\r\ny\r\nz\r\n");
    }

    #[test]
    fn mixed_endings_stay_where_they_were() {
        let out = done("a\nb\r\nc\nd\n", "a\nb\nc", "a\nB\nc");
        assert_eq!(out.content, "a\nB\nc\nd\n");
        let out = done("keep\r\none\r\ntwo\nthree\n", "two\nthree", "2\n3");
        assert_eq!(out.content, "keep\r\none\r\n2\n3\n");
    }

    #[test]
    fn typographic_characters_match_and_survive() {
        let out = done(
            "say(“hello – world”);\n",
            "say(\"hello - world\");",
            "say(\"hello - there\");",
        );
        assert_eq!(out.content, "say(“hello – there”);\n");
        assert_eq!(out.loose, Some(Loose::Characters));
    }

    #[test]
    fn trailing_spaces_are_forgiven_and_kept_on_untouched_lines() {
        let out = done(
            "fn a() {  \n    one();\n}\n",
            "fn a() {\n    one();",
            "fn a() {\n    two();",
        );
        assert_eq!(out.content, "fn a() {  \n    two();\n}\n");
        assert_eq!(out.loose, Some(Loose::Spacing));
    }

    #[test]
    fn indentation_is_carried_over() {
        let file = "class A:\n    def f(self):\n        if x:\n            go()\n";
        // The model dropped the outer indentation.
        let out = done(
            file,
            "if x:\n    go()",
            "if x:\n    go()\n    stop()\nelse:\n    wait()",
        );
        assert_eq!(
            out.content,
            "class A:\n    def f(self):\n        if x:\n            go()\n            stop()\n        else:\n            wait()\n"
        );
        assert_eq!(out.loose, Some(Loose::Indentation));
    }

    #[test]
    fn spaces_become_the_files_tabs() {
        let file = "func f() {\n\tif x {\n\t\tgo()\n\t}\n}\n";
        let out = done(
            file,
            "    if x {\n        go()\n    }",
            "    if x {\n        for {\n            go()\n        }\n    }",
        );
        assert_eq!(
            out.content,
            "func f() {\n\tif x {\n\t\tfor {\n\t\t\tgo()\n\t\t}\n\t}\n}\n"
        );
    }

    #[test]
    fn extra_indentation_from_the_model_is_removed() {
        let out = done("a()\nb()\n", "    a()\n    b()", "    a()\n    c()");
        assert_eq!(out.content, "a()\nc()\n");
    }

    #[test]
    fn indentation_that_cannot_be_carried_over_is_refused() {
        // The same indentation in `old` stands for two levels in the file.
        let file = "a:\n  b\n      c\n";
        assert_eq!(
            replace(file, " b\n c", " b\n d", false).unwrap_err(),
            Miss::Indentation
        );
    }

    #[test]
    fn several_matches_are_reported_with_their_lines() {
        let file = "x = 1\ny\nx = 1\n";
        assert_eq!(
            replace(file, "x = 1", "x = 2", false).unwrap_err(),
            Miss::Ambiguous(vec![1, 3])
        );
        assert_eq!(replace(file, "x = 1", "x = 2", true).unwrap().count, 2);
    }

    #[test]
    fn replacing_everywhere_needs_exact_text() {
        let file = "  a  \n  b\n  a  \n  b\n";
        assert_eq!(
            replace(file, "a\nb", "c", true).unwrap_err(),
            Miss::LooseEverywhere
        );
    }

    #[test]
    fn text_that_is_not_there_is_not_guessed_at() {
        assert_eq!(
            replace("let total = 1;\n", "let totals = 1;", "x", false).unwrap_err(),
            Miss::NotFound
        );
        assert_eq!(
            replace("a\n\nb\n", "\n\n\n", "x", false).unwrap_err(),
            Miss::NotFound
        );
        assert_eq!(replace("abc", "", "x", false).unwrap_err(), Miss::NotFound);
    }

    #[test]
    fn whole_lines_can_be_removed() {
        assert_eq!(done("a\nb\nc\n", "b\n", "").content, "a\nc\n");
        assert_eq!(done("a\n  b  \nc\n", "b\n", "").content, "a\nc\n");
    }
}
