use crate::{
    codec::Decoder,
    frame::{Rect, Surface},
};
use flate2::{Compression, write::ZlibEncoder};
use std::io::Write;

#[test]
fn identical_partial_updates_publish_new_observations_and_changed_rows_preserve_older_frames() {
    let desktop = Rect::full(8, 5);
    let area = Rect::new(2, 1, 3, 3);
    let mut surface = Surface::new(8, 5).unwrap();
    surface
        .put(desktop, vec![[11; 3]; desktop.area()], "raw")
        .unwrap();
    let first = surface.publish().unwrap();
    let mut pixels = vec![[11; 3]; area.area()];
    surface.put(area, pixels.clone(), "hextile").unwrap();
    let same = surface.publish().unwrap();
    assert!(std::sync::Arc::ptr_eq(&same.image, &first.image));
    assert_eq!(same.updated, vec![area]);
    assert_eq!(same.encoding, "hextile");
    pixels[8] = [31, 32, 33];
    surface.put(area, pixels, "raw").unwrap();
    let changed = surface.publish().unwrap();
    assert_eq!(changed.image.get_pixel(4, 3).0, [31, 32, 33]);
    assert_eq!(same.image.get_pixel(4, 3).0, [11; 3]);
    assert_eq!(changed.image.get_pixel(2, 1).0, [11; 3]);
}

fn packed(data: &[u8]) -> Vec<u8> {
    let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
    z.write_all(data).unwrap();
    z.finish().unwrap()
}
#[tokio::test]
async fn negotiated_lossless_pixel_formats() {
    let pixels = [[17, 91, 203], [120, 22, 57]];
    let raw = [203, 91, 17, 0, 57, 22, 120, 0];
    let n = Rect::full(2, 1);
    let mut decoder = Decoder::default();
    assert_eq!(
        decoder.decode(&mut raw.as_slice(), n, 0).await.unwrap().0,
        pixels
    );
    let mut hex = vec![1];
    hex.extend(raw);
    assert_eq!(
        decoder.decode(&mut hex.as_slice(), n, 5).await.unwrap().0,
        pixels
    );
    let sub = [2 | 8 | 16, 203, 91, 17, 0, 1, 57, 22, 120, 0, 0x10, 0];
    assert_eq!(
        decoder.decode(&mut sub.as_slice(), n, 5).await.unwrap().0,
        pixels
    );
    let palette = packed(&[2, 203, 91, 17, 57, 22, 120, 0x40]);
    let mut zrle = (palette.len() as u32).to_be_bytes().to_vec();
    zrle.extend(palette);
    assert_eq!(
        decoder.decode(&mut zrle.as_slice(), n, 16).await.unwrap().0,
        pixels
    );
    let tight = [0, 17, 91, 203, 120, 22, 57];
    assert_eq!(
        decoder.decode(&mut tight.as_slice(), n, 7).await.unwrap().0,
        pixels
    );
    let palette = [0x40, 1, 1, 17, 91, 203, 120, 22, 57, 0x40];
    assert_eq!(
        decoder
            .decode(&mut palette.as_slice(), n, 7)
            .await
            .unwrap()
            .0,
        pixels
    );
    let fill = [0x80, 17, 91, 203];
    assert_eq!(
        decoder.decode(&mut fill.as_slice(), n, 7).await.unwrap().0,
        [[17, 91, 203]; 2]
    );
    assert!(decoder.decode(&mut [0x90].as_slice(), n, 7).await.is_err());
}
#[tokio::test]
async fn compressed_stream_bounds_and_palettes() {
    let colors: Vec<u8> = (0..18).collect();
    let block = packed(&colors);
    let mut wire = vec![0, block.len() as u8];
    wire.extend(&block);
    let mut decoder = Decoder::default();
    let r = Rect::full(3, 2);
    assert_eq!(
        decoder
            .decode(&mut wire.as_slice(), r, 7)
            .await
            .unwrap()
            .0
            .as_flattened(),
        colors
    );
    let oversize = packed(&[45; 128]);
    let mut wrong = vec![1, oversize.len() as u8];
    wrong.extend(oversize);
    assert!(decoder.decode(&mut wrong.as_slice(), r, 7).await.is_err());
    let bogus = [2 | 8 | 16, 0, 0, 0, 0, 1, 1, 2, 3, 0, 0xff, 0xff];
    assert!(decoder.decode(&mut bogus.as_slice(), r, 5).await.is_err());
}
#[test]
fn incomplete_copy_source_and_resize_never_publish_unknown_pixels() {
    let mut plane = Surface::new(3, 1).unwrap();
    plane
        .put(Rect::new(0, 0, 1, 1), vec![[1, 4, 7]], "raw")
        .unwrap();
    plane.copy(Rect::new(1, 0, 1, 1), 2, 0).unwrap();
    assert!(plane.publish().is_none());
    plane.copy(Rect::new(2, 0, 1, 1), 0, 0).unwrap();
    plane.copy(Rect::new(1, 0, 1, 1), 2, 0).unwrap();
    assert_eq!(
        plane.publish().unwrap().image.as_raw(),
        &vec![1, 4, 7, 1, 4, 7, 1, 4, 7]
    );
    assert!(Surface::new(65535, 65535).is_err());
}

