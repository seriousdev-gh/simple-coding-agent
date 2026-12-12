use super::*;

fn tmpdir(tag: &str) -> PathBuf {
    crate::testing::tmp(&format!("hashline-{tag}"))
}

/// Stands for a `read` of the WHOLE file: the real tool records under the tag
/// it handed out whether every line reached the model or only a window, and
/// `REM`/`MV` are refused on anything less.
fn st_read(st: &EditState, path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap();
    let tag = file_hash(&text);
    st.note_read(path, &text);
    st.note_view(path, &tag, true, std::iter::empty());
    text
}

fn hdr(path: &Path, _st: &EditState) -> String {
    let text = std::fs::read_to_string(path).unwrap();
    format!("[{}#{}]", path.display(), file_hash(&text))
}

#[test]
fn hash_is_stable_and_whitespace_trims() {
    let a = file_hash("hello world\n");
    assert_eq!(a, file_hash("hello world   \t\r\n"));
    assert_ne!(a, file_hash("hello worlds\n"));
    assert_eq!(a.len(), 4);
}

#[test]
fn xxh32_matches_reference_vector() {
    // canonical xxHash32("", seed 0) = 0x02CC5D05
    assert_eq!(xxhash_rust::xxh32::xxh32(b"", 0), 0x02CC_5D05);
}

#[test]
fn put_range_replaces() {
    let d = tmpdir("put");
    let f = d.join("a.txt");
    std::fs::write(&f, "one\ntwo\nthree\nfour\n").unwrap();
    let st = EditState::new();
    st_read(&st, &f);
    let h = hdr(&f, &st);
    let input = format!("{h}\nPUT 2.=3:\n+TWO\n+2.5\n");
    let secs = parse_patch(&input).unwrap();
    apply_patch(&secs, &d, &st).unwrap();
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        "one\nTWO\n2.5\nfour\n"
    );
}

#[test]
fn insert_anchors_and_eof() {
    let d = tmpdir("ins");
    let f = d.join("b.txt");
    std::fs::write(&f, "x\ny\nz\n").unwrap();
    let st = EditState::new();
    st_read(&st, &f);
    let h = hdr(&f, &st);
    let input = format!("{h}\nPUT <2:\n+before-y\nPUT >2:\n+after-y\nPUT >$:\n+tail\n");
    apply_patch(&parse_patch(&input).unwrap(), &d, &st).unwrap();
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        "x\nbefore-y\ny\nafter-y\nz\ntail\n"
    );
}

#[test]
fn cut_register_paste_roundtrip() {
    let d = tmpdir("reg");
    let f = d.join("c.txt");
    std::fs::write(&f, "keep\ncut-a\ncut-b\ntail\n").unwrap();
    let st = EditState::new();
    st_read(&st, &f);
    let h = hdr(&f, &st);
    let sec1 = format!("{h}\nCUT 2.=3 @moved\n");
    apply_patch(&parse_patch(&sec1).unwrap(), &d, &st).unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "keep\ntail\n");
    // register survives across calls; paste at EOF, then under new tag
    let h2 = hdr(&f, &st);
    let sec2 = format!("{h2}\nPUT >$ @moved\n");
    apply_patch(&parse_patch(&sec2).unwrap(), &d, &st).unwrap();
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        "keep\ntail\ncut-a\ncut-b\n"
    );
}

#[test]
fn anonymous_cut_register_same_patch() {
    let d = tmpdir("anon");
    let f = d.join("d.txt");
    std::fs::write(&f, "1\n2\n3\n4\n5\n").unwrap();
    let st = EditState::new();
    st_read(&st, &f);
    let h = hdr(&f, &st);
    // move line 2 to the end in ONE patch; the register is the most
    // recent CUT without `@name` (paste form: no ':' and no '@')
    let input = format!("{h}\nCUT 2.=2\nPUT >$:\n+---\nPUT >$\n");
    apply_patch(&parse_patch(&input).unwrap(), &d, &st).unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "1\n3\n4\n5\n---\n2\n");
}

