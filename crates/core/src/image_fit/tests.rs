use super::*;
use image::Rgb;

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

/// A synthetic "screenshot": flat colour bands, hard-edged shapes and a
/// light panel — the statistics that make a UI capture cheap to encode, so a
/// fit that cannot reach the target with these has a real problem.
fn screenshot(w: u32, h: u32) -> Vec<u8> {
    let mut img = image::RgbImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let band = ((y as usize) / 32) % 4;
        *px = Rgb(match band {
            0 => [248, 248, 250],
            1 => [24, 26, 32],
            2 => [210, 214, 220],
            _ => [10, 90, 160],
        });
        if (x / 8 + y / 8) % 2 == 0 {
            *px = Rgb([
                px[0].saturating_add(12),
                px[1].saturating_add(10),
                px[2].saturating_add(8),
            ]);
        }
    }
    for x in 0..w.min(400) {
        for y in h / 3..(h / 3 + 60).min(h) {
            img.put_pixel(x, y, Rgb([255, 255, 255]));
        }
    }
    // Encoded through the module's own PNG path, so the fixtures exercise
    // the encoder production uses.
    png(&DynamicImage::ImageRgb8(img), w, h).expect("png").bytes
}

/// Photographic statistics: enough entropy that PNG cannot beat JPEG, so
/// the "goes lossy" branch is actually covered.
fn photo(w: u32, h: u32) -> Vec<u8> {
    let mut img = image::RgbImage::new(w, h);
    let mut s = 0x2545F491u32;
    for px in img.pixels_mut() {
        s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let v = (s >> 16) as u8;
        *px = Rgb([v, v.rotate_left(2), v.rotate_right(3)]);
    }
    png(&DynamicImage::ImageRgb8(img), w, h).expect("png").bytes
}

fn decoded(fitted: &Fitted) -> (Vec<u8>, DynamicImage) {
    let raw = b64().decode(&fitted.data_base64).expect("valid base64");
    let img = image::ImageReader::new(std::io::Cursor::new(raw.clone()))
        .with_guessed_format()
        .unwrap()
        .decode()
        .expect("the fitted payload must decode");
    (raw, img)
}

#[test]
fn a_big_screenshot_is_cut_to_the_edge_cap_and_the_byte_budget() {
    let big = screenshot(3840, 2160);
    assert!(
        big.len() > TARGET_BYTES,
        "the fixture must be big enough to fit: {}",
        big.len()
    );
    let fitted = fit(&big, "image/png");
    let (raw, back) = decoded(&fitted);
    assert_eq!(back.width().max(back.height()), MAX_EDGE_PX, "edge cap");
    assert!(
        raw.len() <= TARGET_BYTES,
        "byte target: {} bytes",
        raw.len()
    );
    let note = fitted.note.expect("the mapping must be stated");
    assert!(
        note.contains("3840x2160") && note.contains("1568x882"),
        "{note}"
    );
    assert!(note.contains("Multiply coordinates by 2.45"), "{note}");
}

#[test]
fn photographic_content_goes_lossy_and_ui_content_keeps_png() {
    let shot = fit(&screenshot(3000, 2000), "image/png");
    let photo = fit(&photo(3000, 2000), "image/png");
    assert_eq!(
        photo.media_type, "image/jpeg",
        "noise cannot be beat by PNG"
    );
    assert!(
        matches!(shot.media_type.as_str(), "image/png" | "image/jpeg"),
        "either is a correct pick, {}",
        shot.media_type
    );
    let (bytes, _) = decoded(&photo);
    assert!(bytes.len() <= TARGET_BYTES, "byte target: {}", bytes.len());
}

#[test]
fn fitting_a_picture_twice_does_not_recompress_it() {
    let once = fit(&screenshot(3840, 2160), "image/png");
    let (bytes, _) = decoded(&once);
    let twice = fit(&bytes, &once.media_type);
    assert_eq!(twice.data_base64, once.data_base64, "no second lossy pass");
    assert_eq!(twice.media_type, once.media_type);
}

#[test]
fn a_small_picture_is_returned_byte_for_byte() {
    let small = screenshot(120, 90);
    let fitted = fit(&small, "image/png");
    assert_eq!(
        b64().decode(&fitted.data_base64).unwrap(),
        small,
        "no re-encode, no blur"
    );
    assert_eq!(fitted.media_type, "image/png");
    assert!(fitted.note.is_none(), "nothing changed to explain");
}