#[tokio::test]
async fn rgb565_and_high_byte_compact_pixels_follow_server_layout() {
    use crate::pixel::Layout;
    let rgb565 = Layout::parse(&[16, 16, 0, 1, 0, 31, 0, 63, 0, 31, 11, 5, 0, 0, 0, 0]).unwrap();
    let mut d = Decoder::new(rgb565);
    let r = Rect::full(1, 1);
    for (encoding, data) in [
        (0, vec![0xc7, 0x62]),
        (5, vec![1, 0xc7, 0x62]),
        (7, vec![0x80, 0xc7, 0x62]),
    ] {
        assert_eq!(
            d.decode(&mut data.as_slice(), r, encoding).await.unwrap().0,
            [[99, 89, 58]]
        );
    }
    let upper = Layout::parse(&[32, 24, 1, 1, 0, 255, 0, 255, 0, 255, 24, 16, 8, 0, 0, 0]).unwrap();
    assert_eq!(upper.compact(&[15, 23, 102]), [15, 23, 102]);
    assert_eq!(upper.pixel(&[15, 23, 102, 0]), [15, 23, 102]);
    assert!(Layout::parse(&[0; 16]).is_err());
}

#[test]
fn overlapping_copy_and_partial_updates_preserve_published_snapshots() {
    let desktop = Rect::full(7, 5);
    let pattern: Vec<[u8; 3]> = (0..35).map(|i| [i * 3, 247 - i, i % 4]).collect();
    for (source, destination) in [
        ((0, 0), Rect::new(1, 0, 6, 5)),
        ((1, 0), Rect::new(0, 0, 6, 5)),
        ((0, 0), Rect::new(1, 1, 6, 4)),
        ((1, 1), Rect::new(0, 0, 6, 4)),
    ] {
        let mut surface = Surface::new(7, 5).unwrap();
        surface.put(desktop, pattern.clone(), "raw").unwrap();
        let first = surface.publish().unwrap();
        surface.copy(destination, source.0, source.1).unwrap();
        let second = surface.publish().unwrap();
        surface
            .put(Rect::new(0, 0, 1, 1), vec![[255; 3]], "raw")
            .unwrap();
        let third = surface.publish().unwrap();
        surface.put(desktop, vec![[0; 3]; 35], "tight").unwrap();
        let last = surface.publish().unwrap();
        assert_eq!(first.image.as_raw(), pattern.as_flattened());
        for (x, y, pixel) in second.image.enumerate_pixels() {
            let (sx, sy) = if destination.has(x, y) {
                (source.0 + x - destination.x, source.1 + y - destination.y)
            } else {
                (x, y)
            };
            assert_eq!(pixel.0, pattern[(sy * 7 + sx) as usize]);
            let patched = if (x, y) == (0, 0) { [255; 3] } else { pixel.0 };
            assert_eq!(third.image.get_pixel(x, y).0, patched);
        }
        assert!(last.image.as_raw().iter().all(|&b| b == 0));
    }
}

#[test]
fn partial_coverage_follows_overlapping_copy_with_unknown_source_pixels() {
    let mut surface = Surface::new(6, 1).unwrap();
    surface
        .put(Rect::new(1, 0, 2, 1), vec![[1; 3], [2; 3]], "raw")
        .unwrap();
    surface.copy(Rect::new(1, 0, 4, 1), 0, 0).unwrap();
    assert!(
        surface
            .publish_region(Some(Rect::new(1, 0, 2, 1)))
            .is_none()
    );
    let known = surface.publish_region(Some(Rect::new(2, 0, 2, 1))).unwrap();
    assert_eq!(known.image.get_pixel(2, 0).0, [1; 3]);
    assert_eq!(known.image.get_pixel(3, 0).0, [2; 3]);
    surface.copy(Rect::new(0, 0, 2, 1), 2, 0).unwrap();
    surface.copy(Rect::new(4, 0, 2, 1), 0, 0).unwrap();
    let full = surface.publish().unwrap();
    assert_eq!(
        full.image.as_raw(),
        [[1; 3], [2; 3], [1; 3], [2; 3], [1; 3], [2; 3]].as_flattened()
    );
}

