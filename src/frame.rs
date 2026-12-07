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

#[inline]
fn low_mask(bits: usize) -> u64 {
    if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    }
}

pub struct Coverage {
    bounds: Rect,
    words: Vec<u64>,
    remaining: usize,
}
impl Coverage {
    pub fn new(bounds: Rect) -> Self {
        Self {
            bounds,
            words: Vec::new(),
            remaining: bounds.area(),
        }
    }
    #[inline]
    fn index(&self, x: u32, y: u32) -> usize {
        ((y - self.bounds.y) * self.bounds.width + x - self.bounds.x) as usize
    }
    #[inline]
    fn set_range(&mut self, start: usize, len: usize) {
        if len == 0 {
            return;
        }
        let end = start + len;
        let first_word = start / 64;
        let first_bit = start % 64;
        let last_word = (end - 1) / 64;
        let last_bits = ((end - 1) % 64) + 1;
        if first_word == last_word {
            let mask = low_mask(len) << first_bit;
            let w = &mut self.words[first_word];
            let newly = (!*w & mask).count_ones() as usize;
            *w |= mask;
            self.remaining -= newly;
            return;
        }
        let head_mask = u64::MAX << first_bit;
        let w = &mut self.words[first_word];
        self.remaining -= (!*w & head_mask).count_ones() as usize;
        *w |= head_mask;
        for w in &mut self.words[first_word + 1..last_word] {
            if *w != u64::MAX {
                self.remaining -= w.count_zeros() as usize;
                *w = u64::MAX;
            }
        }
        let tail_mask = low_mask(last_bits);
        let w = &mut self.words[last_word];
        self.remaining -= (!*w & tail_mask).count_ones() as usize;
        *w |= tail_mask;
    }
    #[inline]
    fn count_ones_range(&self, start: usize, len: usize) -> usize {
        if len == 0 {
            return 0;
        }
        let end = start + len;
        let first_word = start / 64;
        let first_bit = start % 64;
        let last_word = (end - 1) / 64;
        let last_bits = ((end - 1) % 64) + 1;
        if first_word == last_word {
            let mask = low_mask(len) << first_bit;
            return (self.words[first_word] & mask).count_ones() as usize;
        }
        let mut total = (self.words[first_word] & (u64::MAX << first_bit)).count_ones() as usize;
        for &w in &self.words[first_word + 1..last_word] {
            total += w.count_ones() as usize;
        }
        total += (self.words[last_word] & low_mask(last_bits)).count_ones() as usize;
        total
    }
    #[inline]
    fn all_set_range(&self, start: usize, len: usize) -> bool {
        if len == 0 {
            return true;
        }
        let end = start + len;
        let first_word = start / 64;
        let first_bit = start % 64;
        let last_word = (end - 1) / 64;
        let last_bits = ((end - 1) % 64) + 1;
        if first_word == last_word {
            let mask = low_mask(len) << first_bit;
            return (self.words[first_word] & mask) == mask;
        }
        let head_mask = u64::MAX << first_bit;
        if (self.words[first_word] & head_mask) != head_mask {
            return false;
        }
        if self.words[first_word + 1..last_word]
            .iter()
            .any(|&w| w != u64::MAX)
        {
            return false;
        }
        let tail_mask = low_mask(last_bits);
        (self.words[last_word] & tail_mask) == tail_mask
    }
    #[inline]
    fn extract_bits(&self, pos: usize, count: usize) -> u64 {
        let word = pos / 64;
        let bit = pos % 64;
        let low = self.words[word] >> bit;
        let combined = if bit + count > 64 {
            low | (self.words[word + 1] << (64 - bit))
        } else {
            low
        };
        combined & low_mask(count)
    }
    #[inline]
    fn write_bits(&mut self, pos: usize, count: usize, value: u64) {
        let word = pos / 64;
        let bit = pos % 64;
        let mask = low_mask(count);
        let v = value & mask;
        let low_mask_shifted = mask << bit;
        self.words[word] = (self.words[word] & !low_mask_shifted) | (v << bit);
        if bit + count > 64 {
            let hi_bits = bit + count - 64;
            let hi_mask = low_mask(hi_bits);
            self.words[word + 1] = (self.words[word + 1] & !hi_mask) | (v >> (64 - bit));
        }
    }
    pub fn mark(&mut self, area: Rect) {
        if self.complete() {
            return;
        }
        if area.contains(self.bounds) {
            self.words.clear();
            self.remaining = 0;
        } else if let Some(r) = self.bounds.clip(area) {
            if self.words.is_empty() {
                self.words.resize(self.bounds.area().div_ceil(64), 0);
            }
            if r.x == self.bounds.x && r.width == self.bounds.width {
                let start = self.index(r.x, r.y);
                self.set_range(start, r.area());
            } else {
                let width = r.width as usize;
                for y in r.y..r.y + r.height {
                    let start = self.index(r.x, y);
                    self.set_range(start, width);
                }
            }
            if self.remaining == 0 {
                self.words.clear();
            }
        }
    }
    fn copy_row(&mut self, src: usize, dst: usize, width: usize) {
        if self.words.is_empty() || width == 0 || src == dst {
            return;
        }
        let old_dst = self.count_ones_range(dst, width);
        let src_ones = self.count_ones_range(src, width);
        self.remaining = self.remaining + old_dst - src_ones;
        if dst < src {
            let mut offset = 0;
            while offset < width {
                let chunk = (width - offset).min(64);
                let bits = self.extract_bits(src + offset, chunk);
                self.write_bits(dst + offset, chunk, bits);
                offset += chunk;
            }
        } else {
            let mut end = width;
            while end > 0 {
                let chunk = end.min(64);
                end -= chunk;
                let bits = self.extract_bits(src + end, chunk);
                self.write_bits(dst + end, chunk, bits);
            }
        }
        if self.remaining == 0 {
            self.words.clear();
        }
    }
    pub fn complete(&self) -> bool {
        self.remaining == 0 && self.bounds.area() > 0
    }
    pub fn covers(&self, region: Rect) -> bool {
        self.bounds.contains(region)
            && (self.complete()
                || (!self.words.is_empty()
                    && (region.y..region.y + region.height).all(|y| {
                        let start = self.index(region.x, y);
                        self.all_set_range(start, region.width as usize)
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
    #[inline]
    pub fn raw_mut_if_unique(&mut self) -> Option<(&mut [[u8; 3]], u32)> {
        if Arc::strong_count(&self.image) == 1 {
            let width = self.image.width();
            let raw = Arc::make_mut(&mut self.image)
                .as_mut()
                .as_chunks_mut::<3>()
                .0;
            Some((raw, width))
        } else {
            None
        }
    }
    pub fn mark_written(&mut self, r: Rect, encoding: &'static str) {
        self.known.mark(r);
        self.changed(r, encoding);
    }
    #[cfg(test)]
    pub fn put(&mut self, r: Rect, rgb: Vec<[u8; 3]>, encoding: &'static str) -> Result<()> {
        ensure!(
            self.bounds().contains(r) && rgb.len() == r.area(),
            "rectangle exceeds framebuffer"
        );
        if r == self.bounds() {
            if Arc::strong_count(&self.image) > 1
                && self.image.as_raw().as_slice() == rgb.as_flattened()
            {
                // Identical full frame: keep existing Arc<RgbImage>
            } else {
                self.image =
                    Arc::new(RgbImage::from_raw(r.width, r.height, rgb.into_flattened()).unwrap());
            }
        } else {
            self.put_region(r, rgb.as_flattened());
        }
        self.known.mark(r);
        self.changed(r, encoding);
        Ok(())
    }
    pub fn put_pixels(&mut self, r: Rect, rgb: &[[u8; 3]], encoding: &'static str) -> Result<()> {
        ensure!(
            self.bounds().contains(r) && rgb.len() == r.area(),
            "rectangle exceeds framebuffer"
        );
        let raw = rgb.as_flattened();
        if r == self.bounds() {
            if Arc::strong_count(&self.image) > 1 {
                if self.image.as_raw().as_slice() != raw {
                    self.image =
                        Arc::new(RgbImage::from_raw(r.width, r.height, raw.to_vec()).unwrap());
                }
            } else {
                Arc::make_mut(&mut self.image).as_mut().copy_from_slice(raw);
            }
        } else {
            self.put_region(r, raw);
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
    pub fn snapshot(&mut self, updated: Vec<Rect>, region: Option<Rect>) -> Option<Frame> {
        if !region.map_or_else(|| self.known.complete(), |r| self.known.covers(r)) {
            return None;
        }
        self.dirty.clear();
        Some(Frame {
            image: self.image.clone(),
            received: Instant::now(),
            updated,
            encoding: self.encoding,
        })
    }
}
