use super::*;

/// A typo in this constant is caught by nothing else on this machine: it just
/// silently brings the desktop windows back.
#[cfg(windows)]
#[test]
fn the_flag_is_create_no_window() {
    assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
}

/// The wrapper may only add a creation flag — program, argv and working
/// directory stay exactly as the caller set them.
#[test]
fn wrapping_keeps_the_rest_of_the_command() {
    let mut cmd = std::process::Command::new("bash");
    cmd.arg("-lc").arg("true").current_dir("crates");
    let cmd = cmd.no_window();
    assert_eq!(cmd.get_program(), std::ffi::OsStr::new("bash"));
    let args: Vec<_> = cmd.get_args().collect();
    assert_eq!(
        args,
        vec![std::ffi::OsStr::new("-lc"), std::ffi::OsStr::new("true")]
    );
    let dir = cmd
        .get_current_dir()
        .expect("the working directory survives the wrapper");
    assert_eq!(dir.file_name(), Some(std::ffi::OsStr::new("crates")));
}