#[test]
fn stale_tag_hard_reject() {
    let d = tmpdir("stale");
    let f = d.join("e.txt");
    std::fs::write(&f, "a\nb\n").unwrap();
    let st = EditState::new();
    let text = st_read(&st, &f);
    let h = hdr(&f, &st);
    std::fs::write(&f, "a\nb\nCHANGED\n").unwrap();
    let input = format!("{h}\nPUT 1.=1:\n+zz\n");
    let err = apply_patch(&parse_patch(&input).unwrap(), &d, &st).unwrap_err();
    assert!(err.contains("changed between read and edit"), "{err}");
    assert!(err.contains(&file_hash("a\nb\nCHANGED\n")), "{err}");
    // invented tag => different wording
    let fake = format!("[{}#FFFF]\nPUT 1.=1:\n+zz\n", f.display());
    let err = apply_patch(&parse_patch(&fake).unwrap(), &d, &st).unwrap_err();
    assert!(err.contains("not from this session"), "{err}");
    let _ = text;
}

#[test]
fn rem_deletes_mv_renames() {
    let d = tmpdir("rem");
    let (f, g) = (d.join("f.txt"), d.join("g.txt"));
    std::fs::write(&f, "x\ny\n").unwrap();
    let st = EditState::new();
    st_read(&st, &f);
    let h = hdr(&f, &st);
    apply_patch(
        &parse_patch(&format!("{h}\nMV \"g.txt\"\n")).unwrap(),
        &d,
        &st,
    )
    .unwrap();
    assert!(!f.exists());
    assert_eq!(std::fs::read_to_string(&g).unwrap(), "x\ny\n");
    st_read(&st, &g);
    let hg = hdr(&g, &st);
    apply_patch(&parse_patch(&format!("{hg}\nREM\n")).unwrap(), &d, &st).unwrap();
    assert!(!g.exists());
}

#[test]
fn crlf_files_keep_their_convention() {
    let d = tmpdir("crlf");
    let f = d.join("h.txt");
    std::fs::write(&f, "a\r\nb\r\n").unwrap();
    let st = EditState::new();
    st_read(&st, &f);
    let h = hdr(&f, &st);
    apply_patch(
        &parse_patch(&format!("{h}\nPUT 1.=1:\n+zz\n")).unwrap(),
        &d,
        &st,
    )
    .unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "zz\r\nb\r\n");
}

#[test]
fn overlapping_ranges_rejected() {
    let d = tmpdir("ovl");
    let f = d.join("i.txt");
    std::fs::write(&f, "a\nb\nc\n").unwrap();
    let st = EditState::new();
    st_read(&st, &f);
    let h = hdr(&f, &st);
    let input = format!("{h}\nPUT 1.=2:\n+x\nCUT 2.=3\n");
    let err = apply_patch(&parse_patch(&input).unwrap(), &d, &st).unwrap_err();
    assert!(err.contains("overlapping"), "{err}");
}

#[test]
fn multiline_put_body_with_literal_plus_escaped() {
    let d = tmpdir("plus");
    let f = d.join("j.txt");
    std::fs::write(&f, "head\n").unwrap();
    let st = EditState::new();
    st_read(&st, &f);
    let h = hdr(&f, &st);
    let input = format!("{h}\nPUT >$:\n++++flag\n+-dash\n");
    apply_patch(&parse_patch(&input).unwrap(), &d, &st).unwrap();
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        "head\n+++flag\n-dash\n"
    );
}

#[test]
fn unknown_register_is_a_clear_error() {
    let d = tmpdir("noreg");
    let f = d.join("k.txt");
    std::fs::write(&f, "a\n").unwrap();
    let st = EditState::new();
    st_read(&st, &f);
    let h = hdr(&f, &st);
    let err = apply_patch(
        &parse_patch(&format!("{h}\nPUT >$ @nope\n")).unwrap(),
        &d,
        &st,
    )
    .unwrap_err();
    assert!(err.contains("register @nope"), "{err}");
}

