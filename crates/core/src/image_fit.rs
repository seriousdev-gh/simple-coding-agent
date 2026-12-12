//! Shrink pictures before they reach the model.
//!
//! A 3840x2160 screenshot costs what it costs: base64 adds a third, the vision
//! encoder slices the pixels whether or not the content needs them, and the
//! request itself can be refused for size. Reference: oh-my-pi's
//! `packages/coding-agent/src/utils/image-resize.ts` — this is the same ladder
//! (edge cap, byte target, quality steps, then scale steps), reduced to the part
//! that matters for a coding harness, and without the paths that need machinery
//! we do not have:
//!
//! - no WebP candidate (local backends built on stb_image do not decode it, so
//!   offering it would trade bytes for a hard failure);
//! - no premultiplied resize for translucent images (`image` resamples straight
//!   alpha, which bleeds the colour under a transparent edge — the artifact
//!   oh-my-pi guards against). A translucent image keeps its alpha instead by
//!   staying PNG: it loses dimensions, never the channel, and never becomes JPEG;
//! - no upscale toward a minimum edge, which exists there to stop backends from
//!   rejecting degenerate images with a 400. Small input stays small input.
//! - GIF and BMP arrive as they are: the workspace builds `image` with
//!   png/jpeg/webp only, and fetching another codec for a rare input is not
//!   worth it. They take the same untouched path as bytes that are no picture
//!   at all, so nothing fails — the picture is simply not shrunk.

use base64::Engine as _;
use image::{DynamicImage, ImageEncoder};

/// Longest edge a fitted image keeps. 1568 is what Anthropic's vision path
/// slices to, so pixels beyond it are paid for and thrown away; other providers
/// downscale on their side, which is the same bytes spent twice.
pub const MAX_EDGE_PX: u32 = 1568;

/// Encoded size to aim for. Not the provider's limit (that is megabytes) but the
/// point where a picture stops being a small part of the window.
pub const TARGET_BYTES: usize = 500 * 1024;

/// First JPEG quality, then the ladder — oh-my-pi's
/// `DEFAULT_OPTIONS.jpegQuality` and `qualitySteps`.
const JPEG_QUALITY: u8 = 80;
const QUALITY_STEPS: [u8; 4] = [70, 60, 50, 40];

/// Dimension ladder for after the quality steps are used up.
const SCALE_STEPS: [f32; 4] = [0.75, 0.5, 0.35, 0.25];

/// Never go below this on either edge: past it the text inside a screenshot
/// stops being readable, which is the whole reason it was attached.
const MIN_EDGE_PX: u32 = 100;

/// One encoded candidate: bytes, the MIME type they are, and how big the
/// picture is.
struct Candidate {
    bytes: Vec<u8>,
    media_type: &'static str,
    width: u32,
    height: u32,
}

impl Candidate {
    fn len(&self) -> usize {
        self.bytes.len()
    }
}

/// A picture after fitting: what to send, and what to tell the model about it.
pub struct Fitted {
    pub media_type: String,
    pub data_base64: String,
    /// Coordinate mapping for the model, when the pixels changed.
    pub note: Option<String>,
}

fn encode_b64(bytes: &[u8], media_type: &str, note: Option<String>) -> Fitted {
    Fitted {
        media_type: media_type.to_string(),
        data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        note,
    }
}

/// Target box for `ow`x`oh`: scale down so the longest edge is `MAX_EDGE_PX`,
/// never up, aspect preserved — but never so far that the short edge falls under
/// `MIN_EDGE_PX`. The cap alone would ask 6000x300 for 1568x78, which nothing can
/// read; it gets 2000x100 instead, and those extra bytes are the price of a
/// picture that still says something.
fn target_dims(ow: u32, oh: u32) -> (u32, u32) {
    let long = ow.max(oh);
    if long <= MAX_EDGE_PX {
        return (ow, oh);
    }
    let to_cap = MAX_EDGE_PX as f64 / long as f64;
    let to_floor = MIN_EDGE_PX as f64 / ow.min(oh) as f64;
    let scale = to_cap.max(to_floor).min(1.0);
    let at = |v: u32| ((v as f64 * scale).round() as u32).max(1);
    (at(ow), at(oh))
}