#[test]
fn bulk_raw_unpacks_each_channel_order_and_endian_independently() {
    use crate::pixel::Layout;
    let rgb = [[255u8, 0, 129], [37, 197, 206], [0, 255, 4]];
    for shift in [[16, 8, 0], [0, 8, 16], [24, 16, 8], [8, 16, 24], [16, 0, 8]] {
        for endian in [0, 1] {
            let layout = Layout::parse(&[
                32, 24, endian, 1, 0, 255, 0, 255, 0, 255, shift[0], shift[1], shift[2], 0, 0, 0,
            ])
            .unwrap();
            let data: Vec<_> = rgb
                .iter()
                .flat_map(|p| {
                    let word = (u32::from(p[0]) << shift[0])
                        | (u32::from(p[1]) << shift[1])
                        | (u32::from(p[2]) << shift[2]);
                    if endian == 1 {
                        word.to_be_bytes()
                    } else {
                        word.to_le_bytes()
                    }
                })
                .collect();
            assert_eq!(layout.raw_pixels(&data), rgb);
            let compact: Vec<_> = data
                .chunks_exact(4)
                .flat_map(|pixel| {
                    let skip = if shift.contains(&24) { 0 } else { 3 };
                    let skip = if endian == 1 { 3 - skip } else { skip };
                    pixel
                        .iter()
                        .enumerate()
                        .filter_map(move |(n, value)| (n != skip).then_some(*value))
                })
                .collect();
            assert_eq!(layout.compact_pixels(&compact), rgb);
        }
    }
}

#[test]
fn comparison_and_external_roi_keep_exact_desktop_coordinates() {
    use crate::picture::Shot;
    use image::{ImageFormat, Rgb, RgbImage};
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("reference.png");
    let region = Rect::new(4, 2, 3, 2);
    let desktop = Rect::full(8, 6);
    let mut pixels = RgbImage::from_fn(3, 2, |x, y| Rgb([(x + 7 * y) as u8, 70, 255]));
    pixels.save_with_format(&file, ImageFormat::Png).unwrap();
    let before = Shot::external(&file, desktop, region).unwrap();
    // External cropped references store only the cropped pixels rather than a full-desktop canvas.
    assert_eq!(before.frame.image.dimensions(), (3, 2));
    assert_eq!(before.image_origin, (4, 2));
    pixels[(1, 1)].0[1] += 7;
    pixels[(2, 0)].0[0] += 128;
    pixels.save_with_format(&file, ImageFormat::Png).unwrap();
    let after = Shot::external(&file, desktop, region).unwrap();
    assert!(Shot::external(&file, desktop, Rect::new(4, 2, 2, 3)).is_err());
    assert!(Shot::external(&file, desktop, Rect::new(7, 5, 3, 2)).is_err());
    for (threshold, count, bounds) in [
        (0, 2, serde_json::json!([5, 2, 7, 4])),
        (7, 1, serde_json::json!([6, 2, 7, 3])),
        (128, 0, serde_json::Value::Null),
    ] {
        let diff = after.difference(&before, threshold).unwrap();
        assert_eq!(diff["max_channel_difference"], 128);
        assert_eq!(diff["changed_pixels"], count);
        assert_eq!(diff["changed_bbox"], bounds);
        assert_eq!(diff["total_pixels"], 6);
    }
    let same = before.difference(&before, 0).unwrap();
    assert_eq!(same["changed_pixels"], 0);
    assert_eq!(same["max_channel_difference"], 0);
}

#[test]
fn coverage_bitset_matches_reference_across_word_boundaries_and_overlapping_copies() {
    use crate::frame::Coverage;
    let w = 200u32;
    let h = 4u32;
    let mut surface = Surface::new(w, h).unwrap();
    let mut reference = vec![false; (w * h) as usize];
    for &(x, width) in &[(0u32, 13u32), (60, 11), (127, 2), (140, 30)] {
        let r = Rect::new(x, 0, width, h);
        surface
            .put(r, vec![[x as u8, width as u8, 9]; r.area()], "raw")
            .unwrap();
        for y in 0..h {
            for dx in 0..width {
                reference[(y * w + x + dx) as usize] = true;
            }
        }
    }
    for (src_x, dst_x, cw) in [
        (0u32, 1u32, 130u32),
        (5, 0, 129),
        (60, 64, 70),
        (64, 61, 70),
        (120, 121, 79),
    ] {
        let dst = Rect::new(dst_x, 0, cw, h);
        surface.copy(dst, src_x, 0).unwrap();
        for y in 0..h {
            let s = (y * w + src_x) as usize;
            let d = (y * w + dst_x) as usize;
            reference.copy_within(s..s + cw as usize, d);
        }
        for check_x in (0..w).step_by(17) {
            let cw = 17.min(w - check_x);
            let region = Rect::new(check_x, 0, cw, h);
            let expected = (0..h).all(|y| {
                let start = (y * w + check_x) as usize;
                reference[start..start + cw as usize].iter().all(|&b| b)
            });
            assert_eq!(
                surface.publish_region(Some(region)).is_some(),
                expected,
                "mismatch for region {region:?} after copy ({src_x} -> {dst_x}, {cw})"
            );
            // Re-dirty a single known pixel if published cleared dirty
            surface.copy(Rect::new(0, 0, 1, 1), 0, 0).unwrap();
        }
    }
    let mut cov = Coverage::new(Rect::full(1920, 1080));
    for ty in (0..1080).step_by(64) {
        for tx in (0..1920).step_by(64) {
            cov.mark(Rect::new(tx, ty, 64.min(1920 - tx), 64.min(1080 - ty)));
        }
    }
    assert!(cov.complete());
}