#[test]
fn two_sections_two_files_atomically() {
    let d = tmpdir("multi");
    let (f, g) = (d.join("m1.txt"), d.join("m2.txt"));
    std::fs::write(&f, "one\n").unwrap();
    std::fs::write(&g, "two\n").unwrap();
    let st = EditState::new();
    st_read(&st, &f);
    st_read(&st, &g);
    let input = format!(
        "{}\nPUT >$:\n+extra1\n{}\nPUT >$:\n+extra2\n",
        hdr(&f, &st),
        hdr(&g, &st)
    );
    apply_patch(&parse_patch(&input).unwrap(), &d, &st).unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "one\nextra1\n");
    assert_eq!(std::fs::read_to_string(&g).unwrap(), "two\nextra2\n");
}

/// What `grep` printed is not the file. Its tag binds the content (a stale
/// snapshot is still refused), but a patch may only touch the lines that
/// were on screen — otherwise an anchor is a licence to overwrite content
/// nobody ever read.
#[test]
fn a_partial_view_limits_what_a_patch_may_overwrite() {
    let d = tmpdir("partial");
    let f = d.join("p.txt");
    std::fs::write(&f, "1\n2\n3\n4\n5\n").unwrap();
    let st = EditState::new();
    let tag = file_hash("1\n2\n3\n4\n5\n");
    st.note_matches(&f, &tag, &[2, 4]);
    let h = format!("[{}#{tag}]", f.display());

    // a line grep never printed: refused, and the message names the line
    let err = apply_patch(
        &parse_patch(&format!("{h}\nPUT 3.=3:\n+blind\n")).unwrap(),
        &d,
        &st,
    )
    .unwrap_err();
    assert!(
        err.contains("line 3") && err.contains("never shown"),
        "{err}"
    );
    // deleting on a partial view is the same mistake at file scale
    let err = apply_patch(&parse_patch(&format!("{h}\nREM\n")).unwrap(), &d, &st).unwrap_err();
    assert!(err.contains("full view"), "{err}");
    assert!(f.exists(), "a refusal must not touch the file");
    // a line that WAS shown is exactly what the anchor is for
    apply_patch(
        &parse_patch(&format!("{h}\nPUT 2.=2:\n+two\n")).unwrap(),
        &d,
        &st,
    )
    .unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "1\ntwo\n3\n4\n5\n");
}

/// A window of a `read` is a partial view too; only printing the whole file
/// opens every line again.
#[test]
fn a_window_is_a_partial_view_too() {
    let d = tmpdir("window");
    let f = d.join("w.txt");
    std::fs::write(&f, "a\nb\nc\nd\ne\n").unwrap();
    let st = EditState::new();
    let tag = file_hash("a\nb\nc\nd\ne\n");
    // what a `read` with offset=3, limit=2 printed: lines 3 and 4
    st.note_view(&f, &tag, false, 3..5);
    let h = format!("[{}#{tag}]", f.display());
    let err = apply_patch(
        &parse_patch(&format!("{h}\nPUT 5.=5:\n+blind\n")).unwrap(),
        &d,
        &st,
    )
    .unwrap_err();
    assert!(err.contains("line 5"), "{err}");
    apply_patch(&parse_patch(&format!("{h}\nCUT 3.=3\n")).unwrap(), &d, &st).unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "a\nb\nd\ne\n");
}

