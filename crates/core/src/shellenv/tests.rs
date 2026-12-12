use super::*;

/// What the shell actually writes: each mark on its own line, the entries in
/// between.
fn dump(body: &[u8]) -> Vec<u8> {
    let mut v = SENTINEL_START.to_vec();
    v.push(b'\n');
    v.extend_from_slice(body);
    v.extend_from_slice(SENTINEL_END);
    v
}

#[test]
fn the_dump_carries_both_marks_and_prefers_the_nul_delimited_env() {
    let cmd = dump_command();
    assert!(cmd.contains("__SCA_ENV_START__"), "{cmd}");
    assert!(cmd.contains("__SCA_ENV_END__"), "{cmd}");
    // `env -0` first: only a NUL delimiter survives a value with a newline.
    let nul = cmd.find("env -0").expect("env -0");
    let plain = cmd.find("|| env").expect("the fallback");
    assert!(nul < plain, "{cmd}");
    // Each mark on its own line, so the payload starts clean.
    assert!(cmd.contains("printf '%s\\n'"), "{cmd}");
}

#[test]
fn the_payload_is_taken_from_between_the_marks() {
    let raw = dump(b"NVM_DIR=/home/me/.nvm\0");
    // The marker's newline belongs to the payload; parse_entries drops it.
    assert_eq!(
        extract_payload(&raw),
        Some(&b"\nNVM_DIR=/home/me/.nvm\0"[..])
    );
}

#[test]
fn a_banner_before_the_dump_and_a_forged_mark_are_ignored() {
    // An rc that echoes its environment can print the start mark earlier; the
    // LAST one is the dump — the one the end mark follows.
    let mut raw = b"Welcome back!\n__SCA_ENV_START__ fake\n".to_vec();
    raw.extend_from_slice(&dump(b"REAL=1\n"));
    raw.extend_from_slice(b"trailing noise\n");
    assert_eq!(extract_payload(&raw), Some(&b"\nREAL=1\n"[..]));
}

#[test]
fn a_dump_that_never_finished_is_no_answer() {
    // No end mark: the shell died mid-profile, or `exec`'d something else.
    assert_eq!(extract_payload(b"__SCA_ENV_START__ NVM_DIR=/x"), None);
    assert_eq!(extract_payload(b"nothing at all"), None);
}

#[test]
fn both_delimiters_are_read_and_junk_lines_dropped() {
    // env -0: a value holding a newline survives intact.
    assert_eq!(
        parse_entries(b"\nA=1\0B=two\nlines\0"),
        vec![
            (b"A".to_vec(), b"1".to_vec()),
            (b"B".to_vec(), b"two\nlines".to_vec())
        ]
    );
    // plain env: line-delimited, and a banner line with no `=` is not an
    // assignment.
    assert_eq!(
        parse_entries(b"\nLANG=en_US.UTF-8\nnot an assignment\nPATH=/bin:/usr/bin\n"),
        vec![
            (b"LANG".to_vec(), b"en_US.UTF-8".to_vec()),
            (b"PATH".to_vec(), b"/bin:/usr/bin".to_vec())
        ]
    );
    assert!(parse_entries(b"").is_empty());
}

#[test]
fn the_shells_own_bookkeeping_is_not_the_users_environment() {
    for key in [
        b"PS1".as_slice(),
        b"COLUMNS",
        b"LINES",
        b"SHLVL",
        b"_",
        b"PWD",
        b"IFS",
    ] {
        assert!(is_noise(key), "{key:?} must not be imported");
    }
    // An exported shell function is not a variable, and its key holds a `%`.
    assert!(is_noise(b"BASH_FUNC_git%%"));
    for key in [
        b"NVM_DIR".as_slice(),
        b"OPENAI_API_KEY",
        b"HTTPS_PROXY",
        b"LANG",
        b"PATH",
    ] {
        assert!(!is_noise(key), "{key:?} is the user's own");
    }
}

#[test]
fn path_merges_snapshot_first_and_keeps_what_only_the_launcher_had() {
    assert_eq!(
        merge_path(
            b"/home/me/.cargo/bin:/home/me/.local/bin:/usr/bin",
            b"/usr/bin:/snap/bin",
            b':'
        ),
        b"/home/me/.cargo/bin:/home/me/.local/bin:/usr/bin:/snap/bin"
    );
    // An empty current PATH adds no empty item; a duplicate dir is kept once,
    // at its first (highest-priority) position.
    assert_eq!(merge_path(b"/bin:", b"", b':'), b"/bin");
    assert_eq!(merge_path(b"/a:/b", b"/b:/a", b':'), b"/a:/b");
    // The Windows shape splits on `;` and nothing else.
    assert_eq!(merge_path(b"C:\\a", b"C:\\b", b';'), b"C:\\a;C:\\b");
}

