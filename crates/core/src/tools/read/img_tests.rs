use super::*;

#[test]
fn extensionless_png_attaches_as_image() {
    let dir = std::env::temp_dir().join("sca-read-img-test");
    std::fs::create_dir_all(&dir).unwrap();
    // minimal 1x1 png
    let png = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwnwEPYMInOWQUAAAAAElFTkSuQmCC")
            .unwrap();
    let p = dir.join("clipboard-12345");
    std::fs::write(&p, &png).unwrap();
    let tool = ReadTool::new(std::sync::Arc::new(super::super::hashline::EditState::new()));
    let ctx = ToolCtx::new(&dir);
    let r = tool.execute(&json!({"path": "clipboard-12345"}), &ctx);
    assert!(r.ok, "{}", r.output);
    assert_eq!(r.images.len(), 1, "magic sniff must attach the image");
    assert_eq!(r.images[0].0, "image/png");
}

#[test]
fn other_binary_says_binary() {
    let dir = std::env::temp_dir().join("sca-read-img-test");
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("blob.bin");
    std::fs::write(&p, [0u8, 155, 1, 254, 0, 128, 9, 9]).unwrap();
    let tool = ReadTool::new(std::sync::Arc::new(super::super::hashline::EditState::new()));
    let ctx = ToolCtx::new(&dir);
    let r = tool.execute(&json!({"path": "blob.bin"}), &ctx);
    assert!(!r.ok);
    assert!(r.output.contains("binary file"), "{}", r.output);
}
