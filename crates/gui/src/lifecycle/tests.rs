use super::*;

/// Each test gets its own file: the log is process-wide by design.
fn scratch_lifecycle(tag: &str) -> Lifecycle {
    let dir = std::env::temp_dir().join(format!("sca-lifecycle-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Lifecycle::open(&dir)
}

#[test]
fn brackets_the_process_so_a_crash_is_visible() {
    let log = scratch_lifecycle("brackets");
    assert!(log.crash_notice().is_none(), "no log = nothing to report");

    log.start("2026-11-26 12:27:45");
    let dead = log
        .dead()
        .expect("a start without an exit is an open bracket");
    assert_eq!(dead.how, Ending::Abrupt, "{dead:?}");
    let notice = log.crash_notice().unwrap();
    assert!(notice.contains("killed from outside"), "{notice}");
    assert!(
        notice.contains(&format!("pid {}", std::process::id())),
        "{notice}"
    );

    log.finish(Some(Ending::Clean));
    assert!(log.dead().is_none(), "a clean exit closes the bracket");
    assert_eq!(log.last_entry().map(|e| e.how), Some(Ending::Clean));

    // and a panic names itself, so the next instance can say what happened
    log.start("next build");
    log.line("panic", "thread=main at wgpu.rs:42: Device lost");
    let notice = log.crash_notice().unwrap();
    assert!(notice.contains("panicked"), "{notice}");
    assert!(notice.contains("Device lost"), "{notice}");
}

#[test]
fn multi_line_detail_stays_greppable() {
    let log = scratch_lifecycle("multiline");
    log.line("backtrace", "frame 1\nframe 2");
    let text = std::fs::read_to_string(log.path()).unwrap();
    assert_eq!(text.lines().count(), 2, "one event = one head line: {text}");
    assert!(text.contains("\n    frame 2"), "{text}");
    // the head line still parses by its fields
    assert_eq!(
        text.lines()
            .next()
            .unwrap()
            .split('\t')
            .next()
            .unwrap()
            .split("  ")
            .nth(2),
        Some("backtrace")
    );
}

#[test]
fn crash_log_is_written_and_dropped_by_the_next_healthy_start() {
    let log = scratch_lifecycle("crashlog");
    let file = log.crash_path();
    let _ = std::fs::remove_file(file);

    log.write_crash_log(
        "panic in thread `main`: GPU device was lost",
        "frame #0 fake",
    );
    let text = std::fs::read_to_string(file).unwrap();
    assert!(text.contains("GPU device was lost"), "{text}");
    assert!(text.contains("frame #0 fake"), "{text}");

    // A clean start/exit cycle means the app is healthy again: what is in
    // that file describes a death that has already been superseded.
    log.start("build");
    log.finish(Some(Ending::Clean));
    assert!(
        !file.exists(),
        "a healthy instance must not leave a stale crash log"
    );

    // An unclean end keeps it: whoever looks next is looking for this file.
    log.write_crash_log(
        "forced exit: close request timed out",
        "close request timed out",
    );
    log.finish(Some(Ending::Panic));
    assert!(
        file.exists(),
        "an unclean exit must keep the detail readable"
    );
    assert!(
        log.crash_notice().is_some(),
        "and the next start must report it"
    );
}

#[test]
fn a_hard_kill_reads_as_killed_from_outside() {
    let log = scratch_lifecycle("hardkill");
    // The relauncher's Stop-Process: nothing runs here, so the log holds a
    // start with no verdict at all.
    log.start("build");
    let dead = log.dead().expect("an open bracket");
    assert_eq!(dead.how, Ending::Abrupt);
    assert!(log.crash_notice().unwrap().contains("killed from outside"));
    // An unclean end stays reported until SOME instance ends cleanly: the
    // bracket in the log is the evidence, and deleting it would hide the
    // only record of the kill. The verdict line is what later lets a normal
    // close clear it.
    log.finish(Some(Ending::Panic));
    let notice = log
        .crash_notice()
        .expect("an abort is still not a clean exit");
    assert!(notice.contains("end of process: Panic"), "{notice}");
    log.finish(Some(Ending::Clean));
    assert!(
        log.crash_notice().is_none(),
        "a clean exit closes the story"
    );
}
