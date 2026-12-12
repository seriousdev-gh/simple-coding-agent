use crate::loader::*;
use crate::*;
use egui::load::{BytesPoll, LoadError};

fn poll_uri(uri: &str) -> egui::load::BytesLoadResult {
    let loader = DataUriLoader::default();
    let ctx = egui::Context::default();
    egui::load::BytesLoader::load(&loader, &ctx, uri)
}

fn read(result: egui::load::BytesLoadResult) -> Result<Vec<u8>, LoadError> {
    match result? {
        BytesPoll::Ready { bytes, .. } => {
            use std::io::Read as _;
            let mut out = Vec::new();
            let mut cursor: Box<dyn std::io::Read> = match bytes {
                egui::load::Bytes::Shared(arc) => {
                    Box::new(std::io::Cursor::new(arc.as_ref().to_vec()))
                }
                egui::load::Bytes::Static(s) => Box::new(std::io::Cursor::new(s.to_vec())),
            };
            cursor.read_to_end(&mut out).unwrap();
            Ok(out)
        }
        BytesPoll::Pending { .. } => Err(LoadError::Loading("pending".into())),
    }
}

#[test]
fn data_uri_decodes_to_payload() {
    let got = read(poll_uri("data:image/png;base64,aGVsbG8=")).unwrap();
    assert_eq!(got, b"hello");
}

#[test]
fn other_schemes_are_not_supported() {
    let err = poll_uri("file:///tmp/x.png").err().unwrap();
    assert!(matches!(err, LoadError::NotSupported));
}

#[test]
fn malformed_data_uri_fails() {
    assert!(poll_uri("data:image/png").is_err());
    assert!(poll_uri("data:image/png;base64,!!!not-b64!!!").is_err());
}

fn png_uri(w: u32, h: u32) -> String {
    use base64::Engine as _;
    let img = image::DynamicImage::new_rgba8(w, h);
    let mut png = std::io::Cursor::new(Vec::new());
    img.write_to(&mut png, image::ImageFormat::Png).unwrap();
    format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png.into_inner())
    )
}

#[test]
fn oversized_images_are_shrunk_to_the_texture_limit() {
    // Headless end-to-end over the REAL crasher: the 1280x9000 tool
    // result from the "Покажи 20 разних эмодзи." session, run through
    // the exact pipeline (bytes loader -> image decode -> load_texture)
    // with the same registration order as main().
    let db = dirs::home_dir()
        .unwrap()
        .join(".simple-coding-agent")
        .join("daemon.db");
    let Ok(store) = harness_core::store::Store::open(&db) else {
        eprintln!("daemon.db locked/absent — skipping live-history case");
        return;
    };
    let uri = store
        .list_sessions()
        .unwrap()
        .into_iter()
        .find(|s| s.title.contains("эмодзи"))
        .and_then(|s| {
            store
                .list_messages(s.id)
                .ok()?
                .iter()
                .rev()
                .filter_map(|m| app::data_uris(m).pop())
                .find(|u| u.len() > 500_000)
        });
    let Some(uri) = uri else {
        eprintln!("no oversized image in db — skipping");
        return;
    };
    let ctx = egui::Context::default(); // headless max_texture_side = 2048
    egui_extras::install_image_loaders(&ctx);
    ctx.add_bytes_loader(std::sync::Arc::new(DataUriLoader::default()));
    // poll until settled; Ready-with-texture or Err, never panic
    let size = loop {
        match ctx.try_load_texture(
            &uri,
            egui::TextureOptions::default(),
            egui::load::SizeHint::default(),
        ) {
            Ok(egui::load::TexturePoll::Ready { texture }) => break texture.size,
            Ok(egui::load::TexturePoll::Pending { .. }) => {
                ctx.run_ui(egui::RawInput::default(), |_ui| {})
                    .drop_without_applying_deltas();
            }
            Err(e) => panic!("texture load failed: {e:?}"),
        }
    };
    let side = size.x.max(size.y) as usize;
    assert!(side <= 2048, "texture side {side} exceeds headless limit");
}

#[test]
fn oversized_images_are_shrunk_to_the_texture_limit_synth() {
    // egui's headless InputState reports max_texture_side = 2048; the
    // live GL backend reports 8192 and once crashed on a 1280x9000
    // tool image (debug-assert in Context::load_texture).
    let got = read(poll_uri(&png_uri(10, 3000))).unwrap();
    let mut cur = std::io::Cursor::new(&got);
    let (w, h) = image::ImageReader::new(&mut cur)
        .with_guessed_format()
        .unwrap()
        .into_dimensions()
        .unwrap();
    assert!(w.max(h) <= 2048, "got {w}x{h}");
    assert!(w >= 1 && h >= 1);
    // aspect ratio preserved within rounding at these tiny sizes
    let ratio = h as f64 / w as f64;
    assert!((ratio - 300.0).abs() / 300.0 < 0.2, "{w}x{h} ratio {ratio}");
}

#[test]
fn fitting_images_pass_through_untouched() {
    use base64::Engine as _;
    let uri = png_uri(40, 40);
    let served = read(poll_uri(&uri)).unwrap();
    let raw = uri.split_once(',').unwrap().1;
    assert_eq!(
        served,
        base64::engine::general_purpose::STANDARD
            .decode(raw)
            .unwrap(),
        "small images must not be re-encoded"
    );
}