#[test]
fn the_overlay_is_the_shells_answer_plus_one_merged_path() {
    let dump: Vec<(&[u8], &[u8])> = vec![
        (b"PATH", b"/home/me/.local/bin:/usr/bin"),
        (b"NVM_DIR", b"/home/me/.nvm"),
        // The session set LANG too; the shell's re-export is the answer.
        (b"LANG", b"ru_RU.UTF-8"),
        (b"SHLVL", b"2"),
        (b"COLUMNS", b"80"),
        (b"BASH_FUNC_x%%", b"() { :; }"),
    ];
    let out = overlay_pairs(&[&dump[..]], b"/usr/bin:/snap/bin", b':');
    let keys: Vec<&[u8]> = out.iter().map(|(k, _)| k.as_slice()).collect();
    assert_eq!(keys, [b"NVM_DIR".as_slice(), b"LANG", b"PATH"]);
    assert_eq!(out[0].1, b"/home/me/.nvm");
    assert_eq!(out[1].1, b"ru_RU.UTF-8");
    assert_eq!(out[2].1, b"/home/me/.local/bin:/usr/bin:/snap/bin");
    // Nothing to add is nothing to set: no PATH entry appears.
    let noise: Vec<(&[u8], &[u8])> = vec![(b"SHLVL", b"1")];
    assert!(overlay_pairs(&[&noise[..]], b"/usr/bin", b':').is_empty());
}

#[test]
fn the_interactive_answer_wins_and_both_paths_are_kept() {
    // What a real pair of shells answers, measured on a real Linux bash with
    // no tty (measured 2026-12-02): `~/.bashrc` is
    // read by the interactive one only, `~/.profile` by the login one only.
    // Neither dump alone is the user's terminal.
    let interactive: Vec<(&[u8], &[u8])> = vec![
        (b"PATH", b"/home/me/.nvm/versions/node/v22/bin:/usr/bin"),
        (b"NVM_DIR", b"/home/me/.nvm"),
        (b"EDITOR", b"vim"),
    ];
    let login: Vec<(&[u8], &[u8])> = vec![
        (b"PATH", b"/home/me/.cargo/bin:/usr/bin"),
        (b"SCA_FROM_PROFILE", b"1"),
        // Both shells set this one; the interactive rc file has the last word.
        (b"EDITOR", b"nano"),
    ];
    let out = overlay_pairs(&[&interactive[..], &login[..]], b"/usr/bin", b':');
    let find = |want: &[u8]| {
        out.iter()
            .find(|(k, _)| k.as_slice() == want)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(find(b"EDITOR"), Some(b"vim".to_vec()));
    assert_eq!(find(b"NVM_DIR"), Some(b"/home/me/.nvm".to_vec()));
    assert_eq!(find(b"SCA_FROM_PROFILE"), Some(b"1".to_vec()));
    // One PATH, in priority order, with the session's tail kept.
    assert_eq!(
        find(b"PATH").unwrap(),
        b"/home/me/.nvm/versions/node/v22/bin:/usr/bin:/home/me/.cargo/bin"
    );
    assert_eq!(merge_paths(&[b"/a", b"/b"], b"/c", b':'), b"/a:/b:/c");
}

#[test]
fn the_users_own_shell_is_asked_first() {
    let only_zsh = |p: &Path| p == Path::new("/usr/bin/zsh");
    assert_eq!(
        pick_shell(Some(OsStr::new("/usr/bin/zsh")), only_zsh),
        Some(PathBuf::from("/usr/bin/zsh"))
    );
    // When the user's shell is not there, the system one answers instead.
    assert_eq!(
        pick_shell(Some(OsStr::new("/usr/bin/zsh")), |_| false),
        None
    );
    let only_bash = |p: &Path| p == Path::new("/bin/bash");
    assert_eq!(
        pick_shell(Some(OsStr::new("/usr/bin/zsh")), only_bash),
        Some(PathBuf::from("/bin/bash"))
    );
    // A $SHELL that names a path is asked first — it is the shell whose
    // `~/.bashrc` the user's variables live in.
    assert_eq!(
        shell_candidates(Some(OsStr::new("/usr/bin/zsh")))[0],
        PathBuf::from("/usr/bin/zsh")
    );
    // A bare name is a PATH lookup, not a path, so it is no candidate at all.
    assert_eq!(
        shell_candidates(Some(OsStr::new("bash")))[0],
        PathBuf::from("/bin/bash")
    );
    assert_eq!(shell_candidates(None).len(), 2);
}

#[test]
fn the_verdict_reads_as_a_row_of_measurements() {
    let v = Verdict {
        shell: "/bin/bash".into(),
        mode: "interactive-login".into(),
        added: 37,
        path_added: 3,
        millis: 128,
    };
    assert_eq!(
        v.measurements(),
        "shell=/bin/bash mode=interactive-login vars=37 path+3 (128 ms)"
    );
    let n = Verdict::none(String::new(), "none", Instant::now());
    // An unanswered question says so in the same shape, so its line is never
    // mistaken for one where no probe was ever made.
    assert!(
        n.measurements()
            .starts_with("shell=(none) mode=none vars=0 path+0 ("),
        "{}",
        n.measurements()
    );
}
