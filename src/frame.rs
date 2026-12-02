use anyhow::{Result, ensure};
use image::RgbImage;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Instant;

pub const MAX_PIXELS: usize = 16_777_216;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}
impl Rect {
    pub fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
    pub fn full(width: u32, height: u32) -> Self {
        Self::new(0, 0, width, height)
    }
    pub fn array(self) -> [u32; 4] {
        [self.x, self.y, self.width, self.height]
    }
    pub fn contains(self, r: Self) -> bool {
        r.width > 0
            && r.height > 0
            && r.x >= self.x
            && r.y >= self.y
            && r.x as u64 + r.width as u64 <= self.x as u64 + self.width as u64
            && r.y as u64 + r.height as u64 <= self.y as u64 + self.height as u64
    }
    pub fn has(self, x: u32, y: u32) -> bool {
        self.contains(Self::new(x, y, 1, 1))
    }
    pub fn area(self) -> usize {
        self.width as usize * self.height as usize
    }
    pub fn clip(self, other: Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let end_x = self
            .x
            .saturating_add(self.width)
            .min(other.x.saturating_add(other.width));
        let end_y = self
            .y
            .saturating_add(self.height)
            .min(other.y.saturating_add(other.height));
        (x < end_x && y < end_y).then(|| Self::new(x, y, end_x - x, end_y - y))
    }
}

pub struct Coverage {
    bounds: Rect,
    bits: Vec<bool>,
    remaining: usize,
}
impl Coverage {
    pub fn new(bounds: Rect) -> Self {
        Self {
            bounds,
            bits: Vec::new(),
            remaining: bounds.area(),
        }
    }
    fn index(&self, x: u32, y: u32) -> usize {
        ((y - self.bounds.y) * self.bounds.width + x - self.bounds.x) as usize
    }
    pub fn mark(&mut self, area: Rect) {
        if self.complete() {
            return;
        }
        if area.contains(self.bounds) {
            self.bits.clear();
            self.remaining = 0;
        } else if let Some(r) = self.bounds.clip(area) {
            if self.bits.is_empty() {
                self.bits.resize(self.bounds.area(), false);
            }
            for y in r.y..r.y + r.height {
                let start = self.index(r.x, y);
                let row = &mut self.bits[start..start + r.width as usize];
                self.remaining -= row.iter().filter(|&&known| !known).count();
                row.fill(true);
            }
            if self.remaining == 0 {
                self.bits.clear();
            }
        }
    }
    fn copy_row(&mut self, src: usize, dst: usize, width: usize) {
        if !self.bits.is_empty() {
            let known = |start| {
                self.bits[start..start + width]
                    .iter()
                    .filter(|&&bit| bit)
                    .count()
            };
            self.remaining = self.remaining + known(dst) - known(src);
            self.bits.copy_within(src..src + width, dst);
        }
    }
    pub fn complete(&self) -> bool {
        self.remaining == 0 && self.bounds.area() > 0
    }
    fn covers(&self, region: Rect) -> bool {
        self.bounds.contains(region)
            && (self.complete()
                || (!self.bits.is_empty()
                    && (region.y..region.y + region.height).all(|y| {
                        let start = self.index(region.x, y);
                        self.bits[start..start + region.width as usize]
                            .iter()
                            .all(|&known| known)
                    })))
    }
}

#[derive(Clone)]
pub struct Frame {
    pub image: Arc<RgbImage>,
    pub received: Instant,
    pub updated: Vec<Rect>,
    pub encoding: &'static str,
}
impl Frame {
    pub fn bounds(&self) -> Rect {
        Rect::full(self.image.width(), self.image.height())
    }
}
pub struct Surface {
    image: Arc<RgbImage>,
    known: Coverage,
    dirty: Vec<Rect>,
    pub encoding: &'static str,
}
impl Surface {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        let rect = Rect::full(width, height);
        ensure!(rect.area() <= MAX_PIXELS, "framebuffer exceeds pixel limit");
        Ok(Self {
            image: Arc::new(RgbImage::new(width, height)),
            known: Coverage::new(rect),
            dirty: vec![],
            encoding: "raw",
        })
    }
    pub fn bounds(&self) -> Rect {
        Rect::full(self.image.width(), self.image.height())
    }
    pub fn put(&mut self, r: Rect, rgb: Vec<[u8; 3]>, encoding: &'static str) -> Result<()> {
        ensure!(
            self.bounds().contains(r) && rgb.len() == r.area(),
            "rectangle exceeds framebuffer"
        );
        if r == self.bounds() {
            self.image =
                Arc::new(RgbImage::from_raw(r.width, r.height, rgb.into_flattened()).unwrap());
        } else {
            self.put_region(r, rgb.as_flattened());
        }
        self.known.mark(r);
        self.changed(r, encoding);
        Ok(())
    }
    fn put_region(&mut self, r: Rect, rgb: &[u8]) {
        let stride = self.image.width() as usize * 3;
        let start = r.y as usize * stride + r.x as usize * 3;
        let rows = rgb
            .chunks_exact(r.width as usize * 3)
            .enumerate()
            .map(|(y, pixels)| (start + y * stride, pixels));
        let mut first = 0;
        if Arc::strong_count(&self.image) > 1 {
            let existing = self.image.as_raw();
            let Some(changed) = rows
                .clone()
                .position(|(offset, pixels)| &existing[offset..offset + pixels.len()] != pixels)
            else {
                return;
            };
            first = changed;
        }
        let image = Arc::make_mut(&mut self.image);
        for (offset, pixels) in rows.skip(first) {
            image.as_mut()[offset..offset + pixels.len()].copy_from_slice(pixels);
        }
    }
    pub fn copy(&mut self, r: Rect, x: u32, y: u32) -> Result<()> {
        ensure!(
            self.bounds().contains(r) && self.bounds().contains(Rect::new(x, y, r.width, r.height)),
            "invalid CopyRect source or destination"
        );
        let stride = self.image.width() as usize;
        let image = Arc::make_mut(&mut self.image);
        for i in 0..r.height {
            let row = if r.y > y { r.height - 1 - i } else { i };
            let src = (y + row) as usize * stride + x as usize;
            let dst = (r.y + row) as usize * stride + r.x as usize;
            let len = r.width as usize;
            image
                .as_mut()
                .copy_within(src * 3..(src + len) * 3, dst * 3);
            self.known.copy_row(src, dst, len);
        }
        self.changed(r, "copyrect");
        Ok(())
    }
    fn changed(&mut self, r: Rect, encoding: &'static str) {
        self.encoding = encoding;
        if self.dirty.len() < 256 {
            self.dirty.push(r)
        } else {
            self.dirty.clear();
            self.dirty.push(self.bounds())
        }
    }
    pub fn publish(&mut self) -> Option<Frame> {
        self.publish_region(None)
    }
    pub fn publish_region(&mut self, region: Option<Rect>) -> Option<Frame> {
        if self.dirty.is_empty()
            || !region.map_or_else(|| self.known.complete(), |r| self.known.covers(r))
        {
            return None;
        }
        Some(Frame {
            image: self.image.clone(),
            received: Instant::now(),
            updated: std::mem::take(&mut self.dirty),
            encoding: self.encoding,
        })
    }
}