#[test]
fn content_blocks_and_integer_zoom_preserve_exact_semantics() {
    use crate::frame::Frame;
    use crate::picture::{Reply, Shot};
    use image::{Rgb, RgbImage, imageops};
    use serde_json::json;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let reply = Reply {
        data: json!({"ok": true}),
        images: vec![
            (String::new(), json!({"format": "png"}), vec![1, 2, 3, 4]),
            ("detail".into(), json!({"format": "jpeg"}), vec![5, 6, 7]),
        ],
    };
    let blocks = reply.content_blocks();
    assert_eq!(blocks.len(), 4);
    assert!(
        matches!(&blocks[1], rmcp::model::ContentBlock::Image(img) if img.mime_type == "image/png")
    );
    assert!(
        matches!(&blocks[3], rmcp::model::ContentBlock::Image(img) if img.mime_type == "image/jpeg")
    );

    let img = RgbImage::from_fn(9, 7, |x, y| {
        Rgb([(x * 23) as u8, (y * 31) as u8, (x + y) as u8])
    });
    let expected_zoom = imageops::resize(&img, 9 * 3, 7 * 3, imageops::FilterType::Nearest);
    let shot = Shot {
        frame: Frame {
            image: Arc::new(img),
            received: Instant::now(),
            updated: vec![Rect::full(9, 7)],
            encoding: "raw",
        },
        desktop: Rect::full(9, 7),
        bounds: Rect::full(9, 7),
        image_origin: (0, 0),
        id: "z:1".into(),
        received_bytes: 0,
        duration: Duration::ZERO,
        source: "framebuffer-update",
    };
    let mut out = Reply::json(json!({"image_metadata": {}}));
    shot.add_image(
        &mut out,
        "z",
        shot.frame.image.as_ref(),
        Rect::full(9, 7),
        3,
        "original",
    )
    .unwrap();
    let decoded = image::load_from_memory(&out.images[0].2)
        .unwrap()
        .into_rgb8();
    assert_eq!(decoded, expected_zoom);
}

#[tokio::test]
async fn decode_to_surface_handles_unique_and_shared_buffers_across_encodings() {
    let r = Rect::full(2, 1);
    let pixels = [[17u8, 91, 203], [120, 22, 57]];
    let raw = [203u8, 91, 17, 0, 57, 22, 120, 0];
    let sub = [2 | 8 | 16, 203, 91, 17, 0, 1, 57, 22, 120, 0, 0x10, 0];
    let pal = packed(&[2, 203, 91, 17, 57, 22, 120, 0x40]);
    let mut zrle = (pal.len() as u32).to_be_bytes().to_vec();
    zrle.extend(pal);
    let tight_pal = [0x40, 1, 1, 17, 91, 203, 120, 22, 57, 0x40];

    let mut decoder = Decoder::default();
    let mut surface = Surface::new(2, 1).unwrap();
    // First write on unique surface (direct write path)
    decoder
        .decode_to_surface(&mut raw.as_slice(), r, 0, &mut surface)
        .await
        .unwrap();
    let first = surface.publish().unwrap();
    assert_eq!(first.image.as_raw(), pixels.as_flattened());
    // Subsequent identical writes while `first` holds an Arc (COW shortcut path)
    for (enc, wire) in [
        (5, sub.as_slice()),
        (16, zrle.as_slice()),
        (7, tight_pal.as_slice()),
    ] {
        let mut cursor = wire;
        decoder
            .decode_to_surface(&mut cursor, r, enc, &mut surface)
            .await
            .unwrap();
        let next = surface.publish().unwrap();
        assert!(std::sync::Arc::ptr_eq(&next.image, &first.image));
    }
}
