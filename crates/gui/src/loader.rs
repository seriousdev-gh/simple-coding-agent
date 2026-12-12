//! Getting `data:` URIs onto the screen.
//!
//! Chat attachments and clipboard pastes travel as inline data URIs, which the
//! stock egui loaders do not serve. And a tool result can carry a strip far
//! taller than the backend can allocate a texture for, so the payload is shrunk
//! here while the stored message keeps the original bytes — the picture in the
//! chat is a view of the data, never a replacement for it.

use std::sync::Arc;

/// Serves `data:` URIs (base64 payloads) to egui's image pipeline.
/// Chat attachments and clipboard pastes are inline data URIs; the stock
/// egui_extras loaders only handle file/http.
#[derive(Default)]
pub(crate) struct DataUriLoader {
    cache: std::sync::Mutex<std::collections::HashMap<String, Arc<[u8]>>>,
}

impl egui::load::BytesLoader for DataUriLoader {
    fn id(&self) -> &str {
        egui::generate_loader_id!(DataUriLoader)
    }

    fn load(&self, ctx: &egui::Context, uri: &str) -> egui::load::BytesLoadResult {
        use base64::Engine as _;
        use egui::load::{BytesPoll, LoadError};
        let Some(rest) = uri.strip_prefix("data:") else {
            return Err(LoadError::NotSupported);
        };
        let mut cache = self.cache.lock().unwrap();
        let bytes: Arc<[u8]> = match cache.get(uri) {
            Some(b) => b.clone(),
            None => {
                let Some(b64) = rest.split_once(',').map(|(_, d)| d) else {
                    return Err(LoadError::Loading("malformed data URI".into()));
                };
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| LoadError::Loading(format!("base64: {e}")))?;
                // An image with a side longer than max_texture_side trips an
                // egui debug-assert (release builds just hand the GPU a
                // texture it cannot allocate). Tool results routinely contain
                // very tall strips (e.g. a 1280x9000 emoji sheet), so shrink
                // to the backend limit here; the stored message keeps the
                // original bytes. Header-only probe, so the common path stays
                // a memcpy.
                let bytes: Arc<[u8]> = match fit_to_texture_side(&decoded, ctx) {
                    Some(shrunk) => Arc::from(shrunk.into_boxed_slice()),
                    None => Arc::from(decoded.into_boxed_slice()),
                };
                cache.insert(uri.to_owned(), bytes.clone());
                bytes
            }
        };
        Ok(BytesPoll::Ready {
            size: None,
            bytes: egui::load::Bytes::Shared(bytes),
            mime: None,
        })
    }

    fn forget(&self, uri: &str) {
        self.cache.lock().unwrap().remove(uri);
    }

    fn forget_all(&self) {
        self.cache.lock().unwrap().clear();
    }

    fn byte_size(&self) -> usize {
        self.cache.lock().unwrap().values().map(|b| b.len()).sum()
    }
}

/// Re-encode `bytes` shrunk so no side exceeds the backend's
/// `max_texture_side`; `None` when the payload fits (or is not a decodable
/// image) and the original bytes should be served untouched.
pub(crate) fn fit_to_texture_side(bytes: &[u8], ctx: &egui::Context) -> Option<Vec<u8>> {
    let limit = ctx.input(|i| i.max_texture_side).max(1);
    let mut cur = std::io::Cursor::new(bytes);
    let (w, h) = image::ImageReader::new(&mut cur)
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if w.max(h) <= limit as u32 {
        return None;
    }
    let img = image::load_from_memory(bytes).ok()?;
    let scale = limit as f32 / w.max(h) as f32;
    let (nw, nh) = (
        ((w as f32 * scale) as u32).max(1),
        ((h as f32 * scale) as u32).max(1),
    );
    let small = img.resize_exact(nw, nh, image::imageops::FilterType::Lanczos3);
    let mut out = std::io::Cursor::new(Vec::new());
    small
        .write_to(&mut out, image::ImageFormat::Png)
        .ok()
        .map(|()| out.into_inner())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod jpeg_feature_tests;
