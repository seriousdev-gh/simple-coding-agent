use super::*;

#[test]
fn the_description_states_the_escaping_rule_and_shows_no_example() {
    let d = AskTool.description();
    assert!(d.contains("Arguments are JSON values"), "{d}");
    assert!(d.contains("array of strings"), "{d}");
    assert!(d.contains("Escape what JSON escapes"), "{d}");
    // No path example, and not one backslash in the text: an example is
    // grammar-dependent, and a backslash shown here is a character the
    // reader has to guess the escaping of.
    assert!(!d.contains("C:"), "{d}");
    assert!(!d.contains('\\'), "the rule is stated in words: {d}");
}
