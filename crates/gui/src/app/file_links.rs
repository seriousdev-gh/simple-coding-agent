// Clickable file mentions in the chat.
//
// The agent mentions files in its answers ("fixed in app.rs:120"), and the
// owner wants those mentions clickable: a click opens the file in a tab — a
// new one, or the one already open — and a `path:line` mention lands on that
// line. Nothing in the agent's output is special-cased and nothing has to be:
// a mention that names a file which exists (under the session's cwd, or
// anywhere absolute) is rewritten BEFORE the markdown viewer sees it into a
// markdown link under a private scheme, egui_commonmark's link hooks turn
// such a link into a widget whose click the chat collects, and the click
// becomes a tab. A mention of a file that is not on disk stays plain text —
// the existence check is the whole gate, which is why the agent may write
// paths however it likes and only real files light up.
//
// The rewrite is cached by text: the chat repaints every frame, and a scan
// (a pulldown parse, a regex sweep, one stat per candidate) must not run per
// message per frame. A message's text only changes while it streams, so the
// steady-state cost of the scan is one hash.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use regex::Regex;

use super::*;

/// The private scheme a file mention is rewritten into. Not a URL: nothing
/// ever opens it anywhere — the chat only recognises it (see [`parse_dest`]),
/// and egui_commonmark renders a hooked link without ever touching the
/// destination beyond the hook table.
const SCHEME: &str = "sca-file:";

/// The colour a file mention wears. A link's whole shape — the pointing
/// hand, the underline on hover — in a colour that is NOT the theme's
/// web-link blue, so a mention and a real URL never read as the same kind of
/// thing. One teal for both themes: it sits between the light and the dark
/// link blues and stays readable on either panel.
pub(crate) const FILE_LINK_COLOR: Color32 = Color32::from_rgb(42, 161, 152);

/// One candidate mention: an optional `C:` drive, path segments, a filename
/// with an extension, and an optional `:line[:col]` tail. Liberal on purpose
/// — the regex only picks what is worth checking, the existence check in
/// [`tab_path`] decides what is a mention.
fn candidate_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?:[A-Za-z]:)?[/\\]?(?:[\w.+@-]+[/\\])*[\w.+@-]+\.[A-Za-z][\w-]{0,9}(?::\d{1,7}(?::\d{1,7})?)?",
        )
        .expect("static regex")
    })
}

/// The `:line[:col]` tail of a candidate, split off. The tail is taken from
/// the END of the token and only when it is digits, so the `:` of a drive
/// letter — the one colon in `C:\...` that is not a line separator — can
/// never be mistaken for one.
fn line_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(.*?):(\d{1,7})(?::\d{1,7})?$").expect("static regex"))
}

/// Bytes that may not PRECEDE a candidate: a match starting after one of
/// these is the tail of a longer token — a URL's path after its `://`, a
/// word that runs into the path — not a mention of its own.
fn glued_before(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'@' | b'/' | b'\\' | b'-' | b':')
}

/// Bytes that may not FOLLOW one: the token continues into a word, so what
/// looked like `file.rs:12` is the head of `file.rs:12x` and names nothing.
fn glued_after(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Split a candidate's `:line[:col]` tail off.
fn split_line(tok: &str) -> (&str, Option<usize>) {
    match line_re().captures(tok) {
        Some(c) => {
            let path = c.get(1).map(|m| m.as_str()).unwrap_or(tok);
            (path, c[2].parse().ok())
        }
        None => (tok, None),
    }
}

/// Lexical normalisation without touching the filesystem, the same rules
/// [`harness_core::tools::ToolCtx::resolve`] applies: `.` dropped, `..` pops
/// the segment before it, everything else kept in order.
fn normalize(p: &Path) -> PathBuf {
    let mut stack: Vec<Component> = Vec::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                if matches!(stack.last(), Some(Component::Normal(_))) {
                    stack.pop();
                }
            }
            Component::CurDir => {}
            other => stack.push(other),
        }
    }
    stack.iter().collect()
}

/// What a candidate names, resolved against the session cwd: the path a tab
/// is keyed by — relative when the file lives under the cwd, spelled the way
/// the file tree spells it — and `None` when nothing exists there. Relative
/// keys are what let a mention and the tree's row for the same file open ONE
/// tab instead of two.
fn tab_path(tok: &str, cwd: &Path) -> Option<String> {
    let p = Path::new(tok);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    };
    if !joined.is_file() {
        return None;
    }
    let norm = normalize(&joined).to_string_lossy().replace('\\', "/");
    let base = normalize(cwd);
    if base.as_os_str().is_empty() {
        return Some(norm);
    }
    let base = base.to_string_lossy().replace('\\', "/");
    match norm.strip_prefix(&base) {
        Some(rest) => Some(rest.trim_start_matches('/').to_string()),
        None => Some(norm),
    }
}

