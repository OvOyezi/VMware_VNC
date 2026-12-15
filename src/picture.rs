use crate::{
    frame::{Frame, MAX_PIXELS, Rect},
    rfb::monotonic,
};
use anyhow::{Result, ensure};
use base64ct::{Base64, Encoding};
use image::{
    ExtendedColorType, ImageDecoder, ImageEncoder, RgbImage,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};
use rmcp::model::{ContentBlock, ImageContent, MetaObject};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    Png,
    Jpeg,
}

impl ImageFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Point {
    pub x: u32,
    pub y: u32,
}

#[derive(Clone)]
pub struct InspectOptions {
    pub points: Vec<Point>,
    pub detail_region: Option<Rect>,
    pub zoom: u32,
    pub pixel_threshold: u8,
}

#[derive(Clone)]
pub struct Shot {
    pub frame: Frame,
    pub desktop: Rect,
    pub bounds: Rect,
    pub image_origin: (u32, u32),
    pub id: String,
    pub received_bytes: u64,
    pub duration: Duration,
    pub source: &'static str,
}

pub struct Reply {
    pub data: Value,
    pub images: Vec<(String, Value, Vec<u8>)>,
}

impl Reply {
    pub fn json(value: Value) -> Self {
        Self {
            data: value,
            images: vec![],
        }
    }

    pub fn content_blocks(&self) -> Vec<ContentBlock> {
        let mut blocks = Vec::with_capacity(1 + self.images.len() * 2);
        blocks.push(ContentBlock::text(self.data.to_string()));
        for (name, metadata, buf) in &self.images {
            if !name.is_empty() {
                blocks.push(ContentBlock::text(metadata.to_string()));
            }
            let mut meta = MetaObject::new();
            meta.insert(
                "codex/imageDetail".to_owned(),
                Value::String("original".to_owned()),
            );
            let mime = format!("image/{}", metadata["format"].as_str().unwrap_or("png"));
            blocks.push(ContentBlock::Image(
                ImageContent::new(Base64::encode_string(buf), mime).with_meta(meta),
            ));
        }
        blocks
    }
}

fn encode(img: &RgbImage, kind: ImageFormat, quality: u8) -> Result<Vec<u8>> {
    ensure!(
        (1..=100).contains(&quality),
        "quality must be 1 through 100"
    );
    let raw_len = img.as_raw().len();
    match kind {
        ImageFormat::Png => {
            let mut out = Vec::with_capacity((raw_len / 6).clamp(4096, 1024 * 1024));
            PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Paeth)
                .write_image(img, img.width(), img.height(), ExtendedColorType::Rgb8)?;
            Ok(out)
        }
        ImageFormat::Jpeg => {
            let mut out = Vec::with_capacity((raw_len / 12).clamp(4096, 512 * 1024));
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality).encode(
                img,
                img.width(),
                img.height(),
                ExtendedColorType::Rgb8,
            )?;
            Ok(out)
        }
    }
}

fn digest(img: &RgbImage, prefix: &[u8], ints: &[u32]) -> String {
    let mut h = Sha256::new();
    h.update(prefix);
    for n in ints {
        h.update(n.to_be_bytes());
    }
    h.update(img.as_raw());
    format!("{:x}", h.finalize())
}

fn digest_region(img: &RgbImage, local: Rect, prefix: &[u8], ints: &[u32]) -> String {
    if local == Rect::full(img.width(), img.height()) {
        return digest(img, prefix, ints);
    }
    let mut h = Sha256::new();
    h.update(prefix);
    for n in ints {
        h.update(n.to_be_bytes());
    }
    let raw = img.as_raw();
    let stride = img.width() as usize * 3;
    let row_bytes = local.width as usize * 3;
    let x_off = local.x as usize * 3;
    for y in local.y..local.y + local.height {
        let start = y as usize * stride + x_off;
        h.update(&raw[start..start + row_bytes]);
    }
    format!("{:x}", h.finalize())
}

