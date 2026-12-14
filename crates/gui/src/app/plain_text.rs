// Markdown → plain text for the per-message copy button: the syntax the chat
// paints away (fences, ATX hashes, emphasis, code ticks, link targets) is
// removed, the structure the reader sees (lines, list markers, code content)
// stays. Line endings are copied through untouched — the copy keeps whatever
// ending the message was written with. Underscores are never emphasis here:
// snake_case names are content, not markup.

/// The converter entry point.
pub(super) fn to_plain_text(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut fence: Option<&str> = None;
    for line in src.split_inclusive('\n') {
        let nl = if line.ends_with('\n') { "\n" } else { "" };
        let mut body = if nl.is_empty() {
            line
        } else {
            &line[..line.len() - 1]
        };
        let mut cr = "";
        if body.ends_with('\r') {
            body = &body[..body.len() - 1];
            cr = "\r";
        }
        let trimmed = body.trim_start();
        let mut toggled = false;
        for mark in ["```", "~~~"] {
            if trimmed.starts_with(mark) {
                toggled = true;
                fence = match fence {
                    Some(open) if open == mark => None,
                    _ => Some(mark),
                };
            }
        }
        if toggled {
            continue;
        }
        if fence.is_some() {
            out.push_str(body);
            out.push_str(cr);
            out.push_str(nl);
            continue;
        }
        // ATX header: one to six hashes followed by a space or end of line.
        let hashes = body.len() - body.trim_start_matches('#').len();
        let rest = &body[hashes..];
        let body = if (1..=6).contains(&hashes) && (rest.is_empty() || rest.starts_with(' ')) {
            &rest[1.min(rest.len())..]
        } else {
            body
        };
        // Blockquote markers, one per level, each followed by one optional space.
        let mut quote = body;
        while let Some(r) = quote.strip_prefix('>') {
            quote = r.strip_prefix(' ').unwrap_or(r);
        }
        out.push_str(&strip_inline(quote));
        out.push_str(cr);
        out.push_str(nl);
    }
    out
}

/// The inline syntax inside one line: code ticks, `**bold**`, `*italic*`,
/// `[text](url)` and `![alt](url)`. Anything unmatched is left as written.
fn strip_inline(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '`' => {
                let mut n = 0;
                while i + n < c.len() && c[i + n] == '`' {
                    n += 1;
                }
                let mut j = i + n;
                let mut close = None;
                while j < c.len() {
                    if c[j] != '`' {
                        // Step over plain content: counting a run of backticks
                        // here would yield m = 0 and `j += m` never moves.
                        j += 1;
                        continue;
                    }
                    let mut m = 0;
                    while j + m < c.len() && c[j + m] == '`' {
                        m += 1;
                    }
                    if m == n {
                        close = Some(j);
                        break;
                    }
                    j += m;
                }
                match close {
                    Some(j) => {
                        out.extend(&c[i + n..j]);
                        i = j + n;
                    }
                    None => {
                        out.extend(&c[i..i + n]);
                        i += n;
                    }
                }
            }
            '*' if i + 1 < c.len() && c[i + 1] == '*' => {
                // **bold**: the next ** run, if any.
                match find_run(&c, i + 2, 2) {
                    Some(j) => {
                        let inner: String = c[i + 2..j].iter().collect();
                        out.push_str(&strip_inline(&inner));
                        i = j + 2;
                    }
                    None => {
                        out.push('*');
                        i += 1;
                    }
                }
            }
            '*' if i + 1 < c.len() && c[i + 1] != ' ' => {
                // *italic*: an opener must not be followed by a space, and
                // the closer any single star not preceded by one.
                let mut j = i + 1;
                while j < c.len() && !(c[j] == '*' && c[j - 1] != ' ') {
                    j += 1;
                }
                if j < c.len() {
                    let inner: String = c[i + 1..j].iter().collect();
                    out.push_str(&strip_inline(&inner));
                    i = j + 1;
                } else {
                    out.push('*');
                    i += 1;
                }
            }
            '*' => {
                out.push('*');
                i += 1;
            }
            '!' if i + 1 < c.len() && c[i + 1] == '[' => match bracket_link(&c, i + 1) {
                Some((end, inner)) => {
                    out.push_str(&inner);
                    i = end;
                }
                None => {
                    let rest: String = c[i..].iter().collect();
                    out.push_str(&rest);
                    i = c.len();
                }
            },
            '[' => match bracket_link(&c, i) {
                Some((end, inner)) => {
                    out.push_str(&inner);
                    i = end;
                }
                None => {
                    out.push('[');
                    i += 1;
                }
            },
            ch => {
                out.push(ch);
                i += 1;
            }
        }
    }
    out
}

