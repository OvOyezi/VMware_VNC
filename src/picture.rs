use crate::{
    api::Fields,
    frame::{Frame, MAX_PIXELS, Rect},
    rfb::monotonic,
};
use anyhow::{Context, Result, ensure};
use base64ct::{Base64, Encoding};
use image::{
    ExtendedColorType, ImageDecoder, ImageEncoder, RgbImage,
    codecs::png::{CompressionType, FilterType, PngEncoder},
    imageops,
};
use rmcp::model::{ContentBlock, ImageContent, MetaObject};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    borrow::{Borrow, Cow},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct Shot {
    pub frame: Frame,
    pub bounds: Rect,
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
    pub fn content(&self) -> Vec<Value> {
        let mut blocks = vec![json!({"type":"text","text":self.data.to_string()})];
        for (name, metadata, buf) in &self.images {
            if !name.is_empty() {
                blocks.push(json!({"type":"text","text":metadata.to_string()}));
            }
            blocks.push(json!({"type":"image","mimeType":format!("image/{}",metadata["format"].as_str().unwrap_or("png")),"data":Base64::encode_string(buf),"_meta":{"codex/imageDetail":"original"}}));
        }
        blocks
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
fn encode(img: &RgbImage, kind: &str, quality: i64) -> Result<Vec<u8>> {
    ensure!((1..=95).contains(&quality), "quality must be 1 through 95");
    let raw_len = img.as_raw().len();
    match kind {
        "png" => {
            let mut out = Vec::with_capacity((raw_len / 6).clamp(4096, 1024 * 1024));
            PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Paeth)
                .write_image(img, img.width(), img.height(), ExtendedColorType::Rgb8)?;
            Ok(out)
        }
        "jpeg" => {
            let mut out = Vec::with_capacity((raw_len / 12).clamp(4096, 512 * 1024));
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality as u8).encode(
                img,
                img.width(),
                img.height(),
                ExtendedColorType::Rgb8,
            )?;
            Ok(out)
        }
        _ => anyhow::bail!("unknown image format"),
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
fn digest_region(img: &RgbImage, r: Rect, prefix: &[u8], ints: &[u32]) -> String {
    if r == Rect::full(img.width(), img.height()) {
        return digest(img, prefix, ints);
    }
    let mut h = Sha256::new();
    h.update(prefix);
    for n in ints {
        h.update(n.to_be_bytes());
    }
    let raw = img.as_raw();
    let stride = img.width() as usize * 3;
    let row_bytes = r.width as usize * 3;
    let x_off = r.x as usize * 3;
    for y in r.y..r.y + r.height {
        let start = y as usize * stride + x_off;
        h.update(&raw[start..start + row_bytes]);
    }
    format!("{:x}", h.finalize())
}
fn crop(img: &RgbImage, r: Rect) -> Cow<'_, RgbImage> {
    if r == Rect::full(img.width(), img.height()) {
        return Cow::Borrowed(img);
    }
    let stride = img.width() as usize * 3;
    let row_bytes = r.width as usize * 3;
    let x_off = r.x as usize * 3;
    let mut bytes = Vec::with_capacity(r.area() * 3);
    let raw = img.as_raw();
    for y in r.y..r.y + r.height {
        let start = y as usize * stride + x_off;
        bytes.extend_from_slice(&raw[start..start + row_bytes]);
    }
    Cow::Owned(RgbImage::from_raw(r.width, r.height, bytes).unwrap())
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
    let (buf, sha) = if target.as_raw().len() >= 196_608 {
        let (w, h) = (target.width(), target.height());
        std::thread::scope(|s| {
            let hash_job = s.spawn(|| digest(target, &[], &[w, h]));
            let encoded = encode(target, "png", 80);
            (encoded, hash_job.join().unwrap())
        })
    } else {
        let encoded = encode(target, "png", 80);
        let sha = digest(target, &[], &[target.width(), target.height()]);
        (encoded, sha)
    };
    let buf = buf?;
    let mapping = json!({"origin_x":r.x,"origin_y":r.y,"source_width":r.width,"source_height":r.height,"output_width":target.width(),"output_height":target.height(),"scale":zoom,"color_semantics":semantics});
    let meta = json!({"image_kind":name,"mapping":mapping,"format":"png","width":target.width(),"height":target.height(),"bytes":buf.len(),"desktop_width":desktop_w,"desktop_height":desktop_h,"origin_x":r.x,"origin_y":r.y,"lossless":true,"source_pixel_format":"RGB8","color_semantics":semantics,"display_scale":zoom,"source_rgb_sha256":sha});
    Ok(RenderedImage {
        name,
        mapping,
        meta,
        buf,
    })
}

fn diff_rows(
    now_raw: &[u8],
    old_raw: &[u8],
    stride: usize,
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
    let x_off = b.x as usize * 3;
    let row_bytes = b.width as usize * 3;
    for y in y_start..y_end {
        let start = y as usize * stride + x_off;
        let now = &now_raw[start..start + row_bytes];
        let old = &old_raw[start..start + row_bytes];
        if now == old {
            continue;
        }
        let mut row_min = u32::MAX;
        let mut row_max = 0u32;
        if thresh == 0 {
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
                    count += 1;
                    let idx = i as u32;
                    if row_min == u32::MAX {
                        row_min = idx;
                    }
                    row_max = idx + 1;
                }
            }
        } else {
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
    pub fn view(&self, area: Rect) -> Result<Self> {
        ensure!(
            self.bounds.contains(area),
            "requested area is outside the stored image"
        );
        let mut copy = self.clone();
        copy.bounds = area;
        Ok(copy)
    }
    pub fn screenshot(&self, args: &Value) -> Result<Reply> {
        let b = self.bounds;
        let img = crop(&self.frame.image, b);
        let kind = args.string("image_format")?;
        let quality = args.int("quality")?;
        let (data, sha) = if b.area() >= 262_144 {
            std::thread::scope(|s| {
                let hash_job = s.spawn(|| digest(&img, &[], &[b.width, b.height]));
                let encoded = encode(&img, kind, quality);
                (encoded, hash_job.join().unwrap())
            })
        } else {
            let encoded = encode(&img, kind, quality);
            let sha = digest(&img, &[], &[b.width, b.height]);
            (encoded, sha)
        };
        let data = data?;
        let meta = json!({"desktop_width":self.frame.image.width(),"desktop_height":self.frame.image.height(),"origin_x":b.x,"origin_y":b.y,"width":b.width,"height":b.height,"format":kind,"bytes":data.len(),"coordinates":"Image origin is expressed in native desktop pixels.","capture_seconds":self.duration.as_secs_f64(),"transport_bytes":self.received_bytes,"wire_encoding":self.frame.encoding,"frame_id":self.id,"frame_received_monotonic":monotonic(self.frame.received),"updated_regions":self.frame.updated.iter().map(|r|r.array()).collect::<Vec<_>>(),"capture_source":self.source,"lossless":kind=="png","display_scale":1,"color_semantics":"original","source_rgb_sha256":sha,"source_pixel_format":"RGB8","frame_age_seconds":self.frame.received.elapsed().as_secs_f64()});
        Ok(Reply {
            data: meta.clone(),
            images: vec![(String::new(), meta, data)],
        })
    }
    pub fn difference(&self, other: &Shot, threshold: i64) -> Result<Value> {
        ensure!(
            (0..=255).contains(&threshold),
            "pixel_threshold must be 0 through 255"
        );
        ensure!(
            other.frame.image.dimensions() == self.frame.image.dimensions()
                && other.bounds.contains(self.bounds),
            "reference dimensions or region do not match"
        );
        let b = self.bounds;
        let mut count = 0u64;
        let mut max_delta = 0u8;
        let mut bbox = [u32::MAX, u32::MAX, 0, 0];
        if !Arc::ptr_eq(&self.frame.image, &other.frame.image) {
            let stride = self.frame.image.width() as usize * 3;
            let now_raw = self.frame.image.as_raw();
            let old_raw = other.frame.image.as_raw();
            let thresh = threshold as u8;
            let threads = if b.area() >= 262_144 && b.height >= 64 {
                std::thread::available_parallelism()
                    .map(|n| n.get().clamp(1, 8))
                    .unwrap_or(1)
            } else {
                1
            };
            if threads <= 1 {
                (count, max_delta, bbox) =
                    diff_rows(now_raw, old_raw, stride, b, b.y, b.y + b.height, thresh);
            } else {
                let chunk = b.height.div_ceil(threads as u32);
                let partials: Vec<_> = std::thread::scope(|s| {
                    let mut handles = Vec::with_capacity(threads);
                    let mut y = b.y;
                    let y_limit = b.y + b.height;
                    while y < y_limit {
                        let y_end = (y + chunk).min(y_limit);
                        handles.push(s.spawn(move || {
                            diff_rows(now_raw, old_raw, stride, b, y, y_end, thresh)
                        }));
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
        Ok(
            json!({"changed_pixels":count,"total_pixels":b.area(),"changed_ratio":count as f64/b.area() as f64,"max_channel_difference":max_delta,"changed_bbox":if count>0{Some(bbox)}else{None}}),
        )
    }
    fn frame_info(&self) -> Value {
        let r = self.bounds;
        let dw = self.frame.image.width();
        let dh = self.frame.image.height();
        json!({"desktop_width":dw,"desktop_height":dh,"origin_x":r.x,"origin_y":r.y,"width":r.width,"height":r.height,"rgb_sha256":digest_region(&self.frame.image,r,b"vnc-inspection-rgb-v1\0",&[dw,dh,r.width,r.height,r.x,r.y]),"hash_input":"vnc-inspection-rgb-v1, geometry and RGB8 bytes"})
    }
    pub fn add_image(
        &self,
        out: &mut Reply,
        name: &'static str,
        img: impl Borrow<RgbImage>,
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
            self.frame.image.width(),
            self.frame.image.height(),
        )?;
        out.data["image_metadata"][rendered.name] = rendered.mapping;
        out.images
            .push((rendered.name.to_owned(), rendered.meta, rendered.buf));
        Ok(())
    }
    pub fn add_current(&self, out: &mut Reply) -> Result<()> {
        self.add_image(
            out,
            "current",
            crop(&self.frame.image, self.bounds),
            self.bounds,
            1,
            "original",
        )
    }
    pub fn inspect(&self, args: &Value, reference: Option<&Shot>) -> Result<Reply> {
        let zoom = u32::try_from(args.int("zoom")?)?;
        ensure!((1..=8).contains(&zoom), "zoom must be 1 through 8");
        let threshold = args.int("pixel_threshold")?;
        ensure!((0..=255).contains(&threshold), "invalid pixel threshold");
        let reference = reference.map(|s| s.view(self.bounds)).transpose()?;
        let comparison = reference
            .as_ref()
            .map(|s| self.difference(s, threshold))
            .transpose()?;
        let mut points = Vec::new();
        if let Some(items) = args["points"].as_array() {
            ensure!(items.len() <= 256, "too many sample points");
            for point in items {
                let x = u32::try_from(point.int("x")?)?;
                let y = u32::try_from(point.int("y")?)?;
                ensure!(self.bounds.has(x, y), "point outside inspected region");
                let rgb = self.frame.image.get_pixel(x, y).0;
                let mut record = json!({"x":x,"y":y,"rgb":rgb});
                if let Some(s) = &reference {
                    let before = s.frame.image.get_pixel(x, y).0;
                    record["before_rgb"] = json!(before);
                    record["delta_rgb"] =
                        json!(std::array::from_fn::<_, 3, _>(
                            |i| i16::from(rgb[i]) - i16::from(before[i])
                        ));
                }
                points.push(record);
            }
        }
        let mut detail = args.region("detail_region")?;
        let automatic = detail.is_none();
        let mut truncated = false;
        if detail.is_none() {
            if let Some(b) = comparison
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
        }
        if let Some(r) = detail {
            ensure!(
                self.bounds.contains(r)
                    && r.width <= 512
                    && r.height <= 512
                    && r.area() * zoom as usize * zoom as usize <= 4_194_304,
                "invalid or oversized detail region"
            );
        }

        let current_crop = crop(&self.frame.image, self.bounds);
        let dw = self.frame.image.width();
        let dh = self.frame.image.height();
        let detail_now = detail.map(|r| (r, crop(&self.frame.image, r)));
        let detail_ref_and_diff = detail_now.as_ref().and_then(|(r, now)| {
            reference.as_ref().map(|ref_shot| {
                let old = crop(&ref_shot.frame.image, *r);
                let mut diff_bytes = vec![0u8; now.as_raw().len()];
                for ((d, &a), &b) in diff_bytes.iter_mut().zip(now.as_raw()).zip(old.as_raw()) {
                    *d = a.abs_diff(b).saturating_mul(16);
                }
                let diff = RgbImage::from_raw(r.width, r.height, diff_bytes).unwrap();
                (
                    *r,
                    old,
                    diff,
                    ref_shot.frame.image.width(),
                    ref_shot.frame.image.height(),
                )
            })
        });

        let (frame_info, reference_info, rendered_images) = std::thread::scope(|s| {
            let current_img_ref = current_crop.as_ref();
            let current_bounds = self.bounds;
            let frame_info_job = s.spawn(move || {
                let r = current_bounds;
                json!({"desktop_width":dw,"desktop_height":dh,"origin_x":r.x,"origin_y":r.y,"width":r.width,"height":r.height,"rgb_sha256":digest(current_img_ref,b"vnc-inspection-rgb-v1\0",&[dw,dh,r.width,r.height,r.x,r.y]),"hash_input":"vnc-inspection-rgb-v1, geometry and RGB8 bytes"})
            });
            let ref_info_job = reference.as_ref().map(|ref_shot| {
                let same_ptr = Arc::ptr_eq(&self.frame.image, &ref_shot.frame.image);
                (!same_ptr).then(|| s.spawn(move || ref_shot.frame_info()))
            });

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

            let detail_pair_jobs = detail_ref_and_diff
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

            let fi = frame_info_job.join().unwrap();
            let ri = match ref_info_job {
                None => None,
                Some(None) => Some(fi.clone()),
                Some(Some(job)) => Some(job.join().unwrap()),
            };
            let mut imgs = Vec::with_capacity(4);
            imgs.push(current_job.join().unwrap());
            if let Some(job) = detail_cur_job {
                imgs.push(job.join().unwrap());
            }
            if let Some((detail_ref, diff_job)) = detail_pair_jobs {
                imgs.push(detail_ref.join().unwrap());
                imgs.push(diff_job.join().unwrap());
            }
            (fi, ri, imgs)
        });

        let mut out = Reply::json(
            json!({"frame":frame_info,"reference":reference_info,"comparison":comparison,"points":points,"detail_region":detail.map(|r|r.array()),"detail_selection":{"automatic":automatic,"reason":if automatic{"changed_bbox"}else{"explicit"},"truncated":truncated,"truncation_reasons":if truncated{vec!["size_limit"]}else{vec![]}},"zoom":zoom,"pixel_threshold":threshold,"image_metadata":{}}),
        );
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
        let full = if desktop == region {
            img
        } else {
            let mut full = RgbImage::new(desktop.width, desktop.height);
            imageops::replace(&mut full, &img, region.x.into(), region.y.into());
            full
        };
        Ok(Self {
            frame: Frame {
                image: Arc::new(full),
                received: Instant::now(),
                updated: vec![],
                encoding: "raw",
            },
            bounds: region,
            id: "file".into(),
            received_bytes: 0,
            duration: Duration::ZERO,
            source: "file",
        })
    }
}
pub fn keyboard(args: &Value, leds: Option<Value>, ime: Option<&Value>) -> Result<(Value, bool)> {
    ensure!(
        args["reference_id"].is_null()
            && args["points"].is_null()
            && args["detail_region"].is_null()
            && args.int("zoom")? == 4
            && args.int("pixel_threshold")? == 0,
        "keyboard fields cannot be combined with pixel comparisons"
    );
    let mut fields = json!({});
    let mut missing = Vec::new();
    for key in args["keyboard_fields"]
        .as_array()
        .context("expected keyboard fields")?
    {
        let k = key.as_str().context("invalid keyboard field")?;
        let (value, source) = if let Some(v) = leds.as_ref().and_then(|report| report.get(k)) {
            (
                Some(v.clone()),
                leds.as_ref().and_then(|r| r.get("source")).cloned(),
            )
        } else if matches!(k, "ime_mode" | "character_width")
            && let Some(v) = ime
                .and_then(|report| report.get(k))
                .filter(|v| !v.is_null())
        {
            (
                Some(v.clone()),
                Some(Value::String("windows-guest-ime".into())),
            )
        } else {
            (None, None)
        };
        fields[k] = json!({"value":value,"source":source});
        if value.is_none() && !missing.contains(&k) {
            missing.push(k);
        }
    }
    let mut kb =
        json!({"fields":fields,"unresolved_fields":missing,"visual_evidence":{"available":false}});
    if let Some(report) = ime {
        kb["guest_ime"] = report.clone();
    }
    Ok((
        json!({"keyboard":kb,"image_metadata":{}}),
        !missing.is_empty(),
    ))
}
