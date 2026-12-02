use crate::frame::Rect;
use crate::pixel::Layout;
use anyhow::{Context, Result, bail, ensure};
use flate2::{Decompress, FlushDecompress};

use tokio::io::{AsyncRead, AsyncReadExt};

type Pixels = Vec<[u8; 3]>;
pub const MAX_BLOCK: usize = 128 * 1024 * 1024;
pub async fn bytes<R: AsyncRead + Unpin>(r: &mut R, n: usize) -> Result<Vec<u8>> {
    ensure!(n <= MAX_BLOCK, "message exceeds byte limit");
    let mut data = vec![0; n];
    r.read_exact(&mut data).await?;
    Ok(data)
}
async fn pixel<R: AsyncRead + Unpin>(r: &mut R, layout: Layout) -> Result<[u8; 3]> {
    let mut b = [0; 4];
    r.read_exact(&mut b[..layout.stride]).await?;
    Ok(layout.pixel(&b[..layout.stride]))
}
async fn raw<R: AsyncRead + Unpin>(r: &mut R, n: usize, layout: Layout) -> Result<Pixels> {
    let data = bytes(r, n * layout.stride).await?;
    Ok(layout.raw_pixels(&data))
}
fn tiles(rect: Rect, size: u32) -> impl Iterator<Item = Rect> {
    (0..rect.height).step_by(size as usize).flat_map(move |y| {
        (0..rect.width)
            .step_by(size as usize)
            .map(move |x| Rect::new(x, y, size.min(rect.width - x), size.min(rect.height - y)))
    })
}
fn blit(out: &mut [[u8; 3]], width: u32, r: Rect, values: &[[u8; 3]]) {
    for (dy, row) in values.chunks_exact(r.width as usize).enumerate() {
        let offset = ((r.y + dy as u32) * width + r.x) as usize;
        out[offset..offset + row.len()].copy_from_slice(row);
    }
}
async fn hextile<R: AsyncRead + Unpin>(r: &mut R, rect: Rect, layout: Layout) -> Result<Pixels> {
    let mut out = vec![[0; 3]; rect.area()];
    let (mut background, mut foreground) = (None, None);
    for tile in tiles(rect, 16) {
        let flags = r.read_u8().await?;
        ensure!(flags <= 31, "invalid Hextile flags");
        if flags & 1 != 0 {
            blit(
                &mut out,
                rect.width,
                tile,
                &raw(r, tile.area(), layout).await?,
            );
            continue;
        }
        if flags & 2 != 0 {
            background = Some(pixel(r, layout).await?)
        }
        if flags & 4 != 0 {
            foreground = Some(pixel(r, layout).await?)
        }
        let mut cells = vec![background.context("Hextile background is undefined")?; tile.area()];
        if flags & 8 != 0 {
            for _ in 0..r.read_u8().await? {
                let color = if flags & 16 != 0 {
                    pixel(r, layout).await?
                } else {
                    foreground.context("Hextile foreground is undefined")?
                };
                let xy = r.read_u8().await?;
                let wh = r.read_u8().await?;
                let patch = Rect::new(
                    (xy >> 4).into(),
                    (xy & 15).into(),
                    u32::from(wh >> 4) + 1,
                    u32::from(wh & 15) + 1,
                );
                ensure!(
                    Rect::full(tile.width, tile.height).contains(patch),
                    "Hextile subrectangle exceeds tile"
                );
                for y in patch.y..patch.y + patch.height {
                    let i = (y * tile.width + patch.x) as usize;
                    cells[i..i + patch.width as usize].fill(color);
                }
            }
        }
        blit(&mut out, rect.width, tile, &cells);
    }
    Ok(out)
}

