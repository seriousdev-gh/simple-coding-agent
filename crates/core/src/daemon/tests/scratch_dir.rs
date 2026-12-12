//! A session created with no cwd gets its scratch dir under the user's data
//! dir, named after the session — not under the system temp dir, which can be
//! cleaned while the session is alive and would silently delete the session's
//! working directory under it.

use super::*;

#[tokio::test]
async fn a_session_without_a_cwd_gets_its_dir_under_the_data_dir() {
    let scratch = std::env::temp_dir().join(format!("sca-scratch-{}", Uuid::new_v4()));
    crate::paths::test_support::set_data_dir(Some(scratch.clone()));
    let h = harness();
    let s = h.daemon.create_session(None, None, None).await.unwrap();
    crate::paths::test_support::set_data_dir(None);
    let expected = scratch.join("tmp").join(s.id.to_string());
    assert_eq!(
        std::path::Path::new(&s.cwd),
        expected.as_path(),
        "the scratch dir must be <data_dir>/tmp/<session id>"
    );
    assert!(expected.is_dir(), "the scratch dir must exist");
    std::fs::remove_dir_all(&scratch).ok();
}
