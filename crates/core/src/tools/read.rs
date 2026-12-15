use base64::Engine as _;
use serde_json::{Value, json};

use super::{Tool, ToolCtx, ToolResult, arg_opt_u64, arg_str};

const MAX_LINES: usize = 300;
const MAX_BYTES: usize = 50 * 1024;
/// Inline images are shipped to the model as base64; cap the raw bytes.
const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

pub(crate) fn image_media_type(path: &std::path::Path) -> Option<&'static str> {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => Some("image/png"),
        Some("jpg" | "jpeg") => Some("image/jpeg"),
        Some("gif") => Some("image/gif"),
        Some("webp") => Some("image/webp"),
        Some("bmp") => Some("image/bmp"),
        _ => None,
    }
}

/// Sniff image magic bytes. Extension-only detection failed real files:
/// clipboard temporaries carry no extension, and the text fallback then died
/// on "stream did not contain valid UTF-8" instead of attaching the image.
pub(crate) fn image_magic(bytes: &[u8]) -> Option<&'static str> {
    let sig = |b: &[u8]| bytes.starts_with(b);
    if sig(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if sig(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if sig(b"GIF87a") || sig(b"GIF89a") {
        Some("image/gif")
    } else if sig(b"BM") {
        Some("image/bmp")
    } else if sig(b"RIFF") && bytes.len() >= 12 && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

pub struct ReadTool {
    edits: std::sync::Arc<super::hashline::EditState>,
}

impl ReadTool {
    pub fn new(edits: std::sync::Arc<super::hashline::EditState>) -> Self {
        Self { edits }
    }
}

impl Tool for ReadTool {
    fn name(&self) -> &'static str {
        "read"
    }
    fn description(&self) -> String {
        "Read a file from the session working directory. Text files return their \
         contents with 1-based line numbers; `offset` (1-based first line, 0 = from \
         the top) and `limit` (max lines, 0 = the standard 300-line window) are \
         ALWAYS passed — a long file is cut off, so continue with a larger offset. \
         IMAGE files (png, jpg/jpeg, gif, webp, bmp — by extension or magic bytes) \
         are attached as an actual image in the tool result, which you can SEE \
         directly: to view a picture, just call read on its path — do not assume \
         you are text-only, and do not decode images via bash."
            .to_string()
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File path (absolute or relative to session cwd)" },
                "offset": { "type": "integer", "description": "1-based first line to read; 0 = from the top of the file" },
                "limit": { "type": "integer", "description": "Max number of lines to return; 0 = the standard 300-line window" }
            },
            "required": ["path", "offset", "limit"]
        })
    }
    fn execute(&self, args: &Value, ctx: &ToolCtx) -> ToolResult {
        let raw = match arg_str(args, "path") {
            Ok(s) => s,
            Err(e) => return ToolResult::err(e),
        };
        if raw.trim().is_empty() {
            // An empty path used to resolve to the cwd and come back as the
            // platform's "Access is denied" — a fact about the directory, not
            // about what the model did wrong.
            return ToolResult::err(
                "path is empty: pass the file's path (absolute or relative to the session cwd)",
            );
        }
        let path = match ctx.resolve(raw) {
            Ok(p) => p,
            Err(e) => return ToolResult::err(format!("{e:#}")),
        };
        // Image files come back as an inline image block for the model.
        // Extension first, magic bytes for the no/lying-extension cases.
        let sniff_media = image_media_type(&path).or_else(|| {
            // cheap header read for the sniff; only when the extension says nothing
            std::fs::File::open(&path).ok().and_then(|mut f| {
                use std::io::Read as _;
                let mut head = [0u8; 16];
                match f.read(&mut head) {
                    Ok(n) => Some(image_magic(&head[..n])?),
                    Err(_) => None,
                }
            })
        });
        if let Some(media_type) = sniff_media {
            // Reject oversized images before reading them into memory.
            let size = path.metadata().map(|m| m.len()).unwrap_or(0);
            if size > MAX_IMAGE_BYTES as u64 {
                return ToolResult::err(format!(
                    "image too large: {size} bytes (limit {MAX_IMAGE_BYTES})"
                ));
            }
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) => return ToolResult::err(super::file_err("read", &path, &e)),
            };
            // Fitted before it is stored: this tool result is what every later
            // turn replays, so a 4K screenshot is paid for once, not once per
            // request. What the model is told about it travels in the text.
            let fitted = crate::image_fit::fit(&bytes, media_type);
            let shown = base64::engine::general_purpose::STANDARD
                .decode(&fitted.data_base64)
                .map(|b| b.len())
                .unwrap_or(bytes.len());
            let mut out = format!(
                "image file {} ({media_type}, {} bytes) attached as an image block",
                path.display(),
                bytes.len()
            );
            if shown != bytes.len() {
                out.push_str(&format!(
                    " — refitted as {}, {} bytes",
                    fitted.media_type, shown
                ));
            }
            if let Some(note) = fitted.note {
                out.push('\n');
                out.push_str(&note);
            }
            return ToolResult::ok(out).with_images(vec![(fitted.media_type, fitted.data_base64)]);
        }
        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) => {
                // A UTF-8 failure on a non-image is a binary file: say so
                // plainly instead of leaking the io error wording.
                if e.kind() == std::io::ErrorKind::InvalidData {
                    return ToolResult::err(format!(
                        "{} is a binary file (not text, not a supported image format: png/jpg/gif/webp/bmp)",
                        path.display()
                    ));
                }
                return ToolResult::err(super::file_err("read", &path, &e));
            }
        };

        let raw_offset = arg_opt_u64(args, "offset");
        let raw_limit = arg_opt_u64(args, "limit");
        let offset = raw_offset.map(|o| (o.max(1) - 1) as usize);
        // The schema asks for offset/limit on EVERY call (0 = the default
        // window), so "the caller named a range" now means non-default VALUES:
        // lines left after a range the caller asked for is not a truncation,
        // but a 0/0 call IS the default window whatever the required list
        // says. Missing arguments (an older model, a provider that ignores the
        // list) read exactly like 0 — the harness applies the default, it does
        // not scold.
        let asked_for_range = raw_offset.is_some_and(|o| o > 1) || raw_limit.is_some_and(|l| l > 0);
        let limit = match raw_limit {
            Some(0) | None => MAX_LINES,
            Some(l) => l as usize,
        };

        let mut out = String::new();
        // The tag fingerprints the WHOLE file even when this call prints a
        // window; `note_view` records which lines actually reached the model.
        let tag = super::hashline::file_hash(&content);
        if self.edits.hashline_on() {
            // [path#TAG] binds later `edit` patches to this exact snapshot
            out.push_str(&format!("[{}#{tag}]", path.display()));
            out.push('\n');
        }
        let total = content.lines().count();
        let first = offset.unwrap_or(0) + 1;
        let mut shown = 0usize;
        let mut skipped_before = 0usize;
        for (i, line) in content.lines().enumerate() {
            let line_no = i + 1;
            if let Some(off) = offset
                && line_no - 1 < off
            {
                skipped_before += 1;
                continue;
            }
            if shown >= limit {
                break;
            }
            out.push_str(&format!("{line_no}: {line}\n"));
            shown += 1;
        }
        if skipped_before > 0 {
            out = format!("[harness notice: skipped {skipped_before} lines before offset]\n{out}");
        }
        if shown == 0 && offset.is_some_and(|o| o > 0) && !content.is_empty() {
            return ToolResult::err("offset beyond end of file");
        }
        let left = total.saturating_sub(skipped_before + shown);
        if left > 0 {
            // Two different facts, which one sentence used to conflate. Lines
            // remaining after a range the CALLER asked for is not a truncation:
            // every complete 12-line window came back shouting "output truncated
            // at 300 lines / 51200 bytes", and an agent that believes it goes to
            // read a tail of its own window that does not exist. That sentence has
            // cost real turns, and once a written-up bug report (2026-12-01:
            // a "truncated" notice over a complete window, and the
            // number 3552 that turned out to be the read file's OWN text).
            let next = skipped_before + shown + 1;
            let notice = if asked_for_range {
                format!(
                    "[harness notice: window complete, {left} more lines in this file; next offset {next}]"
                )
            } else {
                // The done-mark incident (session 4d658f7e): a model that
                // planned an offset and emitted a call WITHOUT one concluded
                // the tool ignored it. When the arguments carry no range, the
                // result states that fact back — the self-knowledge the
                // confabulation lacked, at the moment it would form.
                let carried = if raw_offset.is_none() && raw_limit.is_none() {
                    "; this call carried no offset/limit"
                } else {
                    "; the call carried only the default window"
                };
                format!(
                    "[harness notice: cut at the {MAX_LINES}-line read limit, {left} more lines in this file{carried}; continue with offset {next}]"
                )
            };
            out.push_str(&format!("\n{notice}"));
        }
        // Byte budget: cut tail, keep notice.
        let mut byte_cut = false;
        if out.len() > MAX_BYTES {
            let mut cut = MAX_BYTES - 200;
            while !out.is_char_boundary(cut) {
                cut -= 1;
            }
            out.truncate(cut);
            out.push_str("\n[harness notice: byte limit reached; continue with a later offset]");
            byte_cut = true;
        }
        if self.edits.hashline_on() {
            // What a later `edit` may overwrite is what this call PRINTED: a
            // window is not a view of the file, and the byte cut above can eat
            // the tail of the window — so the count comes from the rows that
            // survived, not from `limit`.
            let printed = shown.saturating_sub(byte_cut as usize);
            let whole =
                !byte_cut && offset.is_none_or(|o| o == 0) && skipped_before + shown >= total;
            self.edits
                .note_view(&path, &tag, whole, first..(first + printed));
        }
        ToolResult::ok(out)
    }
}

#[cfg(test)]
mod range_tests;

#[cfg(test)]
mod img_tests;
