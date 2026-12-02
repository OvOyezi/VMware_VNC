use crate::{
    api::Fields,
    frame::{Frame, MAX_PIXELS, Rect},
    rfb::monotonic,
};
use anyhow::{Context, Result, ensure};
use base64ct::{Base64, Encoding};
use image::{ExtendedColorType, ImageDecoder, ImageEncoder, RgbImage, imageops};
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
}
fn encode(img: &RgbImage, kind: &str, quality: i64) -> Result<Vec<u8>> {
    ensure!((1..=95).contains(&quality), "quality must be 1 through 95");
    let mut out = Vec::new();
    match kind {
        "png" => image::codecs::png::PngEncoder::new(&mut out).write_image(
            img,
            img.width(),
            img.height(),
            ExtendedColorType::Rgb8,
        )?,
        "jpeg" => image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality as u8)
            .encode(img, img.width(), img.height(), ExtendedColorType::Rgb8)?,
        _ => anyhow::bail!("unknown image format"),
    }
    Ok(out)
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
fn crop(img: &RgbImage, r: Rect) -> Cow<'_, RgbImage> {
    if r == Rect::full(img.width(), img.height()) {
        return Cow::Borrowed(img);
    }
    let stride = img.width() as usize * 3;
    let mut bytes = Vec::with_capacity(r.area() * 3);
    for y in r.y..r.y + r.height {
        let start = y as usize * stride + r.x as usize * 3;
        bytes.extend_from_slice(&img.as_raw()[start..start + r.width as usize * 3]);
    }
    Cow::Owned(RgbImage::from_raw(r.width, r.height, bytes).unwrap())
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
        let data = encode(&img, kind, args.int("quality")?)?;
        let meta = json!({"desktop_width":self.frame.image.width(),"desktop_height":self.frame.image.height(),"origin_x":b.x,"origin_y":b.y,"width":b.width,"height":b.height,"format":kind,"bytes":data.len(),"coordinates":"Image origin is expressed in native desktop pixels.","capture_seconds":self.duration.as_secs_f64(),"transport_bytes":self.received_bytes,"wire_encoding":self.frame.encoding,"frame_id":self.id,"frame_received_monotonic":monotonic(self.frame.received),"updated_regions":self.frame.updated.iter().map(|r|r.array()).collect::<Vec<_>>(),"capture_source":self.source,"lossless":kind=="png","display_scale":1,"color_semantics":"original","source_rgb_sha256":digest(&img,&[],&[b.width,b.height]),"source_pixel_format":"RGB8","frame_age_seconds":self.frame.received.elapsed().as_secs_f64()});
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
        let mut max_delta = 0;
        let mut bbox = [u32::MAX, u32::MAX, 0, 0];
        if !Arc::ptr_eq(&self.frame.image, &other.frame.image) {
            let stride = self.frame.image.width() as usize * 3;
            for y in b.y..b.y + b.height {
                let start = y as usize * stride + b.x as usize * 3;
                let range = start..start + b.width as usize * 3;
                let now = &self.frame.image.as_raw()[range.clone()];
                let old = &other.frame.image.as_raw()[range];
                if now == old {
                    continue;
                }
                for (i, (a, p)) in now
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .zip(old.as_chunks::<3>().0)
                    .enumerate()
                {
                    let delta = a[0]
                        .abs_diff(p[0])
                        .max(a[1].abs_diff(p[1]))
                        .max(a[2].abs_diff(p[2]));
                    max_delta = max_delta.max(delta);
                    if delta > threshold as u8 {
                        let x = b.x + i as u32;
                        count += 1;
                        bbox = [
                            bbox[0].min(x),
                            bbox[1].min(y),
                            bbox[2].max(x + 1),
                            bbox[3].max(y + 1),
                        ];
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
        let img = crop(&self.frame.image, r);
        let dw = self.frame.image.width();
        let dh = self.frame.image.height();
        json!({"desktop_width":dw,"desktop_height":dh,"origin_x":r.x,"origin_y":r.y,"width":r.width,"height":r.height,"rgb_sha256":digest(&img,b"vnc-inspection-rgb-v1\0",&[dw,dh,r.width,r.height,r.x,r.y]),"hash_input":"vnc-inspection-rgb-v1, geometry and RGB8 bytes"})
    }
    pub fn add_image(
        &self,
        out: &mut Reply,
        name: &str,
        img: impl Borrow<RgbImage>,
        r: Rect,
        zoom: u32,
        semantics: &str,
    ) -> Result<()> {
        let img = img.borrow();
        let resized;
        let img = if zoom == 1 {
            img
        } else {
            resized = imageops::resize(
                img,
                r.width * zoom,
                r.height * zoom,
                imageops::FilterType::Nearest,
            );
            &resized
        };
        let mapping = json!({"origin_x":r.x,"origin_y":r.y,"source_width":r.width,"source_height":r.height,"output_width":img.width(),"output_height":img.height(),"scale":zoom,"color_semantics":semantics});
        out.data["image_metadata"][name] = mapping.clone();
        let buf = encode(img, "png", 80)?;
        out.images.push((name.to_owned(),json!({"image_kind":name,"mapping":mapping,"format":"png","width":img.width(),"height":img.height(),"bytes":buf.len(),"desktop_width":self.frame.image.width(),"desktop_height":self.frame.image.height(),"origin_x":r.x,"origin_y":r.y,"lossless":true,"source_pixel_format":"RGB8","color_semantics":semantics,"display_scale":zoom,"source_rgb_sha256":digest(img,&[],&[img.width(),img.height()])}),buf));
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
        let frame_info = self.frame_info();
        let reference_info = reference.as_ref().map(|s| {
            if Arc::ptr_eq(&self.frame.image, &s.frame.image) {
                frame_info.clone()
            } else {
                s.frame_info()
            }
        });
        let mut out = Reply::json(
            json!({"frame":frame_info,"reference":reference_info,"comparison":comparison,"points":points,"detail_region":detail.map(|r|r.array()),"detail_selection":{"automatic":automatic,"reason":if automatic{"changed_bbox"}else{"explicit"},"truncated":truncated,"truncation_reasons":if truncated{vec!["size_limit"]}else{vec![]}},"zoom":zoom,"pixel_threshold":threshold,"image_metadata":{}}),
        );
        self.add_current(&mut out)?;
        if let Some(r) = detail {
            ensure!(
                self.bounds.contains(r)
                    && r.width <= 512
                    && r.height <= 512
                    && r.area() * zoom as usize * zoom as usize <= 4_194_304,
                "invalid or oversized detail region"
            );
            let now = crop(&self.frame.image, r);
            self.add_image(
                &mut out,
                "detail_current",
                now.as_ref(),
                r,
                zoom,
                "original",
            )?;
            if let Some(s) = &reference {
                let old = crop(&s.frame.image, r);
                let mut diff = old.clone().into_owned();
                for ((d, a), b) in diff.as_mut().iter_mut().zip(now.as_raw()).zip(old.as_raw()) {
                    *d = a.abs_diff(*b).saturating_mul(16);
                }
                s.add_image(&mut out, "detail_reference", old, r, zoom, "original")?;
                self.add_image(
                    &mut out,
                    "difference_amplified",
                    diff,
                    r,
                    zoom,
                    "altered: per-channel absolute difference multiplied by 16 and clipped to 255",
                )?;
            }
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
pub fn keyboard(args: &Value, leds: Option<Value>) -> Result<(Value, bool)> {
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
        let value = leds.as_ref().and_then(|report| report.get(k));
        let source = value.and_then(|_| leds.as_ref().and_then(|r| r.get("source")));
        fields[k] = json!({"value":value,"source":source});
        if value.is_none() && !missing.contains(&k) {
            missing.push(k);
        }
    }
    Ok((
        json!({"keyboard":{"fields":fields,"unresolved_fields":missing,"visual_evidence":{"available":false}},"image_metadata":{}}),
        !missing.is_empty(),
    ))
}
