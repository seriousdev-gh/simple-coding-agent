//! Hashline edit mode: position-addressed patches with content-hash
//! anchors — a faithful subset of oh-my-pi's `edit` hashline engine.
//!
//! `read` output carries a `[path#TAG]` header plus `N: TEXT` rows; the
//! edit payload addresses ORIGINAL line numbers under that tag, so the
//! model never retypes old content. The tag is a fingerprint of the file
//! at read time: edits built against a superseded snapshot are rejected
//! (with the current tag) instead of landing at shifted offsets.
//!
//! Deliberate scope cuts vs the reference engine: no `N*` tree-sitter block
//! anchors (no AST here), no stale-tag recovery remap. A stale tag is a hard
//! reject whose only remedy is a re-read — one extra round trip, never a
//! silent rescue.
//!
//! A tag binds a SNAPSHOT, it does not prove the file was READ. `read` shows a
//! file or a window of it, `grep` shows only the lines that matched, so grep
//! can hand out a tag for content nobody has seen: a patch may therefore only
//! replace, cut or delete lines that were actually shown (see [`EditState::
//! unseen`]). Patching by remembered line numbers is the exact mistake the
//! anchor exists to stop, and here it is refused rather than repaired.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

/// Cross-call edit state shared by `read` and `edit`.
#[derive(Debug, Default)]
pub struct EditState {
    /// 0 = replace mode (default), 1 = hashline.
    mode: AtomicU8,
    /// Tags this session produced for each path (read or edit): a tag the
    /// model can only have seen from us. Distinguishes "file changed"
    /// from "tag invented".
    tags: Mutex<HashMap<PathBuf, Vec<String>>>,
    /// Which lines of each (path, tag) the model was actually SHOWN: a whole
    /// file, a window, or only the lines grep printed.
    shown: Mutex<HashMap<(PathBuf, String), Snapshot>>,
    /// Named CUT registers, session-scoped (pasteable across tool calls).
    regs: Mutex<HashMap<String, Vec<String>>>,
}

/// What of one snapshot of one file reached the model.
#[derive(Debug, Default)]
struct Snapshot {
    /// The whole file was printed, so any line may be patched.
    whole: bool,
    /// Line numbers printed under this tag (1-based).
    lines: BTreeSet<usize>,
}