fn inflate(stream: &mut Decompress, data: &[u8], limit: usize) -> Result<Vec<u8>> {
    ensure!(limit <= MAX_BLOCK, "inflated rectangle exceeds limit");
    let mut out = Vec::new();
    let start = stream.total_in();
    let mut block = [0; 32768];
    loop {
        let used = (stream.total_in() - start) as usize;
        let before = stream.total_out();
        let status = stream.decompress(&data[used..], &mut block, FlushDecompress::Sync)?;
        let count = (stream.total_out() - before) as usize;
        ensure!(
            out.len() + count <= limit,
            "inflated rectangle exceeds declared size"
        );
        out.extend_from_slice(&block[..count]);
        if status == flate2::Status::StreamEnd {
            ensure!(
                (stream.total_in() - start) as usize == data.len(),
                "trailing compressed data"
            );
            stream.reset(true);
            break;
        }
        if (stream.total_in() - start) as usize == data.len() && count < block.len() {
            break;
        }
        ensure!(
            count > 0 || (stream.total_in() - start) as usize > used,
            "stalled compressed stream"
        );
    }
    Ok(out)
}

struct Tiles<'a>(&'a [u8], Layout);
impl<'a> Tiles<'a> {
    fn take(&mut self, size: usize) -> Result<&'a [u8]> {
        let (block, rest) = self
            .0
            .split_at_checked(size)
            .context("incomplete ZRLE tile")?;
        self.0 = rest;
        Ok(block)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn color(&mut self) -> Result<[u8; 3]> {
        let layout = self.1;
        Ok(layout.compact(self.take(layout.cpixel())?))
    }
    fn run(&mut self, limit: usize) -> Result<usize> {
        let mut n = 1;
        loop {
            let b = self.byte()?;
            n += b as usize;
            ensure!(n <= limit, "run exceeds tile");
            if b != 255 {
                return Ok(n);
            }
        }
    }
    fn tile(&mut self, r: Rect) -> Result<Pixels> {
        let mode = self.byte()?;
        ensure!(mode != 129 && mode != 127, "reserved ZRLE mode");
        let palette_size = if mode & 128 == 0 { mode } else { mode & 127 };
        ensure!(mode >= 128 || palette_size <= 16, "invalid ZRLE palette");
        let mut palette = Vec::new();
        for _ in 0..palette_size {
            palette.push(self.color()?);
        }
        if mode == 0 {
            let layout = self.1;
            let bytes = self.take(r.area() * layout.cpixel())?;
            return Ok(layout.compact_pixels(bytes));
        }
        let mut pixels = Vec::with_capacity(r.area());
        match mode {
            1 => pixels.resize(r.area(), palette[0]),
            2..=16 => {
                let bits = if mode <= 2 {
                    1
                } else if mode <= 4 {
                    2
                } else {
                    4
                };
                for _ in 0..r.height {
                    let mut packed = 0;
                    for x in 0..r.width {
                        let shift = 8 - bits - (x * bits % 8);
                        if x * bits % 8 == 0 {
                            packed = self.byte()?;
                        }
                        let index = (packed >> shift) & ((1 << bits) - 1);
                        pixels.push(*palette.get(index as usize).context("invalid ZRLE index")?);
                    }
                }
            }
            _ => {
                while pixels.len() < r.area() {
                    let (color, run) = if mode == 128 {
                        (self.color()?, true)
                    } else {
                        let index = self.byte()?;
                        (
                            *palette
                                .get((index & 127) as usize)
                                .context("invalid ZRLE index")?,
                            index & 128 != 0,
                        )
                    };
                    let n = if run {
                        self.run(r.area() - pixels.len())?
                    } else {
                        1
                    };
                    pixels.resize(pixels.len() + n, color);
                }
            }
        }
        Ok(pixels)
    }
}
pub struct Decoder {
    layout: Layout,
    zrle: Decompress,
    tight: [Decompress; 4],
}
impl Default for Decoder {
    fn default() -> Self {
        Self::new(Layout::default())
    }
}
impl Decoder {
    pub fn new(layout: Layout) -> Self {
        Self {
            layout,
            zrle: Decompress::new(true),
            tight: std::array::from_fn(|_| Decompress::new(true)),
        }
    }
    pub async fn decode<R: AsyncRead + Unpin>(
        &mut self,
        r: &mut R,
        rect: Rect,
        encoding: i32,
    ) -> Result<(Pixels, &'static str)> {
        match encoding {
            0 => Ok((raw(r, rect.area(), self.layout).await?, "raw")),
            5 => Ok((hextile(r, rect, self.layout).await?, "hextile")),
            16 => {
                let n = r.read_u32().await? as usize;
                let packed = bytes(r, n).await?;
                let data = inflate(
                    &mut self.zrle,
                    &packed,
                    rect.area() * (1 + self.layout.cpixel())
                        + tiles(rect, 64).count() * (1 + 127 * self.layout.cpixel()),
                )?;
                let mut decoder = Tiles(&data, self.layout);
                let mut out = vec![[0; 3]; rect.area()];
                for tile in tiles(rect, 64) {
                    let values = decoder.tile(tile)?;
                    blit(&mut out, rect.width, tile, &values);
                }
                ensure!(decoder.0.is_empty(), "extra ZRLE tile data");
                Ok((out, "zrle"))
            }
            7 => Ok((self.tight(r, rect).await?, "tight")),
            _ => bail!("unsupported RFB encoding {encoding}"),
        }
    }
    async fn tight<R: AsyncRead + Unpin>(&mut self, r: &mut R, rect: Rect) -> Result<Pixels> {
        let flags = r.read_u8().await?;
        for (i, stream) in self.tight.iter_mut().enumerate() {
            if flags & (1 << i) != 0 {
                stream.reset(true);
            }
        }
        let op = flags >> 4;
        let stride = self.layout.tight_size();
        if op == 8 {
            let mut pixel = [0; 4];
            r.read_exact(&mut pixel[..stride]).await?;
            return Ok(vec![self.layout.tight(&pixel[..stride]); rect.area()]);
        }
        ensure!(op < 8, "Tight JPEG and other lossy modes are unsupported");
        let filter = if op & 4 != 0 { r.read_u8().await? } else { 0 };
        let mut palette = Vec::new();
        let length = match filter {
            0 | 2 => rect.area() * stride,
            1 => {
                let count = r.read_u8().await? as usize + 1;
                ensure!(count >= 2, "invalid Tight palette");
                for _ in 0..count {
                    let mut c = [0; 4];
                    r.read_exact(&mut c[..stride]).await?;
                    palette.push(self.layout.tight(&c[..stride]));
                }
                if count == 2 {
                    rect.width.div_ceil(8) as usize * rect.height as usize
                } else {
                    rect.area()
                }
            }
            _ => bail!("unsupported Tight filter"),
        };
        let data = if length < 12 {
            bytes(r, length).await?
        } else {
            let a = r.read_u8().await?;
            let mut n = (a & 127) as usize;
            if a & 128 != 0 {
                let b = r.read_u8().await?;
                n |= usize::from(b & 127) << 7;
                if b & 128 != 0 {
                    n |= usize::from(r.read_u8().await?) << 14;
                }
            }
            let chunk = bytes(r, n).await?;
            inflate(&mut self.tight[(op & 3) as usize], &chunk, length)?
        };
        ensure!(data.len() == length, "incomplete Tight pixels");
        if filter == 0 {
            if self.layout.rgb_tight {
                return Ok(data.as_chunks::<3>().0.to_vec());
            }
            return Ok(data
                .chunks_exact(stride)
                .map(|c| self.layout.tight(c))
                .collect());
        }
        let mut out = vec![[0u8; 3]; rect.area()];
        let mut previous = vec![[0i32; 3]; rect.width as usize];
        let mut upper_left = [0; 3];
        let mut left = [0; 3];
        for y in 0..rect.height as usize {
            for x in 0..rect.width as usize {
                let w = rect.width as usize;
                let i = y * w + x;
                if filter == 1 {
                    let index = if palette.len() == 2 {
                        (data[y * w.div_ceil(8) + x / 8] >> (7 - x % 8)) & 1
                    } else {
                        data[i]
                    };
                    out[i] = *palette
                        .get(index as usize)
                        .context("invalid Tight palette index")?;
                } else {
                    if x == 0 {
                        left = [0; 3];
                        upper_left = [0; 3];
                    }
                    let up = previous[x];
                    let delta = self
                        .layout
                        .tight_channels(&data[i * stride..(i + 1) * stride]);
                    left = std::array::from_fn(|c| {
                        let max = self.layout.maximum[c] as i32;
                        ((left[c] + up[c] - upper_left[c]).clamp(0, max) + delta[c] as i32) & max
                    });
                    upper_left = up;
                    previous[x] = left;
                    out[i] = self.layout.rgb(left.map(|n| n as u32));
                }
            }
        }
        Ok(out)
    }
}