fn crop(img: &RgbImage, local: Rect) -> Cow<'_, RgbImage> {
    if local == Rect::full(img.width(), img.height()) {
        return Cow::Borrowed(img);
    }
    let stride = img.width() as usize * 3;
    let row_bytes = local.width as usize * 3;
    let x_off = local.x as usize * 3;
    let mut bytes = Vec::with_capacity(local.area() * 3);
    let raw = img.as_raw();
    for y in local.y..local.y + local.height {
        let start = y as usize * stride + x_off;
        bytes.extend_from_slice(&raw[start..start + row_bytes]);
    }
    Cow::Owned(RgbImage::from_raw(local.width, local.height, bytes).unwrap())
}

fn zoom_nearest(img: &RgbImage, zoom: u32) -> RgbImage {
    let (sw, sh) = img.dimensions();
    let z = zoom as usize;
    let dw = sw as usize * z;
    let dh = sh as usize * z;
    let row_bytes = dw * 3;
    let mut out = vec![0u8; row_bytes * dh];
    let src_raw = img.as_raw();
    let src_stride = sw as usize * 3;
    for sy in 0..sh as usize {
        let src_row = &src_raw[sy * src_stride..(sy + 1) * src_stride];
        let base = sy * z * row_bytes;
        let dst_pixels = out[base..base + row_bytes].as_chunks_mut::<3>().0;
        let mut col = 0usize;
        for &px in src_row.as_chunks::<3>().0 {
            dst_pixels[col..col + z].fill(px);
            col += z;
        }
        for copy in 1..z {
            out.copy_within(base..base + row_bytes, base + copy * row_bytes);
        }
    }
    RgbImage::from_raw(sw * zoom, sh * zoom, out).unwrap()
}

struct RenderedImage {
    name: &'static str,
    mapping: Value,
    meta: Value,
    buf: Vec<u8>,
}

fn render_image(
    name: &'static str,
    img: &RgbImage,
    r: Rect,
    zoom: u32,
    semantics: &'static str,
    desktop_w: u32,
    desktop_h: u32,
) -> Result<RenderedImage> {
    let resized;
    let target = if zoom == 1 {
        img
    } else {
        resized = zoom_nearest(img, zoom);
        &resized
    };
    let buf = encode(target, ImageFormat::Png, 80)?;
    let sha = digest(target, &[], &[target.width(), target.height()]);
    let mapping = json!({
        "origin_x": r.x,
        "origin_y": r.y,
        "source_width": r.width,
        "source_height": r.height,
        "output_width": target.width(),
        "output_height": target.height(),
        "scale": zoom,
        "color_semantics": semantics
    });
    let meta = json!({
        "image_kind": name,
        "mapping": mapping,
        "format": "png",
        "width": target.width(),
        "height": target.height(),
        "bytes": buf.len(),
        "desktop_width": desktop_w,
        "desktop_height": desktop_h,
        "origin_x": r.x,
        "origin_y": r.y,
        "lossless": true,
        "source_pixel_format": "RGB8",
        "color_semantics": semantics,
        "display_scale": zoom,
        "source_rgb_sha256": sha
    });
    Ok(RenderedImage {
        name,
        mapping,
        meta,
        buf,
    })
}

struct ImageSlice<'a> {
    raw: &'a [u8],
    stride: usize,
    origin: (u32, u32),
}

