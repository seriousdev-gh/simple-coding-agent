use std::path::{Path, PathBuf};

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub path: String,
    /// "project" wins over "global" for the same name.
    pub scope: &'static str,
}

/// Scanned in order, so a later dir wins on a name collision: global skills
/// first, then the checkout's `.simple-coding-agent/skills`, then the PROJECT
/// store `~/.simple-coding-agent/projects/<key>/skills`. The project store is
/// keyed by the git repository the cwd belongs to (a worktree and its main
/// checkout share one key), so a skill written from any checkout of the same
/// repository is the same skill — kept beside the settings, not in the repo.
fn skills_dirs(cwd: &Path) -> Vec<(PathBuf, &'static str)> {
    let mut dirs = vec![
        (crate::paths::data_dir().join("skills"), "global"),
        (crate::paths::project_dir(cwd).join("skills"), "project"),
    ];
    if let Some(root) = crate::git::project_root(&cwd.to_string_lossy()) {
        dirs.push((
            crate::paths::project_data_dir(&root).join("skills"),
            "project",
        ));
    }
    dirs
}

/// Scan skill dirs for `<dir>/<skill>/SKILL.md`, parse `name:` / `description:`
/// frontmatter. Project skills override global skills with the same name.
pub fn discover_skills(cwd: &Path) -> Vec<SkillInfo> {
    let mut by_name: std::collections::BTreeMap<String, SkillInfo> = Default::default();
    for (dir, scope) in skills_dirs(cwd) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let skill_md = entry.path().join("SKILL.md");
            let Ok(text) = std::fs::read_to_string(&skill_md) else {
                continue;
            };
            let dir_name = entry.file_name().to_string_lossy().to_string();
            let (name, description) = parse_frontmatter(&text, &dir_name);
            by_name.insert(
                name.clone(),
                SkillInfo {
                    name,
                    description,
                    path: skill_md.display().to_string(),
                    scope,
                },
            );
        }
    }
    by_name.into_values().collect()
}

/// Read the two frontmatter keys this harness needs. The value may sit on the
/// same line, in a folded or literal block (`>` / `|`, with or without a
/// chomping `-` or `+`), or in plain indented continuation: real `SKILL.md`
/// files use all three, and upstream `rust-skills` writes `description: >` with
/// the prose indented under it — reading only what followed the colon injected
/// ">" as the entire description, i.e. a skill whose one-line summary in the
/// prompt says nothing about when to use it.
///
/// Whatever YAML style was used, the result is ONE line: `skills_section`
/// renders each description as a bullet, and an embedded newline there would
/// split the list item from its skill path.
pub(crate) fn parse_frontmatter(text: &str, fallback_name: &str) -> (String, String) {
    let mut name = String::new();
    let mut description = String::new();
    let Some(body) = text
        .strip_prefix("---")
        .and_then(|rest| rest.split_once("\n---"))
        .map(|(body, _)| body)
    else {
        return (fallback_name.to_string(), String::new());
    };

    let lines: Vec<&str> = body.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        // An indented line belongs to a nested block (`metadata:` and the keys
        // under it), so it is never a key of this document — and never a value
        // of a key we did not read.
        if line.is_empty() || line.starts_with([' ', '\t']) {
            continue;
        }
        let Some((key, head)) = line.split_once(':') else {
            continue;
        };
        if key != "name" && key != "description" {
            continue;
        }
        // The indicator is syntax, never part of the value; chomping is
        // invisible once the value is one line anyway.
        let head = head.trim();
        let mut value = String::new();
        if !matches!(head, ">" | ">-" | ">+" | "|" | "|-" | "|+") {
            value.push_str(head);
        }
        while i < lines.len() && lines[i].starts_with([' ', '\t']) {
            let cont = lines[i].trim();
            i += 1;
            if !value.is_empty() && !cont.is_empty() {
                value.push(' ');
            }
            value.push_str(cont);
        }
        let value = one_line(&value);
        if key == "name" {
            name = value;
        } else {
            description = value;
        }
    }

    if name.is_empty() {
        name = fallback_name.to_string();
    }
    (name, description)
}

/// Collapse every run of whitespace to a single space and drop the quotes a
/// YAML scalar may wear.
fn one_line(s: &str) -> String {
    let joined = s.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.trim_matches(['"', '\'']).to_string()
}

/// Assemble the `# Skills` prompt section, or None when no skills exist.
pub fn skills_section(cwd: &Path) -> Option<String> {
    let skills = discover_skills(cwd);
    if skills.is_empty() {
        return None;
    }
    let mut s = String::from(
        "# Skills\n\
         Reusable procedures are available. When a skill clearly matches the\n\
         current task, read its SKILL.md with the read tool and follow it.\n\
         When a task teaches you a reusable procedure, save it as one:\n\
         `<skills-dir>/<name>/SKILL.md` with `name`/`description` frontmatter,\n\
         in the global directory, this checkout's `.simple-coding-agent/skills`,\n\
         or the project store — the list below shows where every existing\n\
         skill lives.\n\n",
    );
    for sk in skills {
        s.push_str(&format!(
            "- **{}** ({}): {}\n  `{}`\n",
            sk.name, sk.scope, sk.description, sk.path
        ));
    }
    Some(s)
}

#[cfg(test)]
mod tests;
