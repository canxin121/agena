use super::*;

fn transfer() -> PreparedMediaTransfer {
    from_bytes("notes.txt", b"prepared in worker\n".to_vec(), None)
        .unwrap()
        .into()
}

#[test]
fn sandbox_media_roundtrip_retains_original_bytes_without_changing_public_metadata() {
    let transfer = transfer();
    let encoded = serde_json::to_vec(&transfer).unwrap();
    let decoded: PreparedMediaTransfer = serde_json::from_slice(&encoded).unwrap();
    let prepared = decoded.into_prepared().unwrap();
    assert_eq!(prepared.bytes, b"prepared in worker\n");
    assert_eq!(prepared.size_bytes, prepared.bytes.len() as u64);
    assert_eq!(prepared.kind, AttachmentKind::File);
    let public = serde_json::to_value(prepared).unwrap();
    assert!(public.get("bytes").is_none());
    assert!(public.get("bytes_base64").is_none());
}

#[test]
fn sandbox_media_rejects_mismatched_hash_and_byte_count() {
    let mut data = transfer();
    data.sha256 = "0".repeat(64);
    assert!(data.into_prepared().unwrap_err().contains("SHA-256"));
    let mut data = transfer();
    data.size_bytes += 1;
    assert!(data.into_prepared().unwrap_err().contains("byte count"));
    let mut data = transfer();
    data.size_bytes = MAX_MEDIA_BYTES as u64 + 1;
    assert!(data.into_prepared().unwrap_err().contains("20 MiB"));
}

#[test]
fn sandbox_media_rejects_untrusted_metadata_before_parent_binding() {
    let mut data = transfer();
    data.filename = "../outside.txt".into();
    assert!(data.into_prepared().unwrap_err().contains("filename"));
    let mut data = transfer();
    data.kind = AttachmentKind::Image;
    assert!(data.into_prepared().unwrap_err().contains("MIME"));
    let mut data = transfer();
    data.kind = AttachmentKind::Image;
    data.mime = "image/png".into();
    data.width = Some(20_000);
    data.height = Some(20_000);
    assert!(data.into_prepared().unwrap_err().contains("dimensions"));
}

#[test]
fn typescript_and_code_files_with_browser_media_mime_prepare_as_text_files() {
    let ts = from_bytes(
        "src/app.ts",
        b"export const answer: number = 42;\n".to_vec(),
        Some("video/mp2t"),
    )
    .unwrap();
    assert_eq!(ts.kind, AttachmentKind::File);
    assert_eq!(ts.mime, "text/plain");

    let go_mod = from_bytes(
        "go.mod",
        b"module example.com/app\n".to_vec(),
        Some("audio/x-mod"),
    )
    .unwrap();
    assert_eq!(go_mod.kind, AttachmentKind::File);
    assert_eq!(go_mod.mime, "text/plain");
}

#[test]
fn transcode_image_to_jpeg_flattens_alpha_to_white_and_resizes() {
    // 1. Transparent 4x4 RGBA PNG should flatten to near-white JPEG.
    let mut img = image::RgbaImage::new(4, 4);
    for (x, y, pixel) in img.enumerate_pixels_mut() {
        *pixel = if x < 2 && y < 2 {
            image::Rgba([0, 0, 0, 0]) // fully transparent -> white
        } else {
            image::Rgba([20, 120, 220, 255]) // opaque blue
        };
    }
    let mut png_bytes = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .unwrap();

    let jpeg = transcode_image_to_jpeg(&png_bytes, 2560, 82).unwrap();
    assert_eq!(jpeg.width, 4);
    assert_eq!(jpeg.height, 4);
    assert!(jpeg.bytes.starts_with(&[0xFF, 0xD8, 0xFF]));
    let decoded = image::load_from_memory_with_format(&jpeg.bytes, image::ImageFormat::Jpeg)
        .unwrap()
        .to_rgb8();
    let corner = decoded.get_pixel(0, 0).0;
    assert!(
        corner[0] > 200 && corner[1] > 200 && corner[2] > 200,
        "transparent corner should flatten to white, got {corner:?}"
    );

    // 2. Oversized image should downscale preserving aspect ratio.
    let wide = image::RgbImage::from_pixel(400, 200, image::Rgb([100, 150, 200]));
    let mut wide_png = Vec::new();
    image::DynamicImage::ImageRgb8(wide)
        .write_to(
            &mut std::io::Cursor::new(&mut wide_png),
            image::ImageFormat::Png,
        )
        .unwrap();
    let resized = transcode_image_to_jpeg(&wide_png, 100, 82).unwrap();
    assert_eq!(resized.width, 100);
    assert_eq!(resized.height, 50);
    assert!(resized.bytes.starts_with(&[0xFF, 0xD8, 0xFF]));
}
