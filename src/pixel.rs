use anyhow::{Result, ensure};

#[derive(Copy, Clone)]
pub struct Layout {
    pub stride: usize,
    pub maximum: [u32; 3],
    shift: [u8; 3],
    big: bool,
    empty_byte: Option<usize>,
    pub rgb_tight: bool,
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
        Ok(Self {
            stride,
            maximum,
            shift,
            big,
            empty_byte,
            rgb_tight: stride == 4 && wire[1] == 24 && maximum == [255; 3],
        })
    }
    pub fn cpixel(self) -> usize {
        self.stride - usize::from(self.empty_byte.is_some())
    }
    pub fn tight_size(self) -> usize {
        if self.rgb_tight { 3 } else { self.stride }
    }
    fn channels(self, data: &[u8]) -> [u32; 3] {
        let mut word = 0u32;
        for (i, &b) in data.iter().enumerate() {
            let index = if self.big { data.len() - 1 - i } else { i };
            word |= u32::from(b) << (8 * index);
        }
        std::array::from_fn(|c| (word >> self.shift[c]) & self.maximum[c])
    }
    pub fn rgb(self, raw: [u32; 3]) -> [u8; 3] {
        if self.maximum == [255; 3] {
            return raw.map(|n| n as u8);
        }
        std::array::from_fn(|c| ((raw[c] * 255 + self.maximum[c] / 2) / self.maximum[c]) as u8)
    }
    pub fn pixel(self, data: &[u8]) -> [u8; 3] {
        self.rgb(self.channels(data))
    }
    pub fn raw_pixels(self, data: &[u8]) -> Vec<[u8; 3]> {
        if self.stride == 4 && self.maximum == [255; 3] {
            let pixels = data.as_chunks::<4>().0;
            match (self.big, self.shift) {
                (false, [16, 8, 0]) | (true, [8, 16, 24]) => {
                    return pixels.iter().map(|p| [p[2], p[1], p[0]]).collect();
                }
                (false, [0, 8, 16]) | (true, [24, 16, 8]) => {
                    return pixels.iter().map(|p| [p[0], p[1], p[2]]).collect();
                }
                _ => {}
            }
        }
        data.chunks_exact(self.stride)
            .map(|p| self.pixel(p))
            .collect()
    }
    pub fn compact_pixels(self, data: &[u8]) -> Vec<[u8; 3]> {
        if self.empty_byte.is_none() {
            return self.raw_pixels(data);
        }
        if self.maximum == [255; 3] {
            let pixels = data.as_chunks::<3>().0;
            match (self.big, self.shift) {
                (false, [16, 8, 0] | [24, 16, 8]) | (true, [0, 8, 16] | [8, 16, 24]) => {
                    return pixels.iter().map(|p| [p[2], p[1], p[0]]).collect();
                }
                (true, [16, 8, 0] | [24, 16, 8]) | (false, [0, 8, 16] | [8, 16, 24]) => {
                    return pixels.to_vec();
                }
                _ => {}
            }
        }
        data.chunks_exact(self.cpixel())
            .map(|p| self.compact(p))
            .collect()
    }
    pub fn compact(self, data: &[u8]) -> [u8; 3] {
        if let Some(skip) = self.empty_byte {
            let mut full = [0; 4];
            full[..skip].copy_from_slice(&data[..skip]);
            full[skip + 1..].copy_from_slice(&data[skip..]);
            self.pixel(&full)
        } else {
            self.pixel(data)
        }
    }
    pub fn tight_channels(self, data: &[u8]) -> [u32; 3] {
        if self.rgb_tight {
            std::array::from_fn(|i| u32::from(data[i]))
        } else {
            self.channels(data)
        }
    }
    pub fn tight(self, data: &[u8]) -> [u8; 3] {
        self.rgb(self.tight_channels(data))
    }
}
impl Default for Layout {
    fn default() -> Self {
        Self::parse(&[32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]).unwrap()
    }
}
