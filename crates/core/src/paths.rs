//! Product paths: the single user-visible data directory and its migration.

use std::path::PathBuf;

/// `~/.simple-coding-agent` — database, global memory, global skills.
/// Under `cfg(test)` a thread-local override (see `test_support`) can point it
/// at a scratch dir, so a test that writes notes never touches the real `~`.
pub fn data_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(p) = test_support::data_dir_override() {
        return p;
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".simple-coding-agent")
}

/// Per-project data lives under `projects/<key>` — memory notes and skills
/// that belong to a PROJECT (a git repository) rather than to one checkout of
/// it. The key is the directory name plus a hash of the full path, so two
/// checkouts called `backend` never share notes, and a worktree and its main
/// checkout — the same project — always land on the same key.
pub fn project_data_dir(root: &std::path::Path) -> PathBuf {
    data_dir().join("projects").join(project_key(root))
}

/// The filesystem-safe key for one project directory: its name (sanitised, so
/// it can never be `.` or `..`) plus twelve hex digits of an FNV-1a hash of
/// the path with ONE separator style, lowercased on a case-insensitive host
/// (Windows), where the same directory must keep one key. Stable across runs:
/// the notes a session writes today are the ones tomorrow's session reads.
pub fn project_key(root: &std::path::Path) -> String {
    let flat: std::path::PathBuf = root.components().collect();
    // On a case-insensitive host (Windows) the same directory can be spelled
    // `C:\a\b` or `c:/A/B`, so the hashed path is folded to lowercase; on a
    // case-sensitive host those are two different directories and must stay
    // two keys, so the path is hashed exactly as written.
    let s = flat.to_string_lossy().to_string();
    let s = if cfg!(windows) { s.to_lowercase() } else { s };
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    // Fold the display name with the path on a case-insensitive host, so
    // `BACKEND` and `backend` are one project there too.
    let raw = root.file_name().map(|n| n.to_string_lossy().to_string());
    let raw = raw.as_deref().unwrap_or("");
    let raw = if cfg!(windows) {
        raw.to_lowercase()
    } else {
        raw.to_string()
    };
    let mut name: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    // A name made only of dots would escape its directory; never let one out.
    let trimmed = name.trim_matches('.').to_string();
    if !trimmed.is_empty() {
        name = trimmed;
    }
    if name.is_empty() {
        name.push_str("project");
    }
    format!("{name}-{h:012x}")
}

/// Project-scoped dot-dir inside a session cwd (skills, …).
pub fn project_dir(cwd: &std::path::Path) -> PathBuf {
    cwd.join(".simple-coding-agent")
}

/// Move the legacy `~/.myharness` dir onto the new name once, on startup.
/// Called before anything opens the database.
pub fn migrate_legacy_dir() {
    let Some(home) = dirs::home_dir() else { return };
    let old = home.join(".myharness");
    let new = data_dir();
    if old.exists() && !new.exists() {
        std::fs::rename(&old, &new).ok();
    }
}

/// Test seam: point `data_dir` at a scratch directory for the duration of one
/// test. Thread-local because `cargo test` runs tests on many threads at once
/// and a process-wide override would move every other test's data dir with it.
#[cfg(test)]
pub(crate) mod test_support {
    use std::cell::RefCell;

    thread_local! {
        static OVERRIDE: RefCell<Option<std::path::PathBuf>> =
            const { RefCell::new(None) };
    }

    /// Set (or clear, with `None`) the data-dir override for this thread.
    pub(crate) fn set_data_dir(path: Option<std::path::PathBuf>) {
        OVERRIDE.with(|o| *o.borrow_mut() = path);
    }

    pub(crate) fn data_dir_override() -> Option<std::path::PathBuf> {
        OVERRIDE.with(|o| o.borrow().clone())
    }
}