fn png(img: &DynamicImage, w: u32, h: u32) -> Option<Candidate> {
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(
            img.as_bytes(),
            img.width(),
            img.height(),
            img.color().into(),
        )
        .ok()?;
    Some(Candidate {
        bytes: out,
        media_type: "image/png",
        width: w,
        height: h,
    })
}

fn jpeg(img: &DynamicImage, quality: u8, w: u32, h: u32) -> Option<Candidate> {
    // RGB, not RGBA: a JPEG has no alpha channel, and flattening transparent
    // pixels onto black is the artifact the translucent path avoids by never
    // taking this branch.
    let rgb = img.to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(Candidate {
        bytes: out,
        media_type: "image/jpeg",
        width: w,
        height: h,
    })
}

/// Drop an alpha channel that is 255 in every pixel.
///
/// Such a channel carries nothing, and keeping it costs the ladder its lossy
/// branch — no JPEG holds an alpha — so a picture copied from the clipboard
/// (arboard hands over RGBA whatever the source was, so an opaque screenshot
/// arrives RGBA) could only ever be shrunk by throwing pixels away. Reference:
/// oh-my-pi's `premultipliedPng` applies the same test and returns `undefined`
/// "when every pixel is opaque", which is what makes its `lossy` flag true.
/// A picture with a real translucent pixel keeps the channel: flattening it
/// onto black is the artifact this whole branch exists to avoid.
fn strip_unused_alpha(img: DynamicImage) -> DynamicImage {
    if !img.has_alpha() {
        return img;
    }
    // `as_rgba8` borrows the buffer the clipboard PNG already is; the fallback
    // covers the rare alpha layouts (Luma+alpha, 16-bit) with one conversion.
    let opaque = match img.as_rgba8() {
        Some(rgba) => rgba.pixels().all(|p| p[3] == 255),
        None => img.to_rgba8().pixels().all(|p| p[3] == 255),
    };
    if opaque {
        DynamicImage::ImageRgb8(img.to_rgb8())
    } else {
        img
    }
}

/// Oh-my-pi's wording: a model that reads a coordinate off the picture has to be
/// able to put it back on the original.
fn dimension_note(ow: u32, oh: u32, w: u32, h: u32) -> Option<String> {
    if ow == 0 || oh == 0 || w == 0 || h == 0 || (ow == w && oh == h) {
        return None;
    }
    let scale = ow as f64 / w as f64;
    Some(format!(
        "[Image: original {ow}x{oh}, displayed at {w}x{h}. Multiply coordinates by {scale:.2} to map to original image.]"
    ))
}