/// The hole this whole gate exists for: the tag an `edit` result prints is a
/// 24-line preview, and it used to carry no view record at all - which the
/// `REM` check read as "the whole file was shown". A stray `REM` on such a tag
/// deleted an 11 599 line source file, and only the accident of a stale tag
/// stopped it.
#[test]
fn the_preview_of_an_edit_is_not_a_full_view() {
    let d = tmpdir("preview-rem");
    let f = d.join("big.txt");
    let body: String = (1..=40).map(|i| format!("line {i}\n")).collect();
    std::fs::write(&f, &body).unwrap();
    let st = EditState::new();
    st_read(&st, &f);
    let h = hdr(&f, &st);
    apply_patch(
        &parse_patch(&format!("{h}\nPUT 1.=1:\n+first\n")).unwrap(),
        &d,
        &st,
    )
    .unwrap();
    // The tag of that result is the CURRENT content, and it came from a preview.
    let new = std::fs::read_to_string(&f).unwrap();
    let hp = format!("[{}#{}]", f.display(), file_hash(&new));
    let err = apply_patch(&parse_patch(&format!("{hp}\nREM\n")).unwrap(), &d, &st).unwrap_err();
    assert!(err.contains("REM needs a full view"), "{err}");
    assert!(f.exists(), "a refusal must not delete the file");
    // A line the preview printed stays patchable - the round trip survives.
    apply_patch(
        &parse_patch(&format!("{hp}\nPUT 1.=1:\n+FIRST\n")).unwrap(),
        &d,
        &st,
    )
    .unwrap();
    assert!(std::fs::read_to_string(&f).unwrap().starts_with("FIRST\n"));
    // A line it never printed is refused by name, as after any windowed read.
    let new = std::fs::read_to_string(&f).unwrap();
    let hp = format!("[{}#{}]", f.display(), file_hash(&new));
    let err = apply_patch(
        &parse_patch(&format!("{hp}\nPUT 30.=30:\n+blind\n")).unwrap(),
        &d,
        &st,
    )
    .unwrap_err();
    assert!(
        err.contains("line 30") && err.contains("never shown"),
        "{err}"
    );
    // A real read of the whole file is what unlocks the deletion.
    st_read(&st, &f);
    let h = hdr(&f, &st);
    apply_patch(&parse_patch(&format!("{h}\nREM\n")).unwrap(), &d, &st).unwrap();
    assert!(!f.exists());
}

/// Renaming asks for the same view as deleting: the preview tag of an edit
/// does not carry it.
#[test]
fn a_file_nobody_read_in_full_may_not_be_renamed() {
    let d = tmpdir("preview-mv");
    let (f, g) = (d.join("a.txt"), d.join("b.txt"));
    std::fs::write(&f, "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n").unwrap();
    let st = EditState::new();
    st_read(&st, &f);
    let h = hdr(&f, &st);
    apply_patch(
        &parse_patch(&format!("{h}\nPUT 1.=1:\n+one\n")).unwrap(),
        &d,
        &st,
    )
    .unwrap();
    let new = std::fs::read_to_string(&f).unwrap();
    let hp = format!("[{}#{}]", f.display(), file_hash(&new));
    let err = apply_patch(
        &parse_patch(&format!("{hp}\nMV \"{}\"\n", g.display())).unwrap(),
        &d,
        &st,
    )
    .unwrap_err();
    assert!(err.contains("MV needs a full view"), "{err}");
    assert!(f.exists() && !g.exists(), "a refusal moved the file anyway");
}

/// A rename onto an existing file is a silent overwrite of a file the patch
/// never mentions. It is refused before anything is written.
#[test]
fn mv_refuses_to_overwrite_an_existing_file() {
    let d = tmpdir("mv-into");
    let (f, g) = (d.join("src.txt"), d.join("dst.txt"));
    std::fs::write(&f, "new content\n").unwrap();
    std::fs::write(&g, "somebody else's work\n").unwrap();
    let st = EditState::new();
    st_read(&st, &f);
    let h = hdr(&f, &st);
    let err = apply_patch(
        &parse_patch(&format!("{h}\nMV \"{}\"\n", g.display())).unwrap(),
        &d,
        &st,
    )
    .unwrap_err();
    assert!(err.contains("already exists"), "{err}");
    assert_eq!(
        std::fs::read_to_string(&g).unwrap(),
        "somebody else's work\n"
    );
    assert!(f.exists(), "a refusal must not move anything");
    // The free destination still renames.
    let free = d.join("free.txt");
    apply_patch(
        &parse_patch(&format!("{h}\nMV \"{}\"\n", free.display())).unwrap(),
        &d,
        &st,
    )
    .unwrap();
    assert!(!f.exists() && free.exists());
}

