use anyhow::{Result, ensure};

#[derive(Copy, Clone, PartialEq, Eq)]
enum RawFast {
    Bgrx, // [p[2], p[1], p[0]]
    Rgbx, // [p[0], p[1], p[2]]
    Xbgr, // [p[3], p[2], p[1]]
    Xrgb, // [p[1], p[2], p[3]]
    Generic,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum CompactFast {
    Bgr, // [p[2], p[1], p[0]]
    Rgb, // [p[0], p[1], p[2]]
    Generic,
}

#[derive(Copy, Clone)]
pub struct Layout {
    pub stride: usize,
    pub maximum: [u32; 3],
    shift: [u8; 3],
    big: bool,
    empty_byte: Option<usize>,
    pub rgb_tight: bool,
    raw_fast: RawFast,
    compact_fast: CompactFast,
}

impl Layout {
    pub fn parse(wire: &[u8]) -> Result<Self> {
        ensure!(
            wire.len() == 16 && matches!(wire[0], 8 | 16 | 32) && wire[3] != 0,
            "unsupported RFB pixel format"
        );
        let stride = usize::from(wire[0] / 8);
        let big = wire[2] != 0;
        let maximum = std::array::from_fn(|c| {
            u32::from(u16::from_be_bytes([wire[4 + 2 * c], wire[5 + 2 * c]]))
        });
        let shift = [wire[10], wire[11], wire[12]];
        let mut all = 0;
        for (&mask, &offset) in maximum.iter().zip(&shift) {
            ensure!(
                mask > 0
                    && mask & (mask + 1) == 0
                    && mask.count_ones() + u32::from(offset) <= u32::from(wire[0]),
                "invalid color mask"
            );
            ensure!(all & (mask << offset) == 0, "color masks overlap");
            all |= mask << offset;
        }
        ensure!(
            wire[1] == wire[0] || u32::from(wire[1]) == all.count_ones(),
            "invalid pixel depth"
        );
        let empty_byte = if stride == 4 && wire[1] <= 24 {
            if all & 0xff00_0000 == 0 {
                Some(if big { 0 } else { 3 })
            } else if all & 255 == 0 {
                Some(if big { 3 } else { 0 })
            } else {
                None
            }
        } else {
            None
        };
        let raw_fast = if stride == 4 && maximum == [255; 3] {
            match (big, shift) {
                (false, [16, 8, 0]) | (true, [8, 16, 24]) => RawFast::Bgrx,
                (false, [0, 8, 16]) | (true, [24, 16, 8]) => RawFast::Rgbx,
                (false, [24, 16, 8]) | (true, [0, 8, 16]) => RawFast::Xbgr,
                (false, [8, 16, 24]) | (true, [16, 8, 0]) => RawFast::Xrgb,
                _ => RawFast::Generic,
            }
        } else {
            RawFast::Generic
        };
        let compact_fast = if empty_byte.is_some() && maximum == [255; 3] {
            match (big, shift) {
                (false, [16, 8, 0] | [24, 16, 8]) | (true, [0, 8, 16] | [8, 16, 24]) => {
                    CompactFast::Bgr
                }
                (true, [16, 8, 0] | [24, 16, 8]) | (false, [0, 8, 16] | [8, 16, 24]) => {
                    CompactFast::Rgb
                }
                _ => CompactFast::Generic,
            }
        } else {
            CompactFast::Generic
        };
        Ok(Self {
            stride,
            maximum,
            shift,
            big,
            empty_byte,
            rgb_tight: stride == 4 && wire[1] == 24 && maximum == [255; 3],
            raw_fast,
            compact_fast,
        })
    }
    #[inline]
    pub fn cpixel(self) -> usize {
        self.stride - usize::from(self.empty_byte.is_some())
    }
    #[inline]
    pub fn tight_size(self) -> usize {
        if self.rgb_tight { 3 } else { self.stride }
    }
    #[inline]
    fn channels(self, data: &[u8]) -> [u32; 3] {
        let mut word = 0u32;
        for (i, &b) in data.iter().enumerate() {
            let index = if self.big { data.len() - 1 - i } else { i };
            word |= u32::from(b) << (8 * index);
        }
        std::array::from_fn(|c| (word >> self.shift[c]) & self.maximum[c])
    }
    #[inline]
    pub fn rgb(self, raw: [u32; 3]) -> [u8; 3] {
        if self.maximum == [255; 3] {
            return raw.map(|n| n as u8);
        }
        std::array::from_fn(|c| ((raw[c] * 255 + self.maximum[c] / 2) / self.maximum[c]) as u8)
    }
    #[inline]
    pub fn pixel(self, data: &[u8]) -> [u8; 3] {
        match self.raw_fast {
            RawFast::Bgrx => [data[2], data[1], data[0]],
            RawFast::Rgbx => [data[0], data[1], data[2]],
            RawFast::Xbgr => [data[3], data[2], data[1]],
            RawFast::Xrgb => [data[1], data[2], data[3]],
            RawFast::Generic => self.rgb(self.channels(data)),
        }
    }
    #[inline]
    pub fn raw_into(self, data: &[u8], out: &mut [[u8; 3]]) {
        match self.raw_fast {
            RawFast::Bgrx => {
                for (src, dst) in data.as_chunks::<4>().0.iter().zip(out.iter_mut()) {
                    *dst = [src[2], src[1], src[0]];
                }
            }
            RawFast::Rgbx => {
                for (src, dst) in data.as_chunks::<4>().0.iter().zip(out.iter_mut()) {
                    *dst = [src[0], src[1], src[2]];
                }
            }
            RawFast::Xbgr => {
                for (src, dst) in data.as_chunks::<4>().0.iter().zip(out.iter_mut()) {
                    *dst = [src[3], src[2], src[1]];
                }
            }
            RawFast::Xrgb => {
                for (src, dst) in data.as_chunks::<4>().0.iter().zip(out.iter_mut()) {
                    *dst = [src[1], src[2], src[3]];
                }
            }
            RawFast::Generic => {
                for (src, dst) in data.chunks_exact(self.stride).zip(out.iter_mut()) {
                    *dst = self.pixel(src);
                }
            }
        }
    }
    #[cfg(test)]
    pub fn raw_pixels(self, data: &[u8]) -> Vec<[u8; 3]> {
        let count = data.len() / self.stride;
        let mut out = vec![[0u8; 3]; count];
        self.raw_into(data, &mut out);
        out
    }
    #[inline]
    pub fn compact_into(self, data: &[u8], out: &mut [[u8; 3]]) {
        if self.empty_byte.is_none() {
            self.raw_into(data, out);
            return;
        }
        match self.compact_fast {
            CompactFast::Bgr => {
                for (src, dst) in data.as_chunks::<3>().0.iter().zip(out.iter_mut()) {
                    *dst = [src[2], src[1], src[0]];
                }
            }
            CompactFast::Rgb => {
                out.copy_from_slice(data.as_chunks::<3>().0);
            }
            CompactFast::Generic => {
                for (src, dst) in data.chunks_exact(self.cpixel()).zip(out.iter_mut()) {
                    *dst = self.compact(src);
                }
            }
        }
    }
    #[cfg(test)]
    pub fn compact_pixels(self, data: &[u8]) -> Vec<[u8; 3]> {
        let count = data.len() / self.cpixel();
        let mut out = vec![[0u8; 3]; count];
        self.compact_into(data, &mut out);
        out
    }
    #[inline]
    pub fn compact(self, data: &[u8]) -> [u8; 3] {
        match self.compact_fast {
            CompactFast::Bgr => [data[2], data[1], data[0]],
            CompactFast::Rgb => [data[0], data[1], data[2]],
            CompactFast::Generic => {
                if let Some(skip) = self.empty_byte {
                    let mut full = [0; 4];
                    full[..skip].copy_from_slice(&data[..skip]);
                    full[skip + 1..].copy_from_slice(&data[skip..]);
                    self.pixel(&full)
                } else {
                    self.pixel(data)
                }
            }
        }
    }
    #[inline]
    pub fn tight_channels(self, data: &[u8]) -> [u32; 3] {
        if self.rgb_tight {
            [u32::from(data[0]), u32::from(data[1]), u32::from(data[2])]
        } else {
            self.channels(data)
        }
    }
    #[inline]
    pub fn tight(self, data: &[u8]) -> [u8; 3] {
        if self.rgb_tight {
            [data[0], data[1], data[2]]
        } else {
            self.rgb(self.channels(data))
        }
    }
    #[inline]
    pub fn tight_into(self, data: &[u8], out: &mut [[u8; 3]]) {
        if self.rgb_tight {
            out.copy_from_slice(data.as_chunks::<3>().0);
        } else {
            self.raw_into(data, out);
        }
    }
}
impl Default for Layout {
    fn default() -> Self {
        Self::parse(&[32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]).unwrap()
    }
}
