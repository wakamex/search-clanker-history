//! What a search looks for.

use fancy_regex::{Regex, RegexBuilder};
use regex_syntax::ParserBuilder;
use regex_syntax::hir::{Hir, HirKind};
use std::ops::Range;

/// A regular expression that ignores case. One that is not valid, such as `foo(`, stands for itself
/// as text.
pub struct Pattern {
    /// `.` also matches line breaks, so that a match can span the lines of a message.
    whole: Regex,
    /// `.` stops at line breaks, which finds the shortest part of a message to show.
    line: Regex,
    /// The pattern without its word boundaries, which make matching slow in text that is not all
    /// ASCII.
    rough: Option<regex::Regex>,
    /// Whether it has a `$`, which also matches before a line break at the very end.
    ends: bool,
    /// Words of which a JSON record has to contain one, or no text in it matches.
    pub words: Option<regex::bytes::Regex>,
}

impl Pattern {
    pub fn new(pattern: &str) -> Pattern {
        let build = |pattern: &str, dot: bool| {
            RegexBuilder::new(pattern).case_insensitive(true).dot_matches_new_line(dot).build()
        };
        let text = regex::escape(pattern);
        let (pattern, whole) = build(pattern, true).map_or_else(
            |_| (text.as_str(), build(&text, true).expect("escaped text is a valid pattern")),
            |whole| (pattern, whole),
        );
        Pattern {
            whole,
            line: build(pattern, false).expect("it was valid before"),
            rough: rough(pattern),
            ends: pattern.contains('$'),
            words: words(pattern),
        }
    }

    pub fn matches(&self, text: &str) -> bool {
        let matches = |text: &str| self.whole.is_match(text).unwrap_or(false);
        self.rough.as_ref().is_none_or(|rough| rough.is_match(text))
            && (matches(text) || self.ends && text.strip_suffix('\n').is_some_and(matches))
    }

    /// Where the parts of a text to highlight are.
    pub fn find<'t>(&self, text: &'t str) -> impl Iterator<Item = Range<usize>> + use<'t, '_> {
        self.line
            .find_iter(text)
            .map_while(Result::ok)
            .map(|found| found.range())
            .filter(|range| !range.is_empty())
    }
}

fn rough(pattern: &str) -> Option<regex::Regex> {
    let parsed = parse(pattern, true)?;
    if !parsed.properties().look_set().contains_word() {
        return None;
    }
    regex::Regex::new(&without_boundaries(&parsed).to_string()).ok()
}

/// None if only `fancy_regex` knows what is in the pattern.
fn parse(pattern: &str, ignore_case: bool) -> Option<Hir> {
    let mut parser = ParserBuilder::new();
    parser.case_insensitive(ignore_case).dot_matches_new_line(true).build().parse(pattern).ok()
}

/// The pattern without anchors and word boundaries, which matches wherever the pattern does.
fn without_boundaries(pattern: &Hir) -> Hir {
    match pattern.kind() {
        HirKind::Look(_) => Hir::empty(),
        HirKind::Capture(group) => without_boundaries(&group.sub),
        HirKind::Repetition(repeated) => {
            Hir::repetition(repeated.with(without_boundaries(&repeated.sub)))
        }
        HirKind::Concat(parts) => Hir::concat(parts.iter().map(without_boundaries).collect()),
        HirKind::Alternation(parts) => {
            Hir::alternation(parts.iter().map(without_boundaries).collect())
        }
        HirKind::Empty | HirKind::Literal(_) | HirKind::Class(_) => pattern.clone(),
    }
}

fn words(pattern: &str) -> Option<regex::bytes::Regex> {
    let words = words_in(&parse(pattern, false)?)?.join("|");
    // Two more characters count as an s or a k in another case. JSON can have them as escapes.
    regex::bytes::Regex::new(&format!(r"(?i){words}|\\u017f|\\u212a")).ok()
}

/// Words of which every match has one, made of characters that JSON has as they are and that agents'
/// readers do not add. They are the longest there are.
fn words_in(pattern: &Hir) -> Option<Vec<String>> {
    let shortest = |words: &Vec<String>| words.iter().map(String::len).min();
    match pattern.kind() {
        HirKind::Literal(text) => {
            let words = text.0.split(|byte| !byte.is_ascii_alphanumeric() && !b"_-".contains(byte));
            let longest = words.max_by_key(|word| word.len()).filter(|word| !word.is_empty())?;
            Some(vec![String::from_utf8_lossy(longest).into_owned()])
        }
        HirKind::Capture(group) => words_in(&group.sub),
        HirKind::Repetition(repeated) if repeated.min > 0 => words_in(&repeated.sub),
        HirKind::Concat(parts) => parts.iter().filter_map(words_in).max_by_key(shortest),
        HirKind::Alternation(parts) => {
            Some(parts.iter().map(words_in).collect::<Option<Vec<_>>>()?.concat())
        }
        _ => None,
    }
}