impl EditState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn hashline_on(&self) -> bool {
        self.mode.load(Ordering::Relaxed) == 1
    }

    pub fn set_hashline(&self, on: bool) {
        self.mode.store(on as u8, Ordering::Relaxed);
    }

    /// Compute the tag for `text`, remember it as shown-to-the-model, and
    /// render the section header `read` must emit.
    pub fn note_read(&self, path: &Path, text: &str) -> String {
        let tag = file_hash(text);
        self.remember(path, &tag);
        format!("[{}#{}]", path.display(), tag)
    }

    /// Record what a `read` printed of `path` under `tag`: the whole file, or
    /// the window it put on screen. Also remembers the tag as shown, so the
    /// header the model copied is a tag we handed out.
    pub fn note_view(
        &self,
        path: &Path,
        tag: &str,
        whole: bool,
        shown: impl Iterator<Item = usize>,
    ) {
        self.remember(path, tag);
        let mut g = self.shown.lock().unwrap();
        let e = g.entry((path.to_path_buf(), tag.to_string())).or_default();
        if whole {
            e.whole = true;
        } else {
            e.lines.extend(shown);
        }
    }

    /// Record the lines a `grep` result printed for `path` under `tag`: the tag
    /// is real and patchable, but only these lines were ever shown.
    pub fn note_matches(&self, path: &Path, tag: &str, lines: &[usize]) {
        self.remember(path, tag);
        let mut g = self.shown.lock().unwrap();
        let e = g.entry((path.to_path_buf(), tag.to_string())).or_default();
        e.lines.extend(lines.iter().copied());
    }

    /// First line of `a..=b` that was never shown under `tag`. `None` means
    /// allowed: either the whole file was shown, or there is no record at all —
    /// a tag the `edit` tool handed out after its own patch — and refusing
    /// those would break the round trip the anchor exists to enable.
    fn unseen(&self, path: &Path, tag: &str, a: usize, b: usize) -> Option<usize> {
        let g = self.shown.lock().unwrap();
        let snap = g.get(&(path.to_path_buf(), tag.to_string()))?;
        if snap.whole {
            return None;
        }
        (a..=b).find(|l| !snap.lines.contains(l))
    }

    /// Whether this snapshot was never shown IN FULL. `REM` and `MV` ask for
    /// that: a tag from grep, from a read window, or from the preview an `edit`
    /// result prints is a tag over a file nobody has read, and taking the file
    /// away on that basis is the same mistake at file scale.
    ///
    /// A tag with no record at all is refused too. It used to be allowed, because
    /// the tag an `edit` handed out afterwards carried no record and refusing it
    /// would have broken the round trip - but the result of an edit is a 24-line
    /// WINDOW, and recording it as one (see `note_view` at the write site) means
    /// an absent record now says "nothing of this was ever shown".
    /// 2026-12-01: with the old reading, a stray `REM` for an 11 599 line source
    /// file rode in on the tag of an unrelated edit's preview and only a stale tag
    /// stopped it.
    fn not_wholly_seen(&self, path: &Path, tag: &str) -> bool {
        !self
            .shown
            .lock()
            .unwrap()
            .get(&(path.to_path_buf(), tag.to_string()))
            .is_some_and(|s| s.whole)
    }

    pub(crate) fn remember(&self, path: &Path, tag: &str) {
        let mut g = self.tags.lock().unwrap();
        let v = g.entry(path.to_path_buf()).or_default();
        if v.last().map(String::as_str) != Some(tag) {
            v.push(tag.to_string());
            v.drain(..v.len().saturating_sub(16));
        }
    }

    fn known(&self, path: &Path, tag: &str) -> bool {
        self.tags
            .lock()
            .unwrap()
            .get(path)
            .is_some_and(|v| v.iter().any(|t| t == tag))
    }

    fn take_reg(&self, name: &str) -> Option<Vec<String>> {
        self.regs.lock().unwrap().get(name).cloned()
    }

    fn put_reg(&self, name: &str, lines: &[String]) {
        self.regs
            .lock()
            .unwrap()
            .insert(name.to_string(), lines.to_vec());
    }
}

/// xxhash32 (seed 0) over the text with per-line trailing space/tab/CR
/// stripped: cosmetic whitespace churn must not change the tag.
pub fn file_hash(text: &str) -> String {
    let mut fed = Vec::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let core = line.strip_suffix('\n').unwrap_or(line);
        fed.extend_from_slice(core.trim_end_matches([' ', '\t', '\r']).as_bytes());
        fed.push(b'\n');
    }
    // 4 hex chars (reference HL_FILE_HASH_LENGTH): fold 32-bit to 16.
    let h = xxhash_rust::xxh32::xxh32(&fed, 0);
    format!("{:04X}", ((h >> 16) ^ h) as u16)
}

/// A line endpoint: literal number or `$` (last line).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sel(Option<usize>); // None = `$`