/// Fit one picture: decode it, then walk the ladder until the bytes fit the
/// target. Never fails — input that cannot be decoded comes back untouched,
/// because a picture we cannot re-encode is still one the provider may accept,
/// and dropping it silently would be the worse error.
pub fn fit(bytes: &[u8], media_type: &str) -> Fitted {
    // Any decode refusal — an unknown format, a truncated file, a codec this
    // build does not carry — takes the same exit: send the picture as it
    // arrived. Dropping it would be the worse error.
    let img = match image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format() {
        Ok(reader) => reader.decode(),
        Err(_) => return encode_b64(bytes, media_type, None),
    };
    let Ok(img) = img else {
        return encode_b64(bytes, media_type, None);
    };
    let (ow, oh) = (img.width(), img.height());
    // A picture whose short edge is already at the readability floor cannot be
    // made smaller without going under it: a 6000x40 toolbar strip scaled to
    // the edge cap would come out 10 px tall, i.e. destroyed. Flat strips like
    // this compress trivially, so leaving the shape alone costs little.
    if ow.min(oh) < MIN_EDGE_PX {
        return encode_b64(bytes, media_type, None);
    }
    let inside_cap = ow.max(oh) <= MAX_EDGE_PX;
    // Comfortable already: inside the edge cap and well under the byte target.
    // Re-encoding would cost bytes back and blur a crisp UI crop.
    if inside_cap && bytes.len() <= TARGET_BYTES / 4 {
        return encode_b64(bytes, media_type, None);
    }
    // Idempotence guard: an already-lossy picture inside the budget stays as it
    // is. Without this, a second pass over the same block (a session reopened,
    // a retried turn) would recompress a JPEG that is already a JPEG — quality
    // paid twice for nothing.
    if inside_cap && bytes.len() <= TARGET_BYTES && media_type.eq_ignore_ascii_case("image/jpeg") {
        return encode_b64(bytes, media_type, None);
    }
    // Translucent input never goes lossy; an alpha channel that is never used
    // is not translucency, and is dropped so the lossy branch is available.
    let img = strip_unused_alpha(img);
    let lossy = !img.has_alpha();
    let (tw, th) = target_dims(ow, oh);
    let resized = img.resize_exact(tw, th, image::imageops::FilterType::Lanczos3);

    // Pick the smallest format at the target size: PNG wins on line art and
    // flat UI, JPEG on photographic content.
    let mut best: Candidate = match (
        png(&resized, tw, th),
        if lossy {
            jpeg(&resized, JPEG_QUALITY, tw, th)
        } else {
            None
        },
    ) {
        (Some(p), Some(j)) => {
            if j.len() <= p.len() {
                j
            } else {
                p
            }
        }
        (Some(p), None) => p,
        (None, Some(j)) => j,
        (None, None) => return encode_b64(bytes, media_type, None),
    };
    if best.len() <= TARGET_BYTES {
        return finish(best, bytes, media_type, ow, oh);
    }

    // Quality first: cheaper than losing pixels.
    if lossy {
        for q in QUALITY_STEPS {
            if let Some(c) = jpeg(&resized, q, tw, th) {
                if c.len() < best.len() {
                    best = c;
                }
                if best.len() <= TARGET_BYTES {
                    return finish(best, bytes, media_type, ow, oh);
                }
            }
        }
    }

    // Then pixels, with a quality sweep inside each size.
    for scale in SCALE_STEPS {
        let w = ((tw as f32 * scale) as u32).max(1);
        let h = ((th as f32 * scale) as u32).max(1);
        if w < MIN_EDGE_PX || h < MIN_EDGE_PX {
            break;
        }
        let step = img.resize_exact(w, h, image::imageops::FilterType::Lanczos3);
        if lossy {
            for q in std::iter::once(JPEG_QUALITY).chain(QUALITY_STEPS) {
                if let Some(c) = jpeg(&step, q, w, h) {
                    if c.len() < best.len() {
                        best = c;
                    }
                    if best.len() <= TARGET_BYTES {
                        return finish(best, bytes, media_type, ow, oh);
                    }
                }
            }
        } else if let Some(c) = png(&step, w, h) {
            if c.len() < best.len() {
                best = c;
            }
            if best.len() <= TARGET_BYTES {
                return finish(best, bytes, media_type, ow, oh);
            }
        }
    }
    // Smallest produced even if still over target: a large picture beats one the
    // encoder never finished.
    finish(best, bytes, media_type, ow, oh)
}

/// Package the winner. A re-encode that saved nothing and changed no dimensions
/// is thrown away: the original bytes are what the user attached, in the format
/// they arrived in.
fn finish(best: Candidate, original: &[u8], original_media: &str, ow: u32, oh: u32) -> Fitted {
    if best.width == ow && best.height == oh && best.len() >= original.len() {
        return encode_b64(original, original_media, None);
    }
    let note = dimension_note(ow, oh, best.width, best.height);
    encode_b64(&best.bytes, best.media_type, note)
}

