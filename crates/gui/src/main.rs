//! Simple Coding Agent native GUI: egui/eframe client over the in-process Daemon.
//! No HTTP, no ports — one window, one binary. The tokio runtime and agent
//! engine live in this process; UI talks to a worker task over channels.

// A release build is a window, not a terminal program. The binary used to be a
// console-subsystem exe, so Windows allocated a console next to the window on
// every start (double-click, the relauncher, `start`) showing nothing but a
// cursor. Debug builds keep the console: that is where the `eprintln!` traces and
// the SCA_SHOT lines still go. Verified on this toolchain that a build with no
// console attached neither panics nor blocks on `println!`/`eprintln!` — the
// writes are discarded, so `lifecycle.log` stays the record that matters.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! A warning is a defect the next reader inherits; `cargo check` fails on one.
//! The `tests` profile is the one that matters — a warning that only shows up
//! while compiling `#[cfg(test)]` code is invisible to a plain check, and the test
//! files here are nearly as large as the code they check (9 161 lines against
//! 9 876).
#![deny(warnings)]

// ---------------------------------------------------------------------------
// The parts of this binary; `main` is all that is left in this file.
//   app        the egui application: its state, its panels, its rendering
//   pump       the command loop between the window and the engine
//   replies    the answers a click or a turn boundary owes the screen
//   queue      the channel to the window, and tickets for heavy work
//   loader     `data:` URIs and the backend's texture-size ceiling
//   relaunch   the handover between two instances (relaunch.json, running.json)
//   highlight  syntax highlighting for the file tabs
//   lifecycle  crash forensics and perf.log: what a windowless process leaves
// ---------------------------------------------------------------------------

mod app;
mod highlight;
mod lifecycle;
mod loader;
mod pump;
mod queue;
mod relaunch;
mod replies;

use loader::DataUriLoader;
use pump::worker;
use queue::ToUi;
use relaunch::{RELAUNCH_CONTINUE, RelaunchActor, RelaunchPlan, publish_running};

use std::sync::Arc;

use uuid::Uuid;

use harness_core::daemon::Daemon;
use harness_core::store::Store;
use harness_core::types::*;

use app::{APP_NAME, App, UiCmd, UiMsg};

