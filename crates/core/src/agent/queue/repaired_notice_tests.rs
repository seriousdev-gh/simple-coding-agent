use super::repaired_notice;

/// The gate (`executes_repaired_call`) and the provider's repair tests cover
/// WHETHER a rebuilt call runs; this covers that the run says so, which is the
/// only trace left when the arguments shown are not the ones streamed.
#[test]
fn an_ordinary_call_carries_no_repair_line() {
    assert!(repaired_notice(false, Some("whatever")).is_none());
    assert!(repaired_notice(false, None).is_none());
}

#[test]
fn a_repaired_call_names_what_was_rebuilt_and_why() {
    let n = repaired_notice(true, Some("the 8th repetition cycle")).unwrap();
    assert!(n.starts_with("[harness notice:"), "{n}");
    assert!(n.contains("arguments were rebuilt by the harness"), "{n}");
    assert!(n.contains("8th repetition cycle"), "{n}");
}

/// It used to fill the gap with "a stream the repetition watchdog cut", which
/// sent every reader of the transcript looking for a loop in calls that had
/// merely arrived unparsable: three `read` calls of three fields each were
/// told a cycle had cut them because the repeated lines were in the FILE they
/// returned. A cause nobody recorded is said to be
/// missing, not invented.
#[test]
fn a_call_with_no_recorded_cause_says_so_instead_of_naming_one() {
    let n = repaired_notice(true, None).unwrap();
    assert!(n.contains("the cause was not recorded"), "{n}");
    assert!(!n.contains("repetition"), "{n}");
}