/// Fit every image block of a message in place, and leave on the block what the
/// model has to be told about the picture it is handed (`note`: the coordinate
/// mapping for pixels that were resampled — `wire::content_value` sends it beside
/// the image). Returns how many blocks changed, so a caller can tell work done
/// from a no-op.
///
/// A note is written, never cleared: a second pass over an already-fitted block
/// (a session reopened, a retried turn) has nothing to resample and so produces
/// no note of its own, and dropping the mapping then would be worse than keeping
/// one that still describes the picture the user attached.
pub fn fit_blocks(blocks: &mut [crate::types::ContentBlock]) -> usize {
    let mut changed = 0;
    for block in blocks.iter_mut() {
        if let crate::types::ContentBlock::Image {
            media_type,
            data_base64,
            note,
        } = block
        {
            let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(&**data_base64) else {
                continue;
            };
            let fitted = fit(&raw, media_type);
            if fitted.data_base64 != *data_base64 || fitted.media_type != *media_type {
                *media_type = fitted.media_type;
                *data_base64 = fitted.data_base64;
                changed += 1;
            }
            if note.is_none() {
                *note = fitted.note;
            }
        }
    }
    changed
}

/// Base64 characters to decode when only the header is wanted: a whole number
/// of quads (so the slice decodes), long enough to reach a JPEG SOF marker
/// behind typical EXIF/ICC segments. PNG, GIF, BMP and WebP state their size
/// inside the first 30 bytes. oh-my-pi probes the same window
/// (`HEADER_BASE64_CHARS`, `packages/agent/src/image-tokens.ts`).
const HEADER_B64_CHARS: usize = (64 * 1024 / 3 + 1) * 4;

/// Pixel size a picture claims in its own header, read out of base64 text
/// without touching a single pixel.
///
/// The context budget prices a picture by what the vision encoder slices —
/// dimensions — and not by the bytes carrying them, so this has to be cheap
/// enough to run over a whole window each time the budget is republished.
/// `image` answers for PNG/JPEG/WebP, the codecs this workspace builds; GIF and
/// BMP are parsed here, because those two are not linked in — the same pair
/// `fit` already leaves alone.
pub fn pixel_dims(data_base64: &str) -> Option<(u32, u32)> {
    // Byte-indexing base64 is safe (it is ASCII) as long as the cut lands on a
    // quad boundary, which `HEADER_B64_CHARS` is.
    let head = base64::engine::general_purpose::STANDARD
        .decode(&data_base64[..data_base64.len().min(HEADER_B64_CHARS)])
        .ok()?;
    let by_reader = image::ImageReader::new(std::io::Cursor::new(&head))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok());
    match by_reader {
        Some((w, h)) if w > 0 && h > 0 => Some((w, h)),
        _ => gif_bmp_dims(&head).filter(|(w, h)| *w > 0 && *h > 0),
    }
}

fn u16le(b: &[u8]) -> u32 {
    u32::from(b[0]) | (u32::from(b[1]) << 8)
}

/// GIF and BMP dimensions, both stated little-endian near the front. GIF's are
/// the logical screen descriptor at 6. BMP's sit at 18 and 22: `i32` in a DIB
/// header (`biSize` at 14 names the header), `u16` in the 1991 core header —
/// and a negative height there is a top-down row order, not another picture, so
/// what matters is the magnitude.
fn gif_bmp_dims(head: &[u8]) -> Option<(u32, u32)> {
    if head.starts_with(b"GIF8") && head.len() >= 10 {
        return Some((u16le(&head[6..8]), u16le(&head[8..10])));
    }
    if head.starts_with(b"BM") && head.len() >= 26 {
        let i32le = |b: [u8; 4]| i32::from_le_bytes(b).unsigned_abs();
        return Some(if head[14] >= 40 {
            (
                i32le(head[18..22].try_into().ok()?),
                i32le(head[22..26].try_into().ok()?),
            )
        } else {
            (u16le(&head[18..20]), u16le(&head[20..22]))
        });
    }
    None
}

#[cfg(test)]
mod tests;