fn main() -> anyhow::Result<()> {
    harness_core::paths::migrate_legacy_dir();
    // Crash forensics before anything can fail (see lifecycle.rs): a GUI
    // process started by the relauncher has no console, and a Rust panic
    // leaves nothing in the event log - the two instances that vanished today
    // (a lost GPU device when dwm.exe died; a hard stop by the relauncher)
    // produced no trace at all. Read the previous verdict BEFORE writing this
    // instance's own `start`.
    let data_dir = harness_core::paths::data_dir();
    let lifecycle = lifecycle::Lifecycle::open(&data_dir);
    lifecycle.install_panic_hook();
    let prior_crash = lifecycle.crash_notice();
    lifecycle.start(&build_stamp());
    // A launch from a file manager hands this process the desktop session's
    // environment, and the `bash` tool runs its commands through a login shell,
    // which never reads `~/.bashrc` — so a variable exported there reached
    // nothing the agent ran (see shellenv.rs). Ask the user's own shell once, off
    // the UI thread and before the first tool call could pay for it, and write the
    // answer where every start writes what it knew: a command that fails for a
    // missing binary is otherwise the only sign the answer was "nothing". Off unix
    // there is nothing to ask (a GUI process there inherits the registry's user
    // environment block), so the thread and its log line are unix-only.
    #[cfg(unix)]
    {
        let lc = lifecycle.clone();
        let _ = std::thread::Builder::new()
            .name("shellenv".into())
            .spawn(move || {
                let verdict = harness_core::shellenv::warm();
                lc.line("shellenv", &verdict.measurements());
            });
    }
    let db_path = data_dir.join("daemon.db");
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let store = Store::open(&db_path)?;
    let daemon = Daemon::new(store);

    // `--open <session-id>`: open a session right away (also handy for testing).
    let open_arg: Option<Uuid> = {
        let args: Vec<String> = std::env::args().collect();
        args.iter()
            .position(|a| a == "--open")
            .and_then(|i| args.get(i + 1))
            .and_then(|s| Uuid::parse_str(s).ok())
    };

    let rt = tokio::runtime::Runtime::new()?;
    // The wake hook runs on the thread that settled a job — a monitor thread
    // that owns no runtime. This is the one it escapes to when a result lands
    // in an idle session and the turn reading it must start.
    daemon.set_runtime_handle(rt.handle().clone());
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<UiCmd>();
    let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<UiMsg>();
    // Tell the user what the last instance did not survive: the log line is
    // boring, the toast is not - it is the difference between "the app just
    // closed" and "the app died here, read the log".
    // `lifecycle.log` is the only artifact a Rust panic leaves: nothing of the
    // sort reaches the Windows event log.
    if let Some(prev) = prior_crash {
        // Point at the sharpest artifact that exists: the panic hook writes a
        // per-crash file, and it is there only while the death is still fresh.
        let crash = lifecycle.crash_path();
        let where_to_look = if crash.exists() {
            crash.display().to_string()
        } else {
            lifecycle.path().display().to_string()
        };
        let _ = msg_tx.send(UiMsg::Toast(format!(
            "the previous instance did not close cleanly: {prev}  (details: {where_to_look})"
        )));
    }

    // A restart handed over by `scripts/go_run_yourself.ps1`: the plan file is
    // the only thing that survives the old process, so it decides what the new
    // instance shows and what the fresh agent instance is told. Consumed once
    // (deleted here) — a normal start afterwards must not repeat the notice.
    let plan = RelaunchPlan::consume(&harness_core::paths::data_dir());
    if let Some(plan) = plan.filter(|p| {
        daemon
            .store()
            .get_session(p.session_id)
            .ok()
            .flatten()
            .is_some()
    }) {
        let sid = plan.session_id;
        let notice = plan.notice_text();
        if let Err(e) = daemon
            .store()
            .append_message(&Message::note(sid, Role::System, notice))
        {
            eprintln!("relaunch: cannot store the notice: {e:#}");
        }
        let _ = daemon.store().touch_session(sid);
        let _ = cmd_tx.send(UiCmd::OpenSession { sid, clicked: None });
        // Only an agent that asked for the new binary itself has unfinished
        // work to carry on. When a person restarted the app, the successor
        // stays quiet: the notice says what happened, the next message decides
        // what to do — a restart must not invent a turn of busywork.
        if plan.actor == RelaunchActor::Agent {
            let _ = cmd_tx.send(UiCmd::Prompt {
                sid,
                blocks: vec![ContentBlock::Text {
                    text: RELAUNCH_CONTINUE.to_string(),
                }],
                message_id: Uuid::new_v4(),
            });
        }
        let _ = msg_tx.send(UiMsg::Toast(format!(
            "relaunched by GO_RUN_URSELF (previous pid {})",
            plan.prev_pid
                .map(|p| p.to_string())
                .unwrap_or_else(|| "?".into())
        )));
    } else if let Some(id) = open_arg {
        let _ = cmd_tx.send(UiCmd::OpenSession {
            sid: id,
            clicked: None,
        });
    }

    // Worker: owns all async interaction with the daemon; forwards bus events.
    {
        let daemon = daemon.clone();
        let handle = rt.handle().clone();
        let death_tx = ToUi::new(msg_tx.clone());
        std::thread::spawn(move || {
            let _guard = handle.enter();
            // A panic here would otherwise kill the loop silently and leave
            // the window rendering with every button a no-op.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                handle.block_on(worker(daemon, cmd_rx, ToUi::new(msg_tx)));
            }));
            if r.is_err() {
                death_tx.send(UiMsg::Error(
                    "UI worker thread died — restart the app".into(),
                ));
            }
        });
    }

    let app = App::new(cmd_tx, msg_rx);
    // same art as assets/app.ico (taskbar/exe) — decoded once at startup
    let window_icon = (|| {
        let img = image::load_from_memory(include_bytes!("../assets/app.png"))
            .ok()?
            .to_rgba8();
        let (w, h) = img.dimensions();
        Some(eframe::egui::IconData {
            width: w,
            height: h,
            rgba: img.into_raw(),
        })
    })();
    let mut vp = eframe::egui::ViewportBuilder::default()
        .with_inner_size([1180.0, 760.0])
        .with_min_inner_size([860.0, 560.0])
        // at 200% display scaling 1180 logical px overflows a 1080p screen;
        // without this the window's right edge hangs off-display
        .with_clamp_size_to_monitor_size(true)
        .with_title(APP_NAME);
    if let Some(icon) = window_icon {
        vp = vp.with_icon(icon);
    }
    let opts = eframe::NativeOptions {
        viewport: vp,
        ..Default::default()
    };
    let run = eframe::run_native(
        "simple-coding-agent",
        opts,
        Box::new(move |cc| {
            app::setup_fonts(&cc.egui_ctx);
            // The saved theme goes on before the first frame: a window that
            // opens dark and turns light a moment later is a flicker the user
            // pays for on every restart.
            app::apply_theme(&cc.egui_ctx, &app::load_look().theme);
            // egui ships a built-in quit binding — `Modifiers::COMMAND` + `Q`,
            // which reads as Ctrl+Q on Windows and Linux — and `Context::end_pass`
            // turns a match into `ViewportCommand::Close` on the root viewport.
            // Nothing here asks for it, and a window that closes on a stray
            // keystroke takes whatever turn is running with it, so the list is
            // emptied before the first frame.
            cc.egui_ctx.options_mut(|o| o.quit_shortcuts.clear());
            egui_extras::install_image_loaders(&cc.egui_ctx);
            cc.egui_ctx
                .add_bytes_loader(Arc::new(DataUriLoader::default()));
            // SCA_SHOT=<path>: grab the real GPU frame and keep it. External
            // captures of this window are worthless (PrintWindow/CopyFromScreen
            // return a white or black client area while the UI draws fine under
            // MPO), so the only honest screenshot comes from egui itself.
            //
            // Three repaints first: frames 1 and 2 are still the startup state
            // with no session open, so grabbing the first frame shows an empty
            // window and reads as a broken UI. Repaints are requested because
            // `request_repaint_after` would not otherwise advance frames here
            // (the app draws on demand and idles between requests), and the
            // shot is requested only after they have been served.
            if let Ok(shot) = std::env::var("SCA_SHOT") {
                let ctx = cc.egui_ctx.clone();
                std::thread::spawn(move || {
                    for _ in 0..3 {
                        ctx.request_repaint();
                        std::thread::sleep(std::time::Duration::from_millis(600));
                    }
                    let path = shot.clone();
                    ctx.request_screenshot(move |img| {
                        // ColorImage -> RGBA8 -> PNG. Format comes from the
                        // extension. A failure is reported, never swallowed: a
                        // missing file is honest, a broken one reads as a
                        // rendering bug in the app.
                        let rgba = img.as_raw().to_vec();
                        let out = image::RgbaImage::from_raw(
                            img.width() as u32,
                            img.height() as u32,
                            rgba,
                        )
                        .ok_or_else(|| std::io::Error::other("unexpected image size"))
                        .and_then(|im| {
                            // `as_raw` is premultiplied; a screenshot is opaque
                            // everywhere, so the bytes are already plain RGBA.
                            if let Some(p) = std::path::Path::new(&path).parent() {
                                let _ = std::fs::create_dir_all(p);
                            }
                            im.save(&path)
                                .map_err(|e| std::io::Error::other(e.to_string()))
                        });
                        match out {
                            Ok(()) => eprintln!("SCA_SHOT: wrote {path}"),
                            Err(e) => eprintln!("SCA_SHOT: could not write {path}: {e}"),
                        }
                    });
                    ctx.request_repaint();
                });
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"));
    // Closing the window used to end a running turn without a trace: the daemon
    // dies with the process, so nothing could report the break later. Do it on
    // the way out, before anything else can stop the process.
    let aborted = daemon.abort_running_turns("the window was closed while the turn was running");
    if !aborted.is_empty() {
        eprintln!(
            "shutdown: interrupted {} running turn(s), noted in their history",
            aborted.len()
        );
    }
    // …and take the published state with us: a restart asked for after this
    // moment must not be refused by turns that no longer exist. No window is
    // showing anything any more, so the open session goes out with it.
    publish_running(&daemon, None);

    match run {
        Ok(()) => {
            // Clean end: it closes the bracket in the log AND drops
            // `SCA_CRASH_LOG.md`, because a backtrace of a crash the app has
            // already survived again gets read as the cause of the latest
            // silence.
            lifecycle.finish(Some(lifecycle::Ending::Clean));
            Ok(())
        }
        Err(e) => {
            // Not a clean window close either: record it, so an unbracketed
            // `start` really means "the process did not reach its end".
            lifecycle.abort(&format!("run_native failed: {e}"));
            Err(e)
        }
    }
}

/// The commit this binary was built from, stamped in by `build.rs` — and
/// `unknown` where git was not there to answer. It rides the lifecycle `start`
/// line, so a crash log names the version that crashed without anyone having
/// to remember which artifact was copied where.
const GIT_STAMP: &str = match option_env!("SCA_GIT_STAMP") {
    Some(s) => s,
    None => "unknown",
};

/// mtime of the running binary plus the built-in commit stamp, to name the
/// build in the lifecycle log (the file name alone does not say whether this
/// was the build you just made, and on another machine it says even less).
fn build_stamp() -> String {
    let mtime = std::env::current_exe()
        .ok()
        .and_then(|p| p.metadata().ok())
        .and_then(|m| m.modified().ok())
        .map(|t| {
            chrono::DateTime::<chrono::Local>::from(t)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| "?".to_string());
    format!("{mtime} {GIT_STAMP}")
}