/// The next run of exactly `n` `*` at or after `from`. The char check is the
/// whole point: a run of any other repeated char (the `нн` inside `**длинный**`)
/// is content, not a closer.
fn find_run(c: &[char], from: usize, n: usize) -> Option<usize> {
    let mut i = from;
    while i < c.len() {
        if c[i] != '*' {
            i += 1;
            continue;
        }
        let mut m = 0;
        while i + m < c.len() && c[i + m] == '*' {
            m += 1;
        }
        if m == n {
            return Some(i);
        }
        i += m;
    }
    None
}

/// `[text](url)` / `![alt](url)` starting at the bracket: on a match returns
/// the index past the closing paren and the bracket's inner text.
fn bracket_link(c: &[char], from: usize) -> Option<(usize, String)> {
    let mut depth = 0;
    let mut j = from;
    while j < c.len() {
        match c[j] {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        j += 1;
    }
    if j >= c.len() {
        return None;
    }
    let inner: String = c[from + 1..j].iter().collect();
    if j + 1 >= c.len() || c[j + 1] != '(' {
        return None;
    }
    let mut k = j + 1;
    let mut depth = 0;
    while k < c.len() {
        match c[k] {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((k + 1, inner));
                }
            }
            _ => {}
        }
        k += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::to_plain_text;

    #[test]
    fn fences_go_and_their_content_stays_verbatim() {
        let src = "pre\n```rust\nfn  x() {\n    let _y = 1;\n}\n```\npost\n";
        assert_eq!(
            to_plain_text(src),
            "pre\nfn  x() {\n    let _y = 1;\n}\npost\n"
        );
    }

    #[test]
    fn headers_lose_their_hashes_blockquotes_their_angles() {
        assert_eq!(to_plain_text("## Title\n> quoted\n"), "Title\nquoted\n");
    }

    #[test]
    fn inline_syntax_drops_but_words_stay() {
        assert_eq!(
            to_plain_text("**bold** *it* `code` [link](http://u) ![alt](http://i)\n"),
            "bold it code link alt\n"
        );
    }

    #[test]
    fn snake_case_is_content_not_emphasis() {
        assert_eq!(
            to_plain_text("a_b_c and layout_min_reps\n"),
            "a_b_c and layout_min_reps\n"
        );
    }

    #[test]
    fn line_endings_come_through_untouched() {
        assert_eq!(
            to_plain_text("one\r\ntwo\r\n"),
            "one\r\ntwo\r\n",
            "CRLF must survive"
        );
        assert_eq!(
            to_plain_text("one\ntwo"),
            "one\ntwo",
            "no trailing newline invented"
        );
    }

    #[test]
    fn list_markers_and_tables_stay_as_written() {
        let src = "- item\n1. first\n\n| a | b |\n| - | - |\n| 1 | 2 |\n";
        assert_eq!(to_plain_text(src), src);
    }

    #[test]
    fn doubled_letters_inside_bold_are_content_not_a_closer() {
        assert_eq!(to_plain_text("**длинный**\n"), "длинный\n");
        assert_eq!(to_plain_text("**nn**\n"), "nn\n");
    }
}