/// The destination a mention is rewritten into: the private scheme, the tab
/// path percent-encoded (what cannot sit in a markdown destination raw), and
/// — when the mention named a line — an `#L<line>` fragment.
fn encode_dest(tab: &str, line: Option<usize>) -> String {
    let mut s = String::with_capacity(SCHEME.len() + tab.len() + 8);
    s.push_str(SCHEME);
    for ch in tab.chars() {
        match ch {
            '%' => s.push_str("%25"),
            ' ' => s.push_str("%20"),
            '(' => s.push_str("%28"),
            ')' => s.push_str("%29"),
            '#' => s.push_str("%23"),
            '<' => s.push_str("%3C"),
            '>' => s.push_str("%3E"),
            '|' => s.push_str("%7C"),
            '\\' => s.push('/'),
            c => s.push(c),
        }
    }
    if let Some(n) = line {
        s.push_str("#L");
        s.push_str(&n.to_string());
    }
    s
}

/// A destination back to what it names: the tab path and the line, if the
/// mention carried one. `None` for anything that is not a file destination —
/// a real web link in the same chat must never reach the tab opener.
pub(crate) fn parse_dest(dest: &str) -> Option<(String, Option<usize>)> {
    let rest = dest.strip_prefix(SCHEME)?;
    let (path, frag) = match rest.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (rest, None),
    };
    let line = match frag {
        Some(f) => {
            let n = f.strip_prefix('L')?;
            Some(n.parse::<usize>().ok()?)
        }
        None => None,
    };
    Some((decode_percent(path).replace('\\', "/"), line))
}