#[derive(Debug, Clone, PartialEq, Eq)]
enum Op {
    /// Replace lines a..=b with body (empty body = delete range).
    Put { a: Sel, b: Sel, body: Vec<String> },
    /// Replace lines a..=b with a register's content.
    PutReg { a: Sel, b: Sel, reg: Option<String> },
    /// Insert body before/after line a (End = append after last line).
    Ins { anchor: Anchor, body: Vec<String> },
    /// Insert a register before/after line a.
    InsReg { anchor: Anchor, reg: Option<String> },
    /// Delete a..=b into a register (None = anonymous last-cut register).
    Cut { a: Sel, b: Sel, reg: Option<String> },
    /// Delete the file.
    Rem,
    /// Write result to a new path and remove the original.
    Mv(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Anchor {
    Before(usize),
    After(usize),
    End,
}

#[derive(Debug)]
pub struct Section {
    raw_path: String,
    tag: String,
    ops: Vec<Op>,
}

/// Parse one patch payload into sections. `Err` carries model-facing
/// wording (grammar reminder included) prefixed with the 1-based line of
/// the patch it came from. Blank rows are separators, never content: they
/// are skipped, because a model writing one naturally costs a whole patch
/// when refused.
pub fn parse_patch(input: &str) -> Result<Vec<Section>, String> {
    let mut sections: Vec<Section> = Vec::new();
    // Index of the open body-taking PUT's section (body rows attach there).
    let mut open_put: Option<usize> = None;

    for (idx, raw) in input.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        let ln = idx + 1;
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with("*** Begin Patch") || line.starts_with("*** End Patch") {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            let Some(close) = rest.rfind(']') else {
                return Err(format!("patch line {ln}: bad section header: {line}"));
            };
            let inner = &rest[..close];
            let Some((path, tag)) = inner.rsplit_once('#') else {
                return Err(format!(
                    "patch line {ln}: section header needs a #TAG: {line}"
                ));
            };
            if tag.len() != 4 || !tag.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!(
                    "patch line {ln}: bad tag #{tag}: copy the 4-hex #TAG from the file's [path#TAG] header verbatim"
                ));
            }
            open_put = None;
            sections.push(Section {
                raw_path: path.to_string(),
                tag: tag.to_uppercase(),
                ops: Vec::new(),
            });
            continue;
        }
        if sections.is_empty() {
            return Err(format!(
                "patch line {ln}: line outside any [path#TAG] section: {line}\n\
                 each section starts with the file's [path#TAG] header copied from read"
            ));
        }
        let si = sections.len() - 1;

        // literal body row (only meaningful right after a `PUT ...:`)
        if let Some(body) = line.strip_prefix('+') {
            if open_put != Some(si) {
                return Err(format!(
                    "patch line {ln}: '+' content row with no open 'PUT ...:' section: {line}"
                ));
            }
            push_body(&mut sections[si].ops, body.to_string());
            continue;
        }

        if let Some(rest) = line.strip_prefix("PUT ") {
            let (target, reg, has_colon) =
                split_target(rest).map_err(|e| format!("patch line {ln}: {e}"))?;
            let op = match target {
                Tgt::Range(a, b) => {
                    if has_colon {
                        if reg.is_some() {
                            return Err("PUT range with a register takes no ':' body".into());
                        }
                        Op::Put {
                            a,
                            b,
                            body: Vec::new(),
                        }
                    } else {
                        Op::PutReg { a, b, reg }
                    }
                }
                Tgt::Before(n) => {
                    if has_colon {
                        if reg.is_some() {
                            return Err("PUT <N with a register takes no ':' body".into());
                        }
                        Op::Ins {
                            anchor: Anchor::Before(n),
                            body: Vec::new(),
                        }
                    } else {
                        Op::InsReg {
                            anchor: Anchor::Before(n),
                            reg,
                        }
                    }
                }
                Tgt::After(n) => {
                    if has_colon {
                        if reg.is_some() {
                            return Err("PUT >N with a register takes no ':' body".into());
                        }
                        Op::Ins {
                            anchor: Anchor::After(n),
                            body: Vec::new(),
                        }
                    } else {
                        Op::InsReg {
                            anchor: Anchor::After(n),
                            reg,
                        }
                    }
                }
                Tgt::End => {
                    if has_colon {
                        if reg.is_some() {
                            return Err("PUT >$ with a register takes no ':' body".into());
                        }
                        Op::Ins {
                            anchor: Anchor::End,
                            body: Vec::new(),
                        }
                    } else {
                        Op::InsReg {
                            anchor: Anchor::End,
                            reg,
                        }
                    }
                }
            };
            let takes_body = matches!(op, Op::Put { .. } | Op::Ins { .. });
            sections[si].ops.push(op);
            open_put = takes_body.then_some(si);
            continue;
        }
        if let Some(rest) = line.strip_prefix("CUT ") {
            open_put = None;
            let (target, reg, has_colon) =
                split_target(rest).map_err(|e| format!("patch line {ln}: {e}"))?;
            if has_colon {
                return Err(format!("patch line {ln}: CUT takes no ':' body"));
            }
            match target {
                Tgt::Range(a, b) => sections[si].ops.push(Op::Cut { a, b, reg }),
                _ => {
                    return Err(format!(
                        "patch line {ln}: CUT needs a line range: CUT N.=M [@reg]"
                    ));
                }
            }
            continue;
        }
        if line.trim() == "REM" {
            open_put = None;
            sections[si].ops.push(Op::Rem);
            continue;
        }
        if let Some(rest) = line.strip_prefix("MV ") {
            open_put = None;
            let dest = rest.trim().trim_matches('"').trim().to_string();
            if dest.is_empty() {
                return Err(format!("patch line {ln}: MV needs a destination path"));
            }
            sections[si].ops.push(Op::Mv(dest));
            continue;
        }
        return Err(format!(
            "patch line {ln}: unrecognized patch line: {line}\n\
             expected PUT/CUT/REM/MV, a '+' body row, or a [path#TAG] header"
        ));
    }
    if sections.is_empty() {
        return Err("empty patch: start with a [path#TAG] header copied from read".into());
    }
    Ok(sections)
}