#[test]
fn transparency_is_never_flattened_onto_black() {
    let mut img = image::RgbaImage::new(2400, 1800);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let hole = x > 800 && x < 1600 && y > 600 && y < 1200;
        *px = image::Rgba(if hole {
            [200, 40, 40, 0]
        } else {
            [30, 30, 40, 255]
        });
    }
    let src = png(&DynamicImage::ImageRgba8(img), 2400, 1800)
        .expect("png")
        .bytes;
    let fitted = fit(&src, "image/png");
    assert_eq!(
        fitted.media_type, "image/png",
        "a lossy format would drop the alpha"
    );
    let (_, back) = decoded(&fitted);
    assert!(back.has_alpha(), "the fit must keep the channel");
    assert!(
        back.width() <= MAX_EDGE_PX,
        "dimensions still shrink: {}",
        back.width()
    );
}

#[test]
fn bytes_that_are_not_a_picture_come_back_untouched() {
    let junk = b"not a picture, just bytes that happen to be attached";
    let fitted = fit(junk, "application/octet-stream");
    assert_eq!(b64().decode(&fitted.data_base64).unwrap(), junk.to_vec());
    assert_eq!(fitted.media_type, "application/octet-stream");
    assert!(fitted.note.is_none());
}

#[test]
fn image_blocks_are_fitted_in_place_and_the_count_says_so() {
    use crate::types::ContentBlock;
    let big = screenshot(3840, 2160);
    let b64 = b64().encode(&big);
    let mut blocks = vec![
        ContentBlock::Text {
            text: "look".into(),
        },
        ContentBlock::Image {
            media_type: "image/png".into(),
            data_base64: b64.clone(),
            note: None,
        },
    ];
    assert_eq!(fit_blocks(&mut blocks), 1);
    let ContentBlock::Image {
        data_base64, note, ..
    } = &blocks[1]
    else {
        panic!("shape changed")
    };
    assert_ne!(*data_base64, b64, "the block must carry the fitted bytes");
    // A picture the model reads coordinates off must arrive with its mapping:
    // 3840x2160 cut to the edge cap is a coordinate space 2.45 times smaller.
    let note = note.as_deref().expect("a resampled picture carries a note");
    assert!(
        note.contains("3840x2160") && note.contains("Multiply coordinates"),
        "{note}"
    );
    assert_eq!(
        fit_blocks(&mut blocks),
        0,
        "a second pass has nothing to do"
    );
    let ContentBlock::Image { note, .. } = &blocks[1] else {
        unreachable!()
    };
    assert!(note.is_some(), "and the second pass keeps that note");
}

#[test]
fn a_picture_below_the_readability_floor_is_left_alone() {
    // A 6000x40 toolbar strip: any fit that respects the edge cap would
    // come out 10 px tall, so the readable shape is worth more than the
    // bytes — the input is returned untouched.
    let strip = screenshot(6000, 40);
    let fitted = fit(&strip, "image/png");
    assert_eq!(
        b64().decode(&fitted.data_base64).unwrap(),
        strip,
        "below the floor the shape is not touched"
    );
    assert!(fitted.note.is_none());
    // A strip that can still be made readable is fitted, and the floor
    // decides the box rather than the cap.
    let ok = fit(&screenshot(6000, 300), "image/png");
    let (_, back) = decoded(&ok);
    assert!(
        back.height() >= MIN_EDGE_PX,
        "short edge: {}",
        back.height()
    );
    assert!(
        back.width() < 6000,
        "long edge still shrinks: {}",
        back.width()
    );
    assert!(
        ok.note.as_deref().unwrap_or("").contains("6000x300"),
        "{:?}",
        ok.note
    );
}

