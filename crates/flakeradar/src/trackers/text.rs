//! Safe issue text: inline escapes, code blocks with dynamic fences and
//! body shortening that keeps fences balanced.

// Rust guideline compliant 2026-07-21

/// Zero-width space inserted after `@` and before a leading `/` so a report
/// value cannot form a mention or a quick action.
const BREAK: char = '\u{200b}';

/// Longest run of backticks anywhere in `text`.
fn longest_backtick_run(text: &str) -> usize {
    let mut longest = 0;
    let mut run = 0;
    for ch in text.chars() {
        if ch == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    longest
}

/// Neutralizes one line of report text while keeping its visible characters.
#[must_use]
pub fn safe_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for ch in line.chars() {
        match ch {
            '\r' | '\n' | '\t' => out.push(' '),
            value if value.is_control() => out.push(' '),
            '@' => {
                out.push('@');
                out.push(BREAK);
            }
            value => out.push(value),
        }
    }
    if out.starts_with('/') {
        out.insert(0, BREAK);
    }
    out
}

/// Neutralizes one plain-text line: controls become spaces and mentions break.
///
/// Titles are plain text on GitHub, but GitLab parses `@name` in titles and
/// notifies, so `@` gets the break. A leading `/` stays without one, because a
/// title starts with FlakeRadar's own prefix and GitLab reads no quick action
/// there.
#[must_use]
pub fn plain_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    let mut previous = None;
    while let Some(ch) = chars.next() {
        match ch {
            '\r' | '\n' | '\t' => out.push(' '),
            value if value.is_control() => out.push(' '),
            '@' => {
                out.push('@');
                out.push(BREAK);
            }
            '#' | '!' => {
                out.push(ch);
                if chars.peek().is_some_and(char::is_ascii_digit) {
                    out.push(BREAK);
                }
            }
            ':' => {
                out.push(ch);
                let in_word = previous.is_some_and(char::is_alphanumeric);
                if !in_word && chars.peek().is_some_and(char::is_ascii_digit) {
                    out.push(BREAK);
                }
            }
            value => out.push(value),
        }
        previous = Some(ch);
    }
    out
}