/// Defence in depth, and the other half of the same rule: a tag the session
/// knows but of which NOTHING was ever shown is not a licence to delete
/// either. Every path that hands a tag out now records what it printed, so an
/// absent record can only mean nothing was on screen - which is the reading
/// that used to be "allowed, or the edit round trip breaks".
#[test]
fn a_tag_with_no_view_record_may_not_delete_the_file() {
    let d = tmpdir("no-record");
    let f = d.join("n.txt");
    std::fs::write(&f, "a\nb\n").unwrap();
    let st = EditState::new();
    let tag = file_hash("a\nb\n");
    // known to the session, but never shown by any read, grep or edit result
    st.remember(&f, &tag);
    let h = format!("[{}#{tag}]", f.display());
    let err = apply_patch(&parse_patch(&format!("{h}\nREM\n")).unwrap(), &d, &st).unwrap_err();
    assert!(err.contains("REM needs a full view"), "{err}");
    assert!(f.exists(), "a refusal must not touch the file");
}

#[test]
fn blank_rows_between_ops_are_separators() {
    let d = tmpdir("blank-rows");
    let f = d.join("a.txt");
    std::fs::write(&f, "one\ntwo\nthree\nfour\n").unwrap();
    let st = EditState::new();
    st_read(&st, &f);
    let h = hdr(&f, &st);
    // the model writes blank rows between ops naturally; refusing one used
    // to cost the whole patch (25 rejects in one retro-analysis session)
    let input = format!("{h}\n\nPUT 2.=3:\n+TWO\n\n+2.5\n\nPUT >$:\n+five\n\n");
    apply_patch(&parse_patch(&input).unwrap(), &d, &st).unwrap();
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        "one\nTWO\n2.5\nfour\nfive\n"
    );
    // a whitespace-only row is the same thing
    let f2 = d.join("b.txt");
    std::fs::write(&f2, "one\ntwo\n").unwrap();
    let st2 = EditState::new();
    st_read(&st2, &f2);
    let h2 = hdr(&f2, &st2);
    apply_patch(
        &parse_patch(&format!("{h2}\n   \nPUT 1.=1:\n+ONE\n")).unwrap(),
        &d,
        &st2,
    )
    .unwrap();
    assert_eq!(std::fs::read_to_string(&f2).unwrap(), "ONE\ntwo\n");
}

#[test]
fn parse_errors_name_the_patch_line() {
    // a range written with '..' (the observed model mistake) must say WHICH
    // line is wrong and show the right shape
    let err = parse_patch("[a.rs#ABCD]\nPUT 1.=2:\n+x\nPUT 3348..3375:=:\n+y\n").unwrap_err();
    assert!(err.contains("patch line 4"), "{err}");
    assert!(err.contains("3348..3375"), "{err}");
    assert!(err.contains("PUT N.=M:"), "{err}");
    // an unrecognized row gets its number too
    let err = parse_patch("[a.rs#ABCD]\nPUT >$:\n+x\nPLACEHOLDER\n").unwrap_err();
    assert!(err.contains("patch line 4"), "{err}");
    assert!(err.contains("PLACEHOLDER"), "{err}");
    // a missing '+' on a body row is located as well
    let err = parse_patch("[a.rs#ABCD]\nPUT 1.=1:\n+x\n}\n").unwrap_err();
    assert!(err.contains("patch line 4"), "{err}");
}