/// borrow helper: mutate the open PUT body
fn push_body(ops: &mut [Op], line: String) {
    for op in ops.iter_mut().rev() {
        match op {
            Op::Put { body, .. } | Op::Ins { body, .. } => {
                body.push(line);
                return;
            }
            _ => continue,
        }
    }
}

enum Tgt {
    Range(Sel, Sel),
    Before(usize),
    After(usize),
    End,
}

fn parse_sel(s: &str) -> Result<Sel, String> {
    if s == "$" {
        return Ok(Sel(None));
    }
    s.parse::<usize>().map(|v| Sel(Some(v))).map_err(|_| {
        format!(
            "bad line number {s:?} — a target is one of: PUT N.=M: (replace a range), \
                 PUT N: (replace one line), PUT <N: / PUT >N: (insert around line N), \
                 PUT >$: (append). Ranges join with '.=', not '..' or ':'"
        )
    })
}

/// `3.=7:` / `<2:` / `>$:` / `3.=7 @reg` -> (target, register, has-colon)
fn split_target(rest: &str) -> Result<(Tgt, Option<String>, bool), String> {
    let rest = rest.trim();
    let (head, has_colon) = match rest.strip_suffix(':') {
        Some(h) => (h.trim_end(), true),
        None => (rest, false),
    };
    let (target_txt, reg) = match head.split_once('@') {
        Some((t, r)) => {
            let r = r.trim();
            if r.is_empty() {
                return Err("@ register name missing".into());
            }
            (t.trim(), Some(r.to_string()))
        }
        None => (head, None),
    };
    if has_colon && reg.is_some() {
        return Err("a register PUT pastes a register — drop the ':' (no inline body)".into());
    }
    let tgt = if let Some(tail) = target_txt.strip_prefix("<") {
        Tgt::Before(parse_sel(tail.trim())?.0.ok_or("'<N' cannot anchor at $")?)
    } else if let Some(tail) = target_txt.strip_prefix(">") {
        let t = tail.trim();
        if t == "$" {
            Tgt::End
        } else {
            Tgt::After(parse_sel(t)?.0.ok_or("'>N' cannot anchor at $; use >$")?)
        }
    } else {
        let (a, b) = match target_txt.split_once(".=") {
            Some((a, b)) => (parse_sel(a.trim())?, parse_sel(b.trim())?),
            None => {
                let a = parse_sel(target_txt)?;
                (a, a)
            }
        };
        Tgt::Range(a, b)
    };
    Ok((tgt, reg, has_colon))
}

/// Resolve a register paste: batch (earlier in this patch) wins over the
/// session store; no name = the most recent anonymous CUT.
fn reg_content(
    reg: &Option<String>,
    anon: &[String],
    batch: &HashMap<String, Vec<String>>,
    st: &EditState,
) -> Result<Vec<String>, String> {
    match reg {
        None => Ok(anon.to_vec()),
        Some(name) => batch
            .get(name)
            .cloned()
            .or_else(|| st.take_reg(name))
            .ok_or_else(|| format!("register @{name} is empty or unknown (CUT into it first)")),
    }
}

