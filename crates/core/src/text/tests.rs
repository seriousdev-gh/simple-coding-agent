use super::*;

const FAMILY: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}"; // 👨‍👩‍👧
const FLAG: &str = "\u{1F1FA}\u{1F1F8}"; // 🇺🇸
const HEART: &str = "\u{2764}\u{FE0F}"; // ❤ emoji form: base + U+FE0F

#[test]
fn one_cluster_is_one_unit_whatever_it_holds() {
    for cluster in [FAMILY, FLAG, HEART] {
        assert_eq!(cluster.graphemes(true).count(), 1, "{cluster:?}");
        assert!(cluster.chars().count() > 1, "the old bar would slice it");
        // a whole cluster inside the budget is not cut at all; with more
        // to show, the cut still keeps it in one piece
        assert_eq!(ellipsize(cluster, 1), cluster);
        assert_eq!(ellipsize(&format!("{cluster}x"), 1), format!("{cluster}…"));
    }
}

#[test]
fn a_char_cut_leaves_an_orphan_mark_on_the_ellipsis() {
    // "école" spelled with a combining acute: taking one CHAR keeps the bare
    // `e` and the mark falls through to the ellipsis, which the user then
    // reads as an accented ellipsis.
    let s = "e\u{0301}cole";
    let old: String = s.chars().take(1).collect();
    assert_eq!(old, "e");
    assert_eq!(ellipsize(s, 1), "e\u{0301}…");
}

#[test]
fn prefix_and_tail_never_run_past_n_or_break_the_string() {
    let s = format!("{FAMILY}привет {FLAG}");
    let total = s.graphemes(true).count();
    for n in 0..=total + 2 {
        let (head, rest) = take_graphemes(&s, n);
        assert!(s.starts_with(&head));
        assert_eq!(head.graphemes(true).count(), n.min(total));
        assert_eq!(rest, total > n);
        let (tail, dropped) = take_graphemes_tail(&s, n);
        assert!(s.ends_with(&tail));
        assert_eq!(dropped, total > n);
        assert!(tail.graphemes(true).count() <= n);
    }
}

#[test]
fn plain_text_still_counts_the_way_it_did() {
    assert_eq!(ellipsize("hello", 5), "hello");
    assert_eq!(ellipsize("hello world", 2), "he…");
    assert_eq!(ellipsize("привет мир", 6), "привет…");
    assert_eq!(ellipsize("", 4), "");
}
