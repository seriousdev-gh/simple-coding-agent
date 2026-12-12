use super::*;

#[test]
fn shell_lookup_skips_wsl_launchers() {
    // On PATH the WindowsApps\bash.exe alias shadows Git Bash; resolving it
    // would run every command inside WSL2. Whatever we resolve, it must not
    // be a WSL launcher.
    let (prog, argv) = shell_command("true");
    assert!(
        !is_wsl_launcher(std::path::Path::new(&prog)),
        "resolved to WSL launcher: {prog}"
    );
    assert_eq!(
        argv.first().map(String::as_str),
        Some("-lc"),
        "not a POSIX shell: {prog}"
    );
}

#[test]
fn bash_tool_runs_on_windows_native_shell() {
    let r = BashTool.execute(&json!({ "command": "uname" }), &ToolCtx::new("."));
    assert!(r.ok, "{}", r.output);
    // MINGW/Cygwin report *_NT; a bare "Linux" means WSL leaked back in.
    assert!(
        !r.output.trim_start().starts_with("Linux "),
        "uname reports a Linux kernel — bash resolved into WSL: {}",
        r.output
    );
}

#[test]
fn a_command_that_reads_stdin_gets_eof_not_a_wait() {
    // A tool call has no terminal to type into, so the child's stdin is
    // nothing: `cat` must finish at once. Inheriting stdin instead leaves it
    // reading the console the child was given — invisibly, until the timeout.
    let r = BashTool.execute(
        &json!({ "command": "cat", "timeout": 5 }),
        &ToolCtx::new("."),
    );
    assert!(
        r.ok,
        "cat waited for input instead of getting EOF: {}",
        r.output
    );
}

/// The threshold rule: only a call whose own deadline is PAST it is promoted.
#[test]
fn only_a_call_willing_to_wait_that_long_is_promoted() {
    assert_eq!(auto_background_after(300), Some(AUTO_BACKGROUND_SECS));
    assert_eq!(auto_background_after(3600), Some(AUTO_BACKGROUND_SECS));
    // A call that asked for less patience than the threshold is waited out and
    // killed at its deadline: an immortal job is worse than a fast failure.
    assert_eq!(auto_background_after(AUTO_BACKGROUND_SECS), None);
    assert_eq!(auto_background_after(10), None);
}

/// A hand-over must not lose what the command printed before it: after the call
/// answers, the job's ring is the only place the rest of the output lives.
#[test]
fn a_hand_over_keeps_everything_printed_before_it() {
    let sink = Sink::default();
    sink.push(b"first half");
    let ring = Arc::new(Mutex::new(Ring::default()));
    sink.hand_over(ring.clone());
    sink.push(b"second half");
    // The two pipes are handed over one after the other, and a second hand-over
    // of the same sink must not duplicate what the ring already holds.
    sink.hand_over(ring.clone());
    let text = ring.lock().unwrap().text();
    assert!(text.contains("first half"), "{text}");
    assert!(text.contains("second half"), "{text}");
    assert_eq!(text.matches("second half").count(), 1, "{text}");
}

/// The whole path: a command that outlives the wait becomes a job, the call
/// answers with what it printed so far, and the job ends like any other.
#[test]
fn a_command_that_outlives_its_wait_becomes_a_job() {
    let reg = JobRegistry::default();
    let ctx = ToolCtx {
        jobs: Some(reg.clone()),
        ..ToolCtx::new(".")
    };
    let owner = ctx.session_id;
    // 30s of patience and a 400ms wait: the `sleep` below cannot finish in time.
    let r = run(
        "echo before-promotion; sleep 2; echo after-promotion",
        30,
        Some(Duration::from_millis(400)),
        &ctx,
    );
    assert!(r.ok, "{}", r.output);
    assert!(
        r.output.contains("handed to the background as job"),
        "{}",
        r.output
    );
    // What it printed before the hand-over is in the answer …
    assert!(r.output.contains("before-promotion"), "{}", r.output);

    let running = reg.running(owner);
    assert_eq!(
        running.len(),
        1,
        "no job was registered: {:?}",
        reg.list(owner)
    );
    let id = running[0].id.clone();
    assert!(running[0].running, "the job should still be running");

    let report = reg.wait(owner, std::slice::from_ref(&id), Duration::from_secs(20));
    assert!(
        !report.timed_out,
        "the job never ended: {:?}",
        report.pending
    );
    assert!(
        report.settled[0].ok,
        "the job failed: {}",
        report.settled[0].detail
    );
    // … and what it printed after the hand-over reached the ring the job reads,
    // which is the whole point of handing the buffers over.
    let log = reg.output(owner, &id).unwrap_or_default();
    assert!(
        log.contains("after-promotion"),
        "the job's log lost the tail: {log}"
    );
}

/// A command that finishes inside the wait must not leave a job behind: the
/// registry is for work nobody is watching, not for every call.
#[test]
fn a_command_that_finishes_in_time_leaves_no_job_behind() {
    let reg = JobRegistry::default();
    let ctx = ToolCtx {
        jobs: Some(reg.clone()),
        ..ToolCtx::new(".")
    };
    let r = run("echo quick", 30, Some(Duration::from_secs(60)), &ctx);
    assert!(r.ok, "{}", r.output);
    assert!(r.output.contains("quick"), "{}", r.output);
    assert!(
        reg.running(ctx.session_id).is_empty(),
        "a finished command became a job: {:?}",
        reg.list(ctx.session_id)
    );
}

/// The paranoid kill in `kill_pid` reads /proc with exactly this parser: a
/// shifted group field would point SIGKILL at the wrong group id, so the
/// program-name cases — spaces, parentheses — are the ones that matter.
#[test]
fn pgrp_from_stat_reads_the_group_past_any_program_name() {
    assert_eq!(
        pgrp_from_stat("1234 (bash) S 999 1234 999 0 -1 4194560"),
        Some(1234)
    );
    assert_eq!(
        pgrp_from_stat("42 (my (weird) proc) R 1 7777 42 0"),
        Some(7777)
    );
    assert_eq!(pgrp_from_stat("7 (x) S 1"), None, "no group field yet");
    assert_eq!(pgrp_from_stat("nonsense"), None);
}
