//! The string and truncation rules the rest of the workspace shares.
//!
//! Trimming, splitting and capping text looks obvious until a report carries a
//! NEL, an information separator or a combining mark: the wire rules are not
//! `char::is_whitespace` and not `str::lines`. Each rule lives here once rather
//! than being spelled again at each call site, so a Failure message reads the
//! same wherever it is capped.

// Rust guideline compliant 2026-07-21

/// The marker appended to text cut at its limit.
///
/// It is appended *inside* the limit rather than after it, so a capped Failure
/// message or Failure detail is never longer than the limit it was capped at.
/// Clients match the marker, so its text is part of the wire.
pub const TRUNCATION_MARKER: &str = "\n…[truncated]";

/// Trims every character the wire counts as whitespace from both ends.
///
/// That is `char::is_whitespace` plus the four information separators
/// `\x1c`–`\x1f`, which `char::is_whitespace` does not cover and a CI runner can
/// still put in a name.
///
/// # Examples
///
/// ```
/// assert_eq!(flakeradar_core::text::strip_wire_whitespace("\x1c padded \u{85}"), "padded");
/// ```
#[must_use]
pub fn strip_wire_whitespace(text: &str) -> &str {
    text.trim_matches(is_wire_whitespace)
}

/// Whether `ch` counts as whitespace at the ends of a value.
fn is_wire_whitespace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}')
}

/// Whether `ch` ends a line in a multi-line value.
///
/// A line ends at the vertical tab, the form feed, the four information
/// separators, NEL and the two Unicode line separators. `str::lines` splits only
/// on `\n` and `\r\n`, so a traceback that separates its lines with any of these
/// reads as one line through it.
fn is_wire_line_break(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | '\u{0b}' | '\u{0c}' | '\u{1c}'
            ..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

/// Splits `text` at every line break, without keeping the breaks.
///
/// A trailing line break does not produce a final empty line, so `"a\n"` has one
/// line. Neither does empty text, which has none.
///
/// # Examples
///
/// ```
/// assert_eq!(flakeradar_core::text::split_wire_lines("a\r\nb\u{2028}c"), ["a", "b", "c"]);
/// ```
#[must_use]
pub fn split_wire_lines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if is_wire_line_break(ch) {
            lines.push(std::mem::take(&mut current));
            // A CRLF pair is one break, not two.
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Truncates `text` to `limit` code points, ending with the marker.
///
/// It counts code points rather than bytes, so a message of multi-byte
/// characters is not cut early, and it reserves the marker's own length inside
/// the limit. Text at or under the limit is returned unchanged.
///
/// # Examples
///
/// ```
/// let text = "x".repeat(30);
/// let capped = flakeradar_core::text::cap(&text, 20);
/// assert_eq!(capped.chars().count(), 20);
/// assert!(capped.ends_with("…[truncated]"));
/// assert_eq!(flakeradar_core::text::cap("abc", 20), "abc");
/// ```
#[must_use]
pub fn cap(text: &str, limit: usize) -> String {
    let marker_len = TRUNCATION_MARKER.chars().count();
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let keep = limit.saturating_sub(marker_len);
    let mut capped: String = text.chars().take(keep).collect();
    capped.push_str(TRUNCATION_MARKER);
    capped
}