/// The context budget prices a picture by its pixels, so reading a header has
/// to answer for every format `read` accepts — including the two this build has
/// no codec for, whose numbers only a hand-parsed header gives.
#[test]
fn a_headers_probe_reads_dimensions_without_decoding_the_picture() {
    let shot = screenshot(1200, 700);
    assert_eq!(
        pixel_dims(&b64().encode(&shot)),
        Some((1200, 700)),
        "PNG IHDR"
    );

    let jpg = jpeg(
        &DynamicImage::ImageRgb8(image::RgbImage::new(900, 400)),
        80,
        900,
        400,
    )
    .expect("jpeg")
    .bytes;
    assert_eq!(
        pixel_dims(&b64().encode(&jpg)),
        Some((900, 400)),
        "JPEG SOF"
    );

    // GIF: the logical screen descriptor right after the magic, width then
    // height, little-endian. No GIF codec is linked in, so this is the
    // hand-parsed branch: `image` refuses the format the header names.
    let mut gif = b"GIF89a".to_vec();
    gif.extend_from_slice(&[0x20, 0x01, 0x10, 0x00]);
    assert_eq!(pixel_dims(&b64().encode(&gif)), Some((288, 16)), "GIF LSD");

    // BMP: a 40-byte DIB header, `biSize` at 14, then width and height as i32.
    // The negative height is a top-down row order, not another picture.
    let mut bmp = vec![0u8; 26];
    bmp[..2].copy_from_slice(b"BM");
    bmp[14..18].copy_from_slice(&40i32.to_le_bytes());
    bmp[18..22].copy_from_slice(&640i32.to_le_bytes());
    bmp[22..26].copy_from_slice(&(-480i32).to_le_bytes());
    assert_eq!(pixel_dims(&b64().encode(&bmp)), Some((640, 480)), "BMP DIB");

    // Bytes that are no picture: no dimensions, and the caller prices the worst
    // case rather than trusting a size it never read.
    assert_eq!(
        pixel_dims(&b64().encode(b"not a picture, just bytes")),
        None
    );
    // Empty payload answers nothing instead of panicking on the empty slice.
    assert_eq!(pixel_dims(""), None);
}

/// The probe reads a header, not a picture: a payload far past the probe window
/// still answers, and the window is what keeps a whole-window estimate cheap.
#[test]
fn a_picture_bigger_than_the_probe_window_still_reports_its_size() {
    let big = screenshot(2000, 1600);
    assert!(
        big.len() * 4 / 3 > 64 * 1024,
        "fixture must outgrow the probe window"
    );
    assert_eq!(pixel_dims(&b64().encode(&big)), Some((2000, 1600)));
}

/// An alpha channel that is 255 in every pixel carries nothing, and keeping it
/// used to cost the picture the whole lossy branch: no JPEG holds an alpha, so
/// all the ladder could do was throw pixels away. That is exactly the shape a
/// clipboard PNG arrives in (arboard hands over RGBA whatever the source was),
/// which is how a pasted photo ended up 548x308 while the same pixels from a
/// file went out at 1568x882.
#[test]
fn an_unused_alpha_channel_does_not_cost_the_picture_its_pixels() {
    let mut img = image::RgbaImage::new(3000, 2000);
    let mut s = 0x2545F491u32;
    for px in img.pixels_mut() {
        s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let v = (s >> 16) as u8;
        *px = image::Rgba([v, v.rotate_left(2), v.rotate_right(3), 255]);
    }
    let clip = png(&DynamicImage::ImageRgba8(img), 3000, 2000)
        .expect("png")
        .bytes;
    let fitted = fit(&clip, "image/png");
    assert_eq!(
        fitted.media_type, "image/jpeg",
        "an unused channel must not bar the lossy branch"
    );
    let (raw, back) = decoded(&fitted);
    assert_eq!(
        (back.width(), back.height()),
        (1568, 1045),
        "edge cap, no scale step needed"
    );
    assert!(!back.has_alpha(), "the channel that said nothing is gone");
    assert!(raw.len() <= TARGET_BYTES, "byte target: {}", raw.len());
    // A second pass over the stored block has nothing left to pay for.
    let twice = fit(&raw, &fitted.media_type);
    assert_eq!(
        twice.data_base64, fitted.data_base64,
        "no second lossy pass"
    );
}

/// The other half of the same rule: one genuinely translucent pixel keeps the
/// channel, keeps PNG, and pays in dimensions instead — flattening it onto black
/// would change the picture rather than its size.
#[test]
fn one_translucent_pixel_keeps_the_channel_and_the_format() {
    let mut img = image::RgbaImage::new(3000, 2000);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let hole = x > 1000 && x < 1002 && y > 900 && y < 902;
        *px = image::Rgba(if hole {
            [10, 200, 10, 0]
        } else {
            [40, 40, 50, 255]
        });
    }
    let src = png(&DynamicImage::ImageRgba8(img), 3000, 2000)
        .expect("png")
        .bytes;
    let fitted = fit(&src, "image/png");
    assert_eq!(
        fitted.media_type, "image/png",
        "two translucent pixels bar JPEG"
    );
    let (_, back) = decoded(&fitted);
    assert!(back.has_alpha(), "and the channel survives");
}