/// Apply a whole patch atomically. Returns one report line per section
/// (new header + numbered change preview) on success.
pub fn apply_patch(sections: &[Section], cwd: &Path, st: &EditState) -> Result<String, String> {
    struct FileJob {
        path: PathBuf,
        orig: String,
        crlf: bool,
        lines: Vec<String>, // working lines (no trailing empty)
        rem: bool,
        mv_dest: Option<String>,
    }
    let mut jobs: Vec<FileJob> = Vec::new();
    // registers live for the whole patch (program order across sections)
    let mut anon_reg: Vec<String> = Vec::new();
    let mut batch_named: HashMap<String, Vec<String>> = HashMap::new();
    let mut pending_reg_writes: Vec<(String, Vec<String>)> = Vec::new();
    let mut reports: Vec<String> = Vec::new();

    for sec in sections {
        if sec.raw_path.trim().is_empty() {
            return Err(
                "section path is empty: [path#TAG] needs the file's path copied from read".into(),
            );
        }
        let path = resolve_in(cwd, &sec.raw_path);
        let jx = match jobs.iter().position(|j| j.path == path) {
            Some(i) => i,
            None => {
                let orig = std::fs::read_to_string(&path)
                    .map_err(|e| super::file_err("read", &path, &e))?;
                let crlf = orig.contains("\r\n");
                let lf = strip_bom(&orig).replace("\r\n", "\n");
                let had_final_nl = lf.ends_with('\n');
                let mut lines: Vec<String> = lf.split('\n').map(str::to_string).collect();
                if had_final_nl {
                    lines.pop();
                }
                // Tag gate (first touch only; later sections re-use ours).
                let cur_tag = file_hash(&lf);
                if sec.tag != cur_tag {
                    let known = st.known(&path, &sec.tag);
                    return Err(if known {
                        format!(
                            "{}: file changed between read and edit (section bound to #{}, file now #{cur_tag}). Re-read and rebuild the patch.",
                            path.display(),
                            sec.tag
                        )
                    } else {
                        format!(
                            "{}: tag #{} is not from this session (file is #{cur_tag}). Read the file first and copy its header.",
                            path.display(),
                            sec.tag
                        )
                    });
                }
                jobs.push(FileJob {
                    path,
                    orig: lf.clone(),
                    crlf,
                    lines,
                    rem: false,
                    mv_dest: None,
                });
                jobs.len() - 1
            }
        };

        // validate ops against the CURRENT working lines (all numbers in
        // the patch address these; edits are staged then built in one pass,
        // so no splice ever shifts another op's anchor)
        {
            let n = jobs[jx].lines.len();
            let mut touched: Vec<(usize, usize)> = Vec::new();
            for op in &sec.ops {
                let sel = |sl: Sel| -> usize { sl.0.unwrap_or(n.max(1)) };
                match *op {
                    Op::Put { a, b, .. } | Op::PutReg { a, b, .. } | Op::Cut { a, b, .. } => {
                        let (x, y) = (sel(a), sel(b));
                        if x == 0 || y < x || y > n {
                            return Err(format!(
                                "{}: range {x}.={y} outside file (1..={n}) or empty",
                                jobs[jx].path.display()
                            ));
                        }
                        // The tag says the file is unchanged; this says the
                        // model was shown the lines it is about to destroy.
                        if let Some(line) = st.unseen(&jobs[jx].path, &sec.tag, x, y) {
                            return Err(format!(
                                "{}: line {line} of the range was never shown to you under #{} — this tag came from a partial view (grep prints matched lines only, a ranged read prints its window). Read that part of the file, then rebuild the patch.",
                                jobs[jx].path.display(),
                                sec.tag
                            ));
                        }
                        for (u, v) in &touched {
                            if x <= *v && *u <= y {
                                return Err(format!(
                                    "{}: overlapping ranges {x}..={y} and {u}..={v}",
                                    jobs[jx].path.display()
                                ));
                            }
                        }
                        touched.push((x, y));
                    }
                    Op::Ins { anchor, .. } | Op::InsReg { anchor, .. } => match anchor {
                        Anchor::Before(k) | Anchor::After(k) => {
                            if k == 0 || k > n {
                                return Err(format!(
                                    "{}: anchor line {k} outside file (1..={n})",
                                    jobs[jx].path.display()
                                ));
                            }
                        }
                        Anchor::End => {}
                    },
                    Op::Rem => {
                        if st.not_wholly_seen(&jobs[jx].path, &sec.tag) {
                            return Err(format!(
                                "{}: REM needs a full view of the file (this tag came from grep, from a window, or from the preview an edit printed). Read it first.",
                                jobs[jx].path.display()
                            ));
                        }
                    }
                    Op::Mv(ref dest) => {
                        // Renaming takes the file away from where it was exactly
                        // like deleting it, so it asks for the same view.
                        if st.not_wholly_seen(&jobs[jx].path, &sec.tag) {
                            return Err(format!(
                                "{}: MV needs a full view of the file (this tag came from grep, from a window, or from the preview an edit printed). Read it first.",
                                jobs[jx].path.display()
                            ));
                        }
                        // And a rename onto an existing path would destroy THAT
                        // file, which this patch never mentions and nobody read -
                        // refused here, before any file of the patch is written.
                        let dest = resolve_in(cwd, dest.as_str());
                        if dest != jobs[jx].path && dest.exists() {
                            return Err(format!(
                                "{}: MV target {} already exists (a rename would overwrite it)",
                                jobs[jx].path.display(),
                                dest.display()
                            ));
                        }
                    }
                }
            }
        }

        // resolve ops (registers in program order) into staged actions
        #[derive(Clone)]
        enum Act {
            Replace {
                a: usize,
                b: usize,
                body: Vec<String>,
            },
            Delete {
                a: usize,
                b: usize,
            },
            Ins {
                k: usize,
                before: bool,
                body: Vec<String>,
            },
            Append(Vec<String>),
        }
        let mut acts: Vec<Act> = Vec::new();
        for op in sec.ops.clone() {
            let n = jobs[jx].lines.len();
            let sel = |sl: Sel| -> usize { sl.0.unwrap_or(n.max(1)) };
            match op {
                Op::Cut { a, b, reg } => {
                    let (x, y) = (sel(a), sel(b));
                    let cut = jobs[jx].lines[x - 1..y].to_vec();
                    match reg {
                        Some(name) => {
                            batch_named.insert(name.clone(), cut.clone());
                            pending_reg_writes.push((name, cut));
                        }
                        None => anon_reg = cut.clone(),
                    }
                    acts.push(Act::Delete { a: x, b: y });
                }
                Op::Put { a, b, body } => acts.push(Act::Replace {
                    a: sel(a),
                    b: sel(b),
                    body,
                }),
                Op::PutReg { a, b, reg } => acts.push(Act::Replace {
                    a: sel(a),
                    b: sel(b),
                    body: reg_content(&reg, &anon_reg, &batch_named, st)?,
                }),
                Op::Ins { anchor, body } => match anchor {
                    Anchor::Before(k) => acts.push(Act::Ins {
                        k,
                        before: true,
                        body,
                    }),
                    Anchor::After(k) => acts.push(Act::Ins {
                        k,
                        before: false,
                        body,
                    }),
                    Anchor::End => acts.push(Act::Append(body)),
                },
                Op::InsReg { anchor, reg } => {
                    let body = reg_content(&reg, &anon_reg, &batch_named, st)?;
                    match anchor {
                        Anchor::Before(k) => acts.push(Act::Ins {
                            k,
                            before: true,
                            body,
                        }),
                        Anchor::After(k) => acts.push(Act::Ins {
                            k,
                            before: false,
                            body,
                        }),
                        Anchor::End => acts.push(Act::Append(body)),
                    }
                }
                Op::Rem => jobs[jx].rem = true,
                Op::Mv(dest) => jobs[jx].mv_dest = Some(dest),
            }
        }
        let orig_lines = jobs[jx].lines.clone();
        let n = orig_lines.len();
        let mut spans: std::collections::BTreeMap<usize, (usize, Option<Vec<String>>)> =
            Default::default();
        let mut ib: std::collections::BTreeMap<usize, Vec<String>> = Default::default();
        let mut ia: std::collections::BTreeMap<usize, Vec<String>> = Default::default();
        let mut tail: Vec<String> = Vec::new();
        for act in acts {
            match act {
                Act::Replace { a, b, body } => {
                    spans.insert(a, (b, Some(body)));
                }
                Act::Delete { a, b } => {
                    spans.insert(a, (b, None));
                }
                Act::Ins { k, before, body } => {
                    let m = if before { &mut ib } else { &mut ia };
                    m.entry(k).or_default().extend(body);
                }
                Act::Append(body) => tail.extend(body),
            }
        }
        let mut out: Vec<String> = Vec::new();
        let mut i = 1usize;
        while i <= n {
            if let Some(v) = ib.remove(&i) {
                out.extend(v);
            }
            match spans.remove(&i) {
                Some((end, body)) => {
                    if let Some(b) = body {
                        out.extend(b);
                    }
                    for k in i..=end {
                        if let Some(v) = ia.remove(&k) {
                            out.extend(v);
                        }
                    }
                    i = end + 1;
                }
                None => {
                    out.push(orig_lines[i - 1].clone());
                    if let Some(v) = ia.remove(&i) {
                        out.extend(v);
                    }
                    i += 1;
                }
            }
        }
        for (_k, v) in ia {
            out.extend(v);
        }
        out.extend(tail);
        jobs[jx].lines = out;
    }

    // materialize + write (all computed in-memory first, then fs)
    for j in jobs {
        // tag/preview work on the LF-normal form; the writer re-expands CRLF
        let new_text = format!("{}\n", j.lines.join("\n"));
        if j.rem {
            if j.mv_dest.is_some() {
                return Err(format!("{}: REM and MV cannot combine", j.path.display()));
            }
            std::fs::remove_file(&j.path).map_err(|e| super::file_err("remove", &j.path, &e))?;
            reports.push(format!("[{} removed]", j.path.display()));
            continue;
        }
        let final_path = match &j.mv_dest {
            Some(d) => resolve_in(cwd, d),
            None => j.path.clone(),
        };
        let bytes = if j.crlf {
            new_text.replace('\n', "\r\n")
        } else {
            new_text.clone()
        };
        std::fs::write(&final_path, bytes)
            .map_err(|e| super::file_err("write", &final_path, &e))?;
        if j.mv_dest.is_some() && final_path != j.path {
            let _ = std::fs::remove_file(&j.path);
        }
        let new_tag = file_hash(&new_text);
        let (preview, shown) = numbered_preview(&j.path, &new_text, &j.orig);
        // The preview is a WINDOW - up to 24 lines of a file that may be eleven
        // thousand long - so it is recorded as one. Patching a line it showed
        // still works (that is the round trip the anchor exists for); `REM`, `MV`
        // or a blind line outside it now asks for a read, which is the whole
        // point of the gate (see `not_wholly_seen`).
        st.note_view(&final_path, &new_tag, false, shown.into_iter());
        reports.push(format!("[{}#{new_tag}]\n{preview}", final_path.display()));
    }
    for (name, lines) in pending_reg_writes {
        st.put_reg(&name, &lines);
    }
    Ok(reports.join("\n"))
}

fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{feff}').unwrap_or(s)
}

fn resolve_in(cwd: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

/// `N: TEXT` window around the first changed line (edit result teaches
/// the new numbering; a full re-read remains the reliable path). Returns the
/// 1-based numbers it printed as well, so the caller can record this window as
/// what was actually seen of the new snapshot rather than the whole of it.
fn numbered_preview(_path: &Path, new_text: &str, old_text: &str) -> (String, Vec<usize>) {
    let new_lines: Vec<&str> = new_text.split('\n').collect();
    let old_lines: Vec<&str> = old_text.split('\n').collect();
    let first = new_lines
        .iter()
        .zip(old_lines.iter())
        .position(|(a, b)| a != b)
        .unwrap_or(0);
    let start = first.saturating_sub(2);
    let mut out = String::new();
    let mut shown: Vec<usize> = Vec::new();
    for (k, line) in new_lines.iter().enumerate().skip(start).take(24) {
        if line.is_empty() && k + 1 == new_lines.len() {
            break;
        }
        shown.push(k + 1);
        let mark = match old_lines.get(k) {
            Some(o) if *o != *line => "*",
            None => "*",
            _ => " ",
        };
        out.push_str(&format!("{mark}{}: {line}\n", k + 1));
    }
    (out, shown)
}

#[cfg(test)]
mod tests;