fn decode_percent(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The per-session scan cache: the rewritten markdown and its destinations,
/// by the text they were rewritten from.
#[derive(Default)]
pub(crate) struct FileLinks {
    cache: HashMap<u64, (String, Vec<String>)>,
}

impl FileLinks {
    /// The markdown to hand the viewer, and the destinations to register as
    /// link hooks for it. Cached by text; see the module note.
    pub(crate) fn rewrite(&mut self, text: &str, cwd: &str) -> (String, Vec<String>) {
        let key = {
            let mut h = DefaultHasher::new();
            text.hash(&mut h);
            h.finish()
        };
        if let Some(hit) = self.cache.get(&key) {
            return (hit.0.clone(), hit.1.clone());
        }
        let (md, dests) = rewrite_md(text, Path::new(cwd));
        if self.cache.len() >= 512 {
            self.cache.clear();
        }
        self.cache.insert(key, (md.clone(), dests.clone()));
        (md, dests)
    }
}

/// The scan itself: a pulldown parse whose TEXT events outside code, links
/// and HTML are swept for candidates; every mention that resolves to a file
/// on disk is replaced in place by a markdown link. The viewer sees the same
/// document it would have — the rewrite only ever swaps a run of prose for a
/// link whose label is the run's own words, so a mention inside a table cell
/// or a list survives the split that happens after it.
fn rewrite_md(text: &str, cwd: &Path) -> (String, Vec<String>) {
    let mut out = String::with_capacity(text.len());
    let mut dests = Vec::new();
    // The end of the source copied into `out` so far; only an accepted
    // mention moves it, so everything between two of them — and everything
    // a skipped region holds — is copied verbatim at the end.
    let mut last = 0usize;
    // Nesting inside a region whose text is never a mention: a code block,
    // a link (its LABEL is the agent's own writing, its destination is not
    // prose), an image, an HTML block.
    let mut inside: u16 = 0;
    for (ev, range) in Parser::new(text).into_offset_iter() {
        match ev {
            Event::Start(
                Tag::CodeBlock(_) | Tag::Link { .. } | Tag::Image { .. } | Tag::HtmlBlock,
            ) => {
                inside += 1;
            }
            Event::End(TagEnd::CodeBlock | TagEnd::Link | TagEnd::Image | TagEnd::HtmlBlock) => {
                inside = inside.saturating_sub(1);
            }
            Event::Text(_) if inside == 0 => {
                let src = &text[range.clone()];
                for m in candidate_re().find_iter(src) {
                    let (start, end) = (m.start(), m.end());
                    if start > 0 && glued_before(src.as_bytes()[start - 1]) {
                        continue;
                    }
                    if end < src.len() && glued_after(src.as_bytes()[end]) {
                        continue;
                    }
                    let tok = m.as_str();
                    let (path_tok, line) = split_line(tok);
                    let Some(tab) = tab_path(path_tok, cwd) else {
                        continue;
                    };
                    let dest = encode_dest(&tab, line);
                    out.push_str(&text[last..range.start + start]);
                    out.push('[');
                    out.push_str(tok);
                    out.push_str("](");
                    out.push_str(&dest);
                    out.push(')');
                    dests.push(dest);
                    last = range.start + end;
                }
            }
            _ => {}
        }
    }
    out.push_str(&text[last..]);
    (out, dests)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp directory with `src/app.rs` in it, for the tests that need a
    /// file that exists.
    fn dir_with_app() -> (tempfile_like::Dir, String) {
        let dir = std::env::temp_dir().join(format!("sca-filelinks-{}", Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src").join("app.rs"), "one\ntwo\nthree\n").unwrap();
        (tempfile_like::Dir(dir.clone()), dir.display().to_string())
    }

    mod tempfile_like {
        /// Removes the directory it holds when dropped, so a failing assert
        /// does not leave the temp dir behind either.
        pub struct Dir(pub std::path::PathBuf);
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn a_mention_of_an_existing_file_becomes_a_link() {
        let (_d, cwd) = dir_with_app();
        let (md, dests) = FileLinks::default().rewrite("fixed in src/app.rs:120 now", &cwd);
        assert!(
            md.starts_with("fixed in [src/app.rs:120](sca-file:") && md.ends_with(" now"),
            "the prose around the mention is kept: {md}"
        );
        assert_eq!(dests.len(), 1);
        let (tab, line) = parse_dest(&dests[0]).expect("a file destination");
        assert_eq!(tab, "src/app.rs");
        assert_eq!(line, Some(120));
    }

    #[test]
    fn a_plain_mention_without_a_line_has_no_fragment() {
        let (_d, cwd) = dir_with_app();
        let (md, dests) = FileLinks::default().rewrite("see src/app.rs", &cwd);
        assert!(md.contains("[src/app.rs](sca-file:"), "{md}");
        assert!(!dests[0].contains('#'), "{}", dests[0]);
        assert_eq!(parse_dest(&dests[0]).unwrap().1, None);
    }

    #[test]
    fn code_links_and_urls_keep_their_text() {
        let (_d, cwd) = dir_with_app();
        let text = "```\nsrc/app.rs:1\n```\n`src/app.rs`\n[src/app.rs](https://x)\n\
                    https://example.com/src/app.rs\nnope.rs:1\n1.2.3\n";
        let (md, dests) = FileLinks::default().rewrite(text, &cwd);
        assert_eq!(md, text, "nothing here names a file of this project");
        assert!(dests.is_empty());
    }

    #[test]
    fn a_trailing_period_and_a_sentence_around_are_fine() {
        let (_d, cwd) = dir_with_app();
        let (md, dests) = FileLinks::default().rewrite("It lives in src/app.rs.", &cwd);
        assert!(
            md.contains("[src/app.rs](sca-file:") && md.ends_with("."),
            "{md}"
        );
        assert_eq!(dests.len(), 1);
    }

    #[test]
    fn a_cache_hit_returns_the_same_rewrite() {
        let (_d, cwd) = dir_with_app();
        let mut fl = FileLinks::default();
        let a = fl.rewrite("see src/app.rs:2", &cwd);
        let b = fl.rewrite("see src/app.rs:2", &cwd);
        assert_eq!(a, b);
        // …and a different text is still scanned, not served the old one.
        let c = fl.rewrite("see src/app.rs", &cwd);
        assert_ne!(a.0, c.0);
    }

    #[test]
    fn a_destination_round_trips_what_cannot_sit_raw() {
        let dest = encode_dest("a b(c)#d|e.rs", Some(7));
        assert!(!dest[SCHEME.len()..].contains(' ') && !dest[SCHEME.len()..].contains('('));
        let (tab, line) = parse_dest(&dest).unwrap();
        assert_eq!(tab, "a b(c)#d|e.rs");
        assert_eq!(line, Some(7));
    }

    #[test]
    fn a_web_link_destination_is_never_a_file_destination() {
        assert_eq!(parse_dest("https://example.com/a.rs"), None);
        assert_eq!(
            parse_dest("sca-file:notanumber"),
            Some(("notanumber".into(), None))
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_path_mention_relativises_under_the_cwd() {
        let (_d, cwd) = dir_with_app();
        let tok = format!("{}\\src\\app.rs", cwd.replace('/', "\\"));
        let (md, dests) = FileLinks::default().rewrite(&format!("look at {tok}:2"), &cwd);
        assert_eq!(dests.len(), 1, "{md}");
        let (tab, line) = parse_dest(&dests[0]).unwrap();
        assert_eq!(tab, "src/app.rs");
        assert_eq!(line, Some(2));
    }
}