/// Escapes report text used inside a line of Markdown.
#[must_use]
pub fn safe_inline(text: &str) -> String {
    let line = safe_line(text);
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    for (index, ch) in chars.iter().copied().enumerate() {
        let previous = index.checked_sub(1).and_then(|at| chars.get(at)).copied();
        let next = chars.get(index + 1).copied();
        match ch {
            '\\' => out.push_str("\\\\"),
            '*' => out.push_str("\\*"),
            '`' => out.push_str("\\`"),
            '[' => out.push_str("\\["),
            ']' => out.push_str("\\]"),
            '~' => out.push_str("\\~"),
            '|' => out.push_str("\\|"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '_' => {
                let intraword = previous.is_some_and(char::is_alphanumeric)
                    && next.is_some_and(char::is_alphanumeric);
                if intraword {
                    out.push('_');
                } else {
                    out.push_str("\\_");
                }
            }
            _ => out.push(ch),
        }
        let reference =
            matches!(ch, '#' | '!') || (ch == ':' && !previous.is_some_and(char::is_alphanumeric));
        if reference && next.is_some_and(|value| value.is_ascii_digit()) {
            out.push(BREAK);
        }
    }
    out
}

/// Neutralizes one line of code: controls become spaces, nothing else changes.
///
/// Markdown renderers parse no mentions or quick actions inside code, and a
/// copied traceback must stay runnable, so code gets no zero-width break.
fn code_line(line: &str) -> String {
    line.chars()
        .map(|ch| {
            if matches!(ch, '\r' | '\n' | '\t') || ch.is_control() {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

/// Escapes report text used as the content of an inline code span.
#[must_use]
pub fn safe_code(text: &str) -> String {
    let line = code_line(text);
    line.chars()
        .map(|ch| if ch == '`' { '\'' } else { ch })
        .collect()
}

/// Renders `text` as a fenced code block whose fence cannot be closed by it.
#[must_use]
pub fn code_block(text: &str) -> String {
    let body = text
        .split('\n')
        .map(code_line)
        .collect::<Vec<_>>()
        .join("\n");
    let fence = "`".repeat(longest_backtick_run(&body).saturating_add(1).max(3));
    format!("{fence}\n{body}\n{fence}")
}

/// Shortens `title` to `max_chars` on a character boundary.
#[must_use]
pub fn fit_title(title: &str, max_chars: usize) -> String {
    if title.chars().count() <= max_chars {
        return title.to_owned();
    }
    title.chars().take(max_chars).collect()
}

/// Shortens `body` to `max_chars`, keeping any code fence balanced.
#[must_use]
pub fn fit_body(body: &str, max_chars: usize) -> String {
    if body.chars().count() <= max_chars {
        return body.to_owned();
    }
    let mut out = String::new();
    let mut open: Option<usize> = None;
    for line in body.split('\n') {
        let separator = usize::from(!out.is_empty());
        let used = out.chars().count();
        if used + separator + line.chars().count() > max_chars {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
        let ticks = line
            .trim_start()
            .chars()
            .take_while(|ch| *ch == '`')
            .count();
        if open.is_none() && ticks >= 3 {
            open = Some(ticks);
        } else if open == Some(ticks) {
            open = None;
        }
    }
    if out.is_empty() {
        return body.chars().take(max_chars).collect();
    }
    if let Some(ticks) = open {
        let fence = "`".repeat(ticks);
        let reserve = ticks + 1;
        while out.chars().count() + reserve > max_chars {
            if out.pop().is_none() {
                return out;
            }
        }
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&fence);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{code_block, fit_body, fit_title, plain_line, safe_code, safe_inline, safe_line};

    /// A test or message value that tries Markdown, mentions and quick actions.
    const HOSTILE: &str = "a*b_c`[x](y)<b>&@team\n/close";

    #[test]
    fn inline_text_breaks_mentions_markup_and_line_starts() {
        let safe = safe_inline(HOSTILE);
        assert!(!safe.contains("@team"), "{safe}");
        assert!(!safe.contains('\n'), "{safe}");
        assert!(safe.contains("\\*"), "{safe}");
        assert!(safe.contains("&lt;b&gt;"), "{safe}");
        assert!(safe.contains("@\u{200b}team"), "{safe}");
        assert!(safe_inline("/close").starts_with('\u{200b}'));
        assert!(
            safe.contains("b_c"),
            "intraword underscore stays readable: {safe}"
        );
    }

    #[test]
    fn plain_lines_break_mentions() {
        assert_eq!(
            plain_line("test_x[user@example.com]\n/close"),
            "test_x[user@\u{200b}example.com] /close"
        );
        assert!(plain_line("@pytest.fixture").contains("@\u{200b}pytest.fixture"));
        assert_eq!(plain_line("a@b"), "a@\u{200b}b");
    }

    #[test]
    fn references_get_a_break_between_the_sigil_and_a_digit() {
        let safe = safe_inline("see #123 and !45 and :6 but #abc stays");
        assert!(!safe.contains("#123"), "{safe}");
        assert!(!safe.contains("!45"), "{safe}");
        assert!(!safe.contains(":6"), "{safe}");
        assert!(safe.contains("#abc"), "{safe}");
        assert!(plain_line("#123 !45 :6").contains("#\u{200b}123"));
        assert!(plain_line("#123 !45 :6").contains("!\u{200b}45"));
        assert!(plain_line("#123 !45 :6").contains(":\u{200b}6"));
        assert_eq!(plain_line("#abc !x :y"), "#abc !x :y");
    }

    #[test]
    fn a_url_port_keeps_no_reference_break() {
        let url = "http://127.0.0.1:36201/acme/app/blob/abc/tests/test.py#L12";
        assert_eq!(safe_inline(url), url);
        assert_eq!(plain_line(url), url);
        assert_eq!(safe_inline("see :6"), "see :\u{200b}6");
        assert_eq!(plain_line("see :6"), "see :\u{200b}6");
    }

    #[test]
    fn code_spans_remove_backticks_and_keep_their_text_plain() {
        let safe = safe_code("```/close\n@team");
        assert!(!safe.contains('`'), "{safe}");
        assert_eq!(safe, "'''/close @team");
        assert!(!safe.contains('\u{200b}'), "{safe}");
    }

    #[test]
    fn a_traceback_line_in_code_keeps_no_zero_width_break() {
        let safe = safe_code("@pytest.fixture\ndef test():\n\tpass");
        assert_eq!(safe, "@pytest.fixture def test():  pass");
        assert!(!safe.contains('\u{200b}'), "{safe}");
    }

    #[test]
    fn a_code_block_outgrows_every_backtick_run_in_its_body() {
        let block = code_block("one ````` two\n/close @team");
        assert!(block.starts_with("``````\n"), "{block}");
        assert!(block.ends_with("\n``````"), "{block}");
        assert!(block.contains("\n/close @team"), "{block}");
        assert!(!block.contains('\u{200b}'), "{block}");
    }

    #[test]
    fn fit_body_shortens_on_chars_and_closes_an_open_fence() {
        let body = format!("Heading\n\n```\n{}\n```\nFooter", "é".repeat(200));
        let fitted = fit_body(&body, 80);
        assert!(fitted.chars().count() <= 80, "{}", fitted.chars().count());
        let fences = fitted
            .lines()
            .filter(|line| line.trim_start().starts_with("```"))
            .count();
        assert_eq!(fences, 2, "open fence is closed: {fitted}");
        assert!(safe_code(&fitted).contains("Heading"), "{fitted}");
    }

    #[test]
    fn fit_title_shortens_on_a_character_boundary() {
        assert_eq!(fit_title("short", 10), "short");
        assert_eq!(fit_title("éééé", 2), "éé");
        assert_eq!(fit_title("abcd", 0), "");
    }

    #[test]
    fn fit_body_leaves_short_bodies_unchanged() {
        let body = "short body";
        assert_eq!(fit_body(body, 100), body);
    }

    #[test]
    fn safe_line_keeps_ordinary_text_identical() {
        assert_eq!(
            safe_line("tests.test_cart::test_total"),
            "tests.test_cart::test_total"
        );
    }

    #[test]
    fn controls_and_escapes_are_handled_in_every_text_helper() {
        assert_eq!(safe_line("a\u{1}b\tc"), "a b c");
        assert_eq!(plain_line("a\u{1}b\nc"), "a b c");
        assert_eq!(safe_inline("a\\b~c|d_e_x_y"), "a\\\\b\\~c\\|d_e_x_y");
        assert_eq!(safe_code("a\u{1}b`c"), "a b'c");
        assert_eq!(plain_line("a_b"), "a_b");
        assert_eq!(safe_inline("_lead_trail_"), "\\_lead_trail\\_");
    }

    #[test]
    fn fit_body_handles_a_body_that_does_not_fit_the_first_line_or_fence_reserve() {
        assert_eq!(fit_body("abcdef", 3), "abc");
        assert_eq!(fit_body("```\nabcdefghij", 4), "\n```");
        let balanced = fit_body("```\ncode\n```\n\nfooter text", 25);
        assert!(balanced.chars().count() <= 25, "{balanced}");
        assert!(balanced.contains("```"), "{balanced}");
        let unclosed = fit_body("```\nabcdefghij", 8);
        assert!(unclosed.ends_with("```"), "{unclosed}");
        assert_eq!(fit_body("````\nabcdefghij", 4), "");
        let closed = fit_body("```\ncode\n```\nlong tail here", 20);
        assert!(closed.chars().count() <= 20, "{closed}");
        let different = fit_body("```\n````\nlong tail here", 15);
        assert!(different.ends_with("```"), "{different}");
        let newline = fit_body("```\n\nabcdefghijkl", 9);
        assert!(newline.ends_with("```"), "{newline}");
    }
}