fn diff_rows(
    now_img: ImageSlice<'_>,
    old_img: ImageSlice<'_>,
    b: Rect,
    y_start: u32,
    y_end: u32,
    thresh: u8,
) -> (u64, u8, [u32; 4]) {
    let mut count = 0u64;
    let mut max_delta = 0u8;
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let now_x = (b.x - now_img.origin.0) as usize * 3;
    let old_x = (b.x - old_img.origin.0) as usize * 3;
    let row_bytes = b.width as usize * 3;
    for y in y_start..y_end {
        let now_start = (y - now_img.origin.1) as usize * now_img.stride + now_x;
        let old_start = (y - old_img.origin.1) as usize * old_img.stride + old_x;
        let now = &now_img.raw[now_start..now_start + row_bytes];
        let old = &old_img.raw[old_start..old_start + row_bytes];
        if now == old {
            continue;
        }
        let mut row_min = u32::MAX;
        let mut row_max = 0u32;
        for (i, (a, p)) in now
            .as_chunks::<3>()
            .0
            .iter()
            .zip(old.as_chunks::<3>().0)
            .enumerate()
        {
            if a != p {
                let delta = a[0]
                    .abs_diff(p[0])
                    .max(a[1].abs_diff(p[1]))
                    .max(a[2].abs_diff(p[2]));
                max_delta = max_delta.max(delta);
                if delta > thresh {
                    count += 1;
                    let idx = i as u32;
                    if row_min == u32::MAX {
                        row_min = idx;
                    }
                    row_max = idx + 1;
                }
            }
        }
        if row_min != u32::MAX {
            min_x = min_x.min(b.x + row_min);
            max_x = max_x.max(b.x + row_max);
            if min_y == u32::MAX {
                min_y = y;
            }
            max_y = y + 1;
        }
    }
    (count, max_delta, [min_x, min_y, max_x, max_y])
}

impl Shot {
    fn local_rect(&self, r: Rect) -> Rect {
        Rect::new(
            r.x - self.image_origin.0,
            r.y - self.image_origin.1,
            r.width,
            r.height,
        )
    }

    fn pixel(&self, x: u32, y: u32) -> [u8; 3] {
        self.frame
            .image
            .get_pixel(x - self.image_origin.0, y - self.image_origin.1)
            .0
    }

    fn crop_rect(&self, r: Rect) -> Cow<'_, RgbImage> {
        crop(&self.frame.image, self.local_rect(r))
    }

    pub fn view(&self, area: Rect) -> Result<Self> {
        ensure!(
            self.bounds.contains(area),
            "requested area is outside the stored image"
        );
        let mut copy = self.clone();
        copy.bounds = area;
        Ok(copy)
    }

    pub fn screenshot(&self, format: ImageFormat, quality: u8) -> Result<Reply> {
        let b = self.bounds;
        let img = self.crop_rect(b);
        let data = encode(&img, format, quality)?;
        let sha = digest(&img, &[], &[b.width, b.height]);
        let kind = format.as_str();
        let meta = json!({
            "desktop_width": self.desktop.width,
            "desktop_height": self.desktop.height,
            "origin_x": b.x,
            "origin_y": b.y,
            "width": b.width,
            "height": b.height,
            "format": kind,
            "bytes": data.len(),
            "capture_seconds": self.duration.as_secs_f64(),
            "transport_bytes": self.received_bytes,
            "wire_encoding": self.frame.encoding,
            "frame_id": self.id,
            "frame_received_monotonic": monotonic(self.frame.received),
            "updated_regions": self.frame.updated.iter().map(|r| r.array()).collect::<Vec<_>>(),
            "capture_source": self.source,
            "lossless": format == ImageFormat::Png,
            "display_scale": 1,
            "color_semantics": "original",
            "source_rgb_sha256": sha,
            "source_pixel_format": "RGB8",
            "frame_age_seconds": self.frame.received.elapsed().as_secs_f64()
        });
        Ok(Reply {
            data: meta.clone(),
            images: vec![(String::new(), meta, data)],
        })
    }

    pub fn difference(&self, other: &Shot, threshold: u8) -> Result<Value> {
        ensure!(
            other.desktop == self.desktop && other.bounds.contains(self.bounds),
            "reference dimensions or region do not match"
        );
        let b = self.bounds;
        let mut count = 0u64;
        let mut max_delta = 0u8;
        let mut bbox = [u32::MAX, u32::MAX, 0, 0];
        let same_backing = Arc::ptr_eq(&self.frame.image, &other.frame.image)
            && self.image_origin == other.image_origin;
        if !same_backing {
            let now_slice = ImageSlice {
                raw: self.frame.image.as_raw(),
                stride: self.frame.image.width() as usize * 3,
                origin: self.image_origin,
            };
            let old_slice = ImageSlice {
                raw: other.frame.image.as_raw(),
                stride: other.frame.image.width() as usize * 3,
                origin: other.image_origin,
            };
            let threads = if b.area() >= 262_144 && b.height >= 64 {
                std::thread::available_parallelism()
                    .map(|n| n.get().clamp(1, 8))
                    .unwrap_or(1)
            } else {
                1
            };
            if threads <= 1 {
                (count, max_delta, bbox) =
                    diff_rows(now_slice, old_slice, b, b.y, b.y + b.height, threshold);
            } else {
                let chunk = b.height.div_ceil(threads as u32);
                let partials: Vec<_> = std::thread::scope(|s| {
                    let mut handles = Vec::with_capacity(threads);
                    let mut y = b.y;
                    let y_limit = b.y + b.height;
                    while y < y_limit {
                        let y_end = (y + chunk).min(y_limit);
                        let ns = ImageSlice {
                            raw: now_slice.raw,
                            stride: now_slice.stride,
                            origin: now_slice.origin,
                        };
                        let os = ImageSlice {
                            raw: old_slice.raw,
                            stride: old_slice.stride,
                            origin: old_slice.origin,
                        };
                        handles.push(s.spawn(move || diff_rows(ns, os, b, y, y_end, threshold)));
                        y = y_end;
                    }
                    handles.into_iter().map(|h| h.join().unwrap()).collect()
                });
                for (c, md, bb) in partials {
                    count += c;
                    max_delta = max_delta.max(md);
                    if c > 0 {
                        bbox[0] = bbox[0].min(bb[0]);
                        bbox[1] = bbox[1].min(bb[1]);
                        bbox[2] = bbox[2].max(bb[2]);
                        bbox[3] = bbox[3].max(bb[3]);
                    }
                }
            }
        }
        Ok(json!({
            "changed_pixels": count,
            "total_pixels": b.area(),
            "changed_ratio": count as f64 / b.area() as f64,
            "max_channel_difference": max_delta,
            "changed_bbox": if count > 0 { Some(bbox) } else { None }
        }))
    }

    fn frame_info(&self) -> Value {
        let r = self.bounds;
        let dw = self.desktop.width;
        let dh = self.desktop.height;
        json!({
            "desktop_width": dw,
            "desktop_height": dh,
            "origin_x": r.x,
            "origin_y": r.y,
            "width": r.width,
            "height": r.height,
            "rgb_sha256": digest_region(
                &self.frame.image,
                self.local_rect(r),
                b"vnc-inspection-rgb-v1\0",
                &[dw, dh, r.width, r.height, r.x, r.y]
            )
        })
    }

    #[cfg(test)]
    pub fn add_image(
        &self,
        out: &mut Reply,
        name: &'static str,
        img: impl std::borrow::Borrow<RgbImage>,
        r: Rect,
        zoom: u32,
        semantics: &'static str,
    ) -> Result<()> {
        let rendered = render_image(
            name,
            img.borrow(),
            r,
            zoom,
            semantics,
            self.desktop.width,
            self.desktop.height,
        )?;
        out.data["image_metadata"][rendered.name] = rendered.mapping;
        out.images
            .push((rendered.name.to_owned(), rendered.meta, rendered.buf));
        Ok(())
    }

    pub fn inspect(&self, opts: &InspectOptions, reference: Option<&Shot>) -> Result<Reply> {
        ensure!((1..=8).contains(&opts.zoom), "zoom must be 1 through 8");
        ensure!(opts.points.len() <= 256, "too many sample points");
        let reference = reference.map(|s| s.view(self.bounds)).transpose()?;
        let comparison = reference
            .as_ref()
            .map(|s| self.difference(s, opts.pixel_threshold))
            .transpose()?;
        let mut points = Vec::with_capacity(opts.points.len());
        for point in &opts.points {
            ensure!(
                self.bounds.has(point.x, point.y),
                "point outside inspected region"
            );
            let rgb = self.pixel(point.x, point.y);
            let mut record = json!({"x": point.x, "y": point.y, "rgb": rgb});
            if let Some(s) = &reference {
                let before = s.pixel(point.x, point.y);
                record["before_rgb"] = json!(before);
                record["delta_rgb"] = json!(std::array::from_fn::<_, 3, _>(
                    |i| i16::from(rgb[i]) - i16::from(before[i])
                ));
            }
            points.push(record);
        }
        let mut detail = opts.detail_region;
        let automatic = detail.is_none();
        let mut truncated = false;
        if detail.is_none()
            && let Some(b) = comparison
                .as_ref()
                .and_then(|c| c["changed_bbox"].as_array())
        {
            let n = |i: usize| b[i].as_u64().unwrap() as u32;
            let x = n(0).saturating_sub(8).max(self.bounds.x);
            let y = n(1).saturating_sub(8).max(self.bounds.y);
            let w = (n(2) + 8).min(self.bounds.x + self.bounds.width) - x;
            let h = (n(3) + 8).min(self.bounds.y + self.bounds.height) - y;
            truncated = w > 256 || h > 256;
            detail = Some(Rect::new(x, y, w.min(256), h.min(256)));
        }
        if let Some(r) = detail {
            ensure!(
                self.bounds.contains(r)
                    && r.width <= 512
                    && r.height <= 512
                    && r.area() * opts.zoom as usize * opts.zoom as usize <= 4_194_304,
                "invalid or oversized detail region"
            );
        }

        let current_crop = self.crop_rect(self.bounds);
        let dw = self.desktop.width;
        let dh = self.desktop.height;
        let detail_now = detail.map(|r| (r, self.crop_rect(r)));
        let detail_ref_and_diff = detail_now.as_ref().and_then(|(r, now)| {
            reference.as_ref().map(|ref_shot| {
                let old = ref_shot.crop_rect(*r);
                let mut diff_bytes = vec![0u8; now.as_raw().len()];
                for ((d, &a), &b) in diff_bytes.iter_mut().zip(now.as_raw()).zip(old.as_raw()) {
                    *d = a.abs_diff(b).saturating_mul(16);
                }
                let diff = RgbImage::from_raw(r.width, r.height, diff_bytes).unwrap();
                (
                    *r,
                    old,
                    diff,
                    ref_shot.desktop.width,
                    ref_shot.desktop.height,
                )
            })
        });

        let current_img_ref = current_crop.as_ref();
        let current_bounds = self.bounds;
        let frame_info = json!({
            "desktop_width": dw,
            "desktop_height": dh,
            "origin_x": current_bounds.x,
            "origin_y": current_bounds.y,
            "width": current_bounds.width,
            "height": current_bounds.height,
            "rgb_sha256": digest(
                current_img_ref,
                b"vnc-inspection-rgb-v1\0",
                &[dw, dh, current_bounds.width, current_bounds.height, current_bounds.x, current_bounds.y]
            )
        });
        let reference_info = reference.as_ref().map(|ref_shot| {
            let same_ptr = Arc::ptr_eq(&self.frame.image, &ref_shot.frame.image)
                && self.image_origin == ref_shot.image_origin;
            if same_ptr {
                frame_info.clone()
            } else {
                ref_shot.frame_info()
            }
        });

        let zoom = opts.zoom;
        let rendered_images = if detail_now.is_none() {
            vec![render_image(
                "current",
                current_img_ref,
                current_bounds,
                1,
                "original",
                dw,
                dh,
            )]
        } else {
            std::thread::scope(|s| {
                let current_job = s.spawn(move || {
                    render_image(
                        "current",
                        current_img_ref,
                        current_bounds,
                        1,
                        "original",
                        dw,
                        dh,
                    )
                });
                let detail_cur_job = detail_now.as_ref().map(|(r, now)| {
                    let r = *r;
                    let img_ref = now.as_ref();
                    s.spawn(move || {
                        render_image("detail_current", img_ref, r, zoom, "original", dw, dh)
                    })
                });
                let detail_pair_jobs =
                    detail_ref_and_diff
                        .as_ref()
                        .map(|(r, old, diff, ref_dw, ref_dh)| {
                            let r = *r;
                            let old_ref = old.as_ref();
                            let diff_ref = diff;
                            let ref_dw = *ref_dw;
                            let ref_dh = *ref_dh;
                            let detail_ref = s.spawn(move || {
                                render_image(
                                    "detail_reference",
                                    old_ref,
                                    r,
                                    zoom,
                                    "original",
                                    ref_dw,
                                    ref_dh,
                                )
                            });
                            let diff_job = s.spawn(move || {
                                render_image(
                                    "difference_amplified",
                                    diff_ref,
                                    r,
                                    zoom,
                                    "altered: per-channel absolute difference multiplied by 16 and clipped to 255",
                                    dw,
                                    dh,
                                )
                            });
                            (detail_ref, diff_job)
                        });
                let mut imgs = Vec::with_capacity(4);
                imgs.push(current_job.join().unwrap());
                if let Some(job) = detail_cur_job {
                    imgs.push(job.join().unwrap());
                }
                if let Some((detail_ref, diff_job)) = detail_pair_jobs {
                    imgs.push(detail_ref.join().unwrap());
                    imgs.push(diff_job.join().unwrap());
                }
                imgs
            })
        };

        let mut out = Reply::json(json!({
            "frame": frame_info,
            "reference": reference_info,
            "comparison": comparison,
            "points": points,
            "detail_region": detail.map(|r| r.array()),
            "detail_selection": {
                "automatic": automatic,
                "reason": if automatic { "changed_bbox" } else { "explicit" },
                "truncated": truncated,
                "truncation_reasons": if truncated { vec!["size_limit"] } else { vec![] }
            },
            "zoom": zoom,
            "pixel_threshold": opts.pixel_threshold,
            "image_metadata": {}
        }));
        for item in rendered_images {
            let rendered = item?;
            out.data["image_metadata"][rendered.name] = rendered.mapping;
            out.images
                .push((rendered.name.to_owned(), rendered.meta, rendered.buf));
        }
        for (name, meta, _) in &mut out.images {
            let origin = if name == "detail_reference" {
                reference.as_ref().unwrap()
            } else {
                self
            };
            meta["frame_id"] = origin.id.clone().into();
            meta["frame_received_monotonic"] = monotonic(origin.frame.received).into();
        }
        Ok(out)
    }

    pub fn external(path: &std::path::Path, desktop: Rect, region: Rect) -> Result<Self> {
        ensure!(
            desktop.contains(region) && desktop.area() <= MAX_PIXELS,
            "reference dimensions do not match"
        );
        let file = std::fs::File::open(path)?;
        ensure!(
            file.metadata()?.len() <= 20 * 1024 * 1024,
            "reference file exceeds 20 MiB"
        );
        let reader =
            image::ImageReader::new(std::io::BufReader::new(file)).with_guessed_format()?;
        ensure!(
            matches!(
                reader.format(),
                Some(image::ImageFormat::Png | image::ImageFormat::Jpeg)
            ),
            "reference must be PNG or JPEG"
        );
        let decoder = reader.into_decoder()?;
        ensure!(
            decoder.dimensions() == (region.width, region.height),
            "reference dimensions do not match"
        );
        let img = image::DynamicImage::from_decoder(decoder)?.into_rgb8();
        Ok(Self {
            frame: Frame {
                image: Arc::new(img),
                received: Instant::now(),
                updated: vec![],
                encoding: "raw",
            },
            desktop,
            bounds: region,
            image_origin: (region.x, region.y),
            id: "file".into(),
            received_bytes: 0,
            duration: Duration::ZERO,
            source: "file",
        })
    }
}
