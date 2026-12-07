use crate::frame::{Rect, Surface};
use crate::pixel::Layout;
use anyhow::{Context, Result, bail, ensure};
use flate2::{Decompress, FlushDecompress};
use tokio::io::{AsyncRead, AsyncReadExt};

#[cfg(test)]
type Pixels = Vec<[u8; 3]>;
pub const MAX_BLOCK: usize = 128 * 1024 * 1024;

pub async fn bytes<R: AsyncRead + Unpin>(r: &mut R, n: usize) -> Result<Vec<u8>> {
    ensure!(n <= MAX_BLOCK, "message exceeds byte limit");
    let mut data = vec![0; n];
    r.read_exact(&mut data).await?;
    Ok(data)
}

async fn read_into<R: AsyncRead + Unpin>(r: &mut R, buf: &mut Vec<u8>, n: usize) -> Result<()> {
    ensure!(n <= MAX_BLOCK, "message exceeds byte limit");
    if buf.len() < n {
        buf.resize(n, 0);
    }
    r.read_exact(&mut buf[..n]).await?;
    Ok(())
}

#[inline]
async fn pixel<R: AsyncRead + Unpin>(r: &mut R, layout: Layout) -> Result<[u8; 3]> {
    let mut b = [0; 4];
    r.read_exact(&mut b[..layout.stride]).await?;
    Ok(layout.pixel(&b[..layout.stride]))
}

struct Target<'a> {
    buf: &'a mut [[u8; 3]],
    stride: usize,
    ox: usize,
    oy: usize,
}

impl<'a> Target<'a> {
    #[inline]
    fn row_mut(&mut self, y: usize, x: usize, width: usize) -> &mut [[u8; 3]] {
        let start = (self.oy + y) * self.stride + self.ox + x;
        &mut self.buf[start..start + width]
    }
    #[inline]
    fn contiguous(&self, rect: Rect) -> bool {
        self.ox == 0 && self.oy == 0 && self.stride == rect.width as usize
    }
}

fn tiles(rect: Rect, size: u32) -> impl Iterator<Item = Rect> {
    (0..rect.height).step_by(size as usize).flat_map(move |y| {
        (0..rect.width)
            .step_by(size as usize)
            .map(move |x| Rect::new(x, y, size.min(rect.width - x), size.min(rect.height - y)))
    })
}

async fn hextile_into<R: AsyncRead + Unpin>(
    r: &mut R,
    rect: Rect,
    layout: Layout,
    dst: &mut Target<'_>,
) -> Result<()> {
    let (mut background, mut foreground) = (None, None);
    let mut raw_buf = [0u8; 16 * 16 * 4];
    let mut sub_buf = [0u8; 255 * 6];
    let stride = layout.stride;
    for tile in tiles(rect, 16) {
        let flags = r.read_u8().await?;
        ensure!(flags <= 31, "invalid Hextile flags");
        if flags & 1 != 0 {
            let nbytes = tile.area() * stride;
            r.read_exact(&mut raw_buf[..nbytes]).await?;
            let row_bytes = tile.width as usize * stride;
            for dy in 0..tile.height as usize {
                let src = &raw_buf[dy * row_bytes..(dy + 1) * row_bytes];
                let out = dst.row_mut(tile.y as usize + dy, tile.x as usize, tile.width as usize);
                layout.raw_into(src, out);
            }
            continue;
        }
        if flags & 2 != 0 {
            background = Some(pixel(r, layout).await?);
        }
        if flags & 4 != 0 {
            foreground = Some(pixel(r, layout).await?);
        }
        let bg = background.context("Hextile background is undefined")?;
        for dy in 0..tile.height as usize {
            dst.row_mut(tile.y as usize + dy, tile.x as usize, tile.width as usize)
                .fill(bg);
        }
        if flags & 8 != 0 {
            let subrects = r.read_u8().await? as usize;
            let colored = flags & 16 != 0;
            let entry = if colored { stride + 2 } else { 2 };
            let total = subrects * entry;
            r.read_exact(&mut sub_buf[..total]).await?;
            let fg = if colored {
                None
            } else {
                Some(foreground.context("Hextile foreground is undefined")?)
            };
            let tile_bounds = Rect::full(tile.width, tile.height);
            for chunk in sub_buf[..total].chunks_exact(entry) {
                let (color, xy, wh) = if colored {
                    (
                        layout.pixel(&chunk[..stride]),
                        chunk[stride],
                        chunk[stride + 1],
                    )
                } else {
                    (fg.unwrap(), chunk[0], chunk[1])
                };
                let patch = Rect::new(
                    (xy >> 4).into(),
                    (xy & 15).into(),
                    u32::from(wh >> 4) + 1,
                    u32::from(wh & 15) + 1,
                );
                ensure!(
                    tile_bounds.contains(patch),
                    "Hextile subrectangle exceeds tile"
                );
                for py in patch.y..patch.y + patch.height {
                    dst.row_mut(
                        (tile.y + py) as usize,
                        (tile.x + patch.x) as usize,
                        patch.width as usize,
                    )
                    .fill(color);
                }
            }
        }
    }
    Ok(())
}

fn inflate_into(
    stream: &mut Decompress,
    data: &[u8],
    limit: usize,
    out: &mut Vec<u8>,
) -> Result<()> {
    ensure!(limit <= MAX_BLOCK, "inflated rectangle exceeds limit");
    out.clear();
    let start = stream.total_in();
    let initial = data
        .len()
        .saturating_mul(4)
        .clamp(32_768, 262_144)
        .min(limit.max(1));
    if out.capacity() < initial {
        out.reserve(initial - out.capacity());
    }
    loop {
        let used = (stream.total_in() - start) as usize;
        if out.len() == limit {
            let mut probe = [0u8; 1];
            let before = stream.total_out();
            let status = stream.decompress(&data[used..], &mut probe, FlushDecompress::Sync)?;
            let count = (stream.total_out() - before) as usize;
            ensure!(count == 0, "inflated rectangle exceeds declared size");
            if status == flate2::Status::StreamEnd {
                ensure!(
                    (stream.total_in() - start) as usize == data.len(),
                    "trailing compressed data"
                );
                stream.reset(true);
                break;
            }
            if (stream.total_in() - start) as usize == data.len() {
                break;
            }
            ensure!(
                (stream.total_in() - start) as usize > used,
                "stalled compressed stream"
            );
            continue;
        }
        if out.len() == out.capacity() {
            let grow = (limit - out.len()).min(out.capacity().max(32_768));
            out.reserve(grow);
        }
        let before = stream.total_out();
        let status = stream.decompress_vec(&data[used..], out, FlushDecompress::Sync)?;
        let count = (stream.total_out() - before) as usize;
        ensure!(
            out.len() <= limit,
            "inflated rectangle exceeds declared size"
        );
        if status == flate2::Status::StreamEnd {
            ensure!(
                (stream.total_in() - start) as usize == data.len(),
                "trailing compressed data"
            );
            stream.reset(true);
            break;
        }
        if (stream.total_in() - start) as usize == data.len() && out.len() < out.capacity() {
            break;
        }
        ensure!(
            count > 0 || (stream.total_in() - start) as usize > used,
            "stalled compressed stream"
        );
    }
    Ok(())
}

struct Tiles<'a>(&'a [u8], Layout);
impl<'a> Tiles<'a> {
    #[inline]
    fn take(&mut self, size: usize) -> Result<&'a [u8]> {
        let (block, rest) = self
            .0
            .split_at_checked(size)
            .context("incomplete ZRLE tile")?;
        self.0 = rest;
        Ok(block)
    }
    #[inline]
    fn byte(&mut self) -> Result<u8> {
        let (&b, rest) = self.0.split_first().context("incomplete ZRLE tile")?;
        self.0 = rest;
        Ok(b)
    }
    #[inline]
    fn color(&mut self) -> Result<[u8; 3]> {
        let layout = self.1;
        Ok(layout.compact(self.take(layout.cpixel())?))
    }
    #[inline]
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
    fn tile_into(&mut self, r: Rect, dst: &mut Target<'_>) -> Result<()> {
        let mode = self.byte()?;
        ensure!(mode != 129 && mode != 127, "reserved ZRLE mode");
        let palette_size = usize::from(if mode & 128 == 0 { mode } else { mode & 127 });
        ensure!(mode >= 128 || palette_size <= 16, "invalid ZRLE palette");
        let mut palette = [[0u8; 3]; 128];
        for slot in &mut palette[..palette_size] {
            *slot = self.color()?;
        }
        let tw = r.width as usize;
        let th = r.height as usize;
        let tx = r.x as usize;
        let ty = r.y as usize;
        if mode == 0 {
            let layout = self.1;
            let cp = layout.cpixel();
            let raw = self.take(r.area() * cp)?;
            let row_bytes = tw * cp;
            for dy in 0..th {
                let src = &raw[dy * row_bytes..(dy + 1) * row_bytes];
                let out = dst.row_mut(ty + dy, tx, tw);
                layout.compact_into(src, out);
            }
            return Ok(());
        }
        match mode {
            1 => {
                let c = palette[0];
                for dy in 0..th {
                    dst.row_mut(ty + dy, tx, tw).fill(c);
                }
            }
            2..=16 => {
                let bits: u32 = if mode <= 2 {
                    1
                } else if mode <= 4 {
                    2
                } else {
                    4
                };
                let mask = (1u8 << bits) - 1;
                let row_bytes = (tw * bits as usize).div_ceil(8);
                let packed_rows = self.take(row_bytes * th)?;
                for dy in 0..th {
                    let src_row = &packed_rows[dy * row_bytes..(dy + 1) * row_bytes];
                    let out = dst.row_mut(ty + dy, tx, tw);
                    let mut x = 0;
                    for &packed in src_row {
                        let mut shift = 8 - bits;
                        loop {
                            let index = ((packed >> shift) & mask) as usize;
                            ensure!(index < palette_size, "invalid ZRLE index");
                            out[x] = palette[index];
                            x += 1;
                            if x == tw || shift == 0 {
                                break;
                            }
                            shift -= bits;
                        }
                    }
                }
            }
            _ => {
                let area = r.area();
                let mut written = 0usize;
                let mut row = 0usize;
                let mut col = 0usize;
                while written < area {
                    let (color, is_run) = if mode == 128 {
                        (self.color()?, true)
                    } else {
                        let index = self.byte()?;
                        let idx = (index & 127) as usize;
                        ensure!(idx < palette_size, "invalid ZRLE index");
                        (palette[idx], index & 128 != 0)
                    };
                    let mut n = if is_run { self.run(area - written)? } else { 1 };
                    written += n;
                    while n > 0 {
                        let take = n.min(tw - col);
                        dst.row_mut(ty + row, tx + col, take).fill(color);
                        col += take;
                        if col == tw {
                            col = 0;
                            row += 1;
                        }
                        n -= take;
                    }
                }
            }
        }
        Ok(())
    }
}

pub struct Decoder {
    layout: Layout,
    zrle: Decompress,
    tight: [Decompress; 4],
    wire: Vec<u8>,
    inflated: Vec<u8>,
    pixels: Vec<[u8; 3]>,
    grad_prev: Vec<[i32; 3]>,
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
            wire: Vec::new(),
            inflated: Vec::new(),
            pixels: Vec::new(),
            grad_prev: Vec::new(),
        }
    }

    #[cfg(test)]
    pub async fn decode<R: AsyncRead + Unpin>(
        &mut self,
        r: &mut R,
        rect: Rect,
        encoding: i32,
    ) -> Result<(Pixels, &'static str)> {
        let area = rect.area();
        let mut out = vec![[0u8; 3]; area];
        let mut target = Target {
            buf: &mut out,
            stride: rect.width as usize,
            ox: 0,
            oy: 0,
        };
        let name = self.decode_into(r, rect, encoding, &mut target).await?;
        Ok((out, name))
    }

    pub async fn decode_to_surface<R: AsyncRead + Unpin>(
        &mut self,
        r: &mut R,
        rect: Rect,
        encoding: i32,
        surface: &mut Surface,
    ) -> Result<()> {
        ensure!(
            surface.bounds().contains(rect),
            "rectangle exceeds framebuffer"
        );
        if let Some((buf, stride)) = surface.raw_mut_if_unique() {
            let mut target = Target {
                buf,
                stride: stride as usize,
                ox: rect.x as usize,
                oy: rect.y as usize,
            };
            let name = self.decode_into(r, rect, encoding, &mut target).await?;
            surface.mark_written(rect, name);
            return Ok(());
        }
        let area = rect.area();
        if self.pixels.len() < area {
            self.pixels.resize(area, [0u8; 3]);
        }
        let mut pixels = std::mem::take(&mut self.pixels);
        let result = {
            let mut target = Target {
                buf: &mut pixels[..area],
                stride: rect.width as usize,
                ox: 0,
                oy: 0,
            };
            self.decode_into(r, rect, encoding, &mut target).await
        };
        self.pixels = pixels;
        let name = result?;
        surface.put_pixels(rect, &self.pixels[..area], name)
    }

    async fn decode_into<R: AsyncRead + Unpin>(
        &mut self,
        r: &mut R,
        rect: Rect,
        encoding: i32,
        dst: &mut Target<'_>,
    ) -> Result<&'static str> {
        match encoding {
            0 => {
                let nbytes = rect.area() * self.layout.stride;
                read_into(r, &mut self.wire, nbytes).await?;
                let data = &self.wire[..nbytes];
                if dst.contiguous(rect) {
                    self.layout.raw_into(data, &mut dst.buf[..rect.area()]);
                } else {
                    let w = rect.width as usize;
                    let row_bytes = w * self.layout.stride;
                    for dy in 0..rect.height as usize {
                        let src = &data[dy * row_bytes..(dy + 1) * row_bytes];
                        let out = dst.row_mut(dy, 0, w);
                        self.layout.raw_into(src, out);
                    }
                }
                Ok("raw")
            }
            5 => {
                hextile_into(r, rect, self.layout, dst).await?;
                Ok("hextile")
            }
            16 => {
                let n = r.read_u32().await? as usize;
                read_into(r, &mut self.wire, n).await?;
                let limit = rect.area() * (1 + self.layout.cpixel())
                    + tiles(rect, 64).count() * (1 + 127 * self.layout.cpixel());
                inflate_into(&mut self.zrle, &self.wire[..n], limit, &mut self.inflated)?;
                let mut decoder = Tiles(&self.inflated, self.layout);
                for tile in tiles(rect, 64) {
                    decoder.tile_into(tile, dst)?;
                }
                ensure!(decoder.0.is_empty(), "extra ZRLE tile data");
                Ok("zrle")
            }
            7 => {
                self.tight_into(r, rect, dst).await?;
                Ok("tight")
            }
            _ => bail!("unsupported RFB encoding {encoding}"),
        }
    }

    async fn tight_into<R: AsyncRead + Unpin>(
        &mut self,
        r: &mut R,
        rect: Rect,
        dst: &mut Target<'_>,
    ) -> Result<()> {
        let flags = r.read_u8().await?;
        for (i, stream) in self.tight.iter_mut().enumerate() {
            if flags & (1 << i) != 0 {
                stream.reset(true);
            }
        }
        let op = flags >> 4;
        let stride = self.layout.tight_size();
        let w = rect.width as usize;
        let h = rect.height as usize;
        if op == 8 {
            let mut px = [0; 4];
            r.read_exact(&mut px[..stride]).await?;
            let color = self.layout.tight(&px[..stride]);
            if dst.contiguous(rect) {
                dst.buf[..rect.area()].fill(color);
            } else {
                for dy in 0..h {
                    dst.row_mut(dy, 0, w).fill(color);
                }
            }
            return Ok(());
        }
        ensure!(op < 8, "Tight JPEG and other lossy modes are unsupported");
        let filter = if op & 4 != 0 { r.read_u8().await? } else { 0 };
        let mut palette = [[0u8; 3]; 256];
        let mut palette_len = 0usize;
        let length = match filter {
            0 | 2 => rect.area() * stride,
            1 => {
                let count = r.read_u8().await? as usize + 1;
                ensure!(count >= 2, "invalid Tight palette");
                let mut raw_pal = [0u8; 256 * 4];
                r.read_exact(&mut raw_pal[..count * stride]).await?;
                for (i, chunk) in raw_pal[..count * stride].chunks_exact(stride).enumerate() {
                    palette[i] = self.layout.tight(chunk);
                }
                palette_len = count;
                if count == 2 {
                    rect.width.div_ceil(8) as usize * h
                } else {
                    rect.area()
                }
            }
            _ => bail!("unsupported Tight filter"),
        };
        if length < 12 {
            read_into(r, &mut self.inflated, length).await?;
            self.inflated.truncate(length);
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
            read_into(r, &mut self.wire, n).await?;
            inflate_into(
                &mut self.tight[(op & 3) as usize],
                &self.wire[..n],
                length,
                &mut self.inflated,
            )?;
        }
        ensure!(self.inflated.len() == length, "incomplete Tight pixels");
        let data = &self.inflated[..length];
        if filter == 0 {
            if dst.contiguous(rect) {
                self.layout.tight_into(data, &mut dst.buf[..rect.area()]);
            } else {
                let row_bytes = w * stride;
                for dy in 0..h {
                    let src = &data[dy * row_bytes..(dy + 1) * row_bytes];
                    let out = dst.row_mut(dy, 0, w);
                    self.layout.tight_into(src, out);
                }
            }
            return Ok(());
        }
        if filter == 1 {
            if palette_len == 2 {
                let c0 = palette[0];
                let c1 = palette[1];
                let row_bytes = w.div_ceil(8);
                for dy in 0..h {
                    let src_row = &data[dy * row_bytes..(dy + 1) * row_bytes];
                    let out = dst.row_mut(dy, 0, w);
                    let mut x = 0;
                    for &byte in src_row {
                        let mut bit = 7i32;
                        while bit >= 0 && x < w {
                            out[x] = if (byte >> bit) & 1 == 0 { c0 } else { c1 };
                            x += 1;
                            bit -= 1;
                        }
                    }
                }
            } else {
                ensure!(
                    data.iter().all(|&idx| (idx as usize) < palette_len),
                    "invalid Tight palette index"
                );
                if dst.contiguous(rect) {
                    for (&idx, out) in data.iter().zip(dst.buf[..rect.area()].iter_mut()) {
                        *out = palette[idx as usize];
                    }
                } else {
                    for dy in 0..h {
                        let src_row = &data[dy * w..(dy + 1) * w];
                        let out = dst.row_mut(dy, 0, w);
                        for (&idx, slot) in src_row.iter().zip(out.iter_mut()) {
                            *slot = palette[idx as usize];
                        }
                    }
                }
            }
            return Ok(());
        }
        // filter == 2 (Gradient)
        if self.grad_prev.len() < w {
            self.grad_prev.resize(w, [0; 3]);
        }
        let previous = &mut self.grad_prev[..w];
        previous.fill([0; 3]);
        if self.layout.rgb_tight {
            let row_bytes = w * 3;
            for dy in 0..h {
                let src_row = &data[dy * row_bytes..(dy + 1) * row_bytes];
                let out = dst.row_mut(dy, 0, w);
                let mut left = [0i32; 3];
                let mut upper_left = [0i32; 3];
                for ((delta, prev), slot) in src_row
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .zip(previous.iter_mut())
                    .zip(out.iter_mut())
                {
                    let up = *prev;
                    let r = ((left[0] + up[0] - upper_left[0]).clamp(0, 255) + i32::from(delta[0]))
                        & 255;
                    let g = ((left[1] + up[1] - upper_left[1]).clamp(0, 255) + i32::from(delta[1]))
                        & 255;
                    let b = ((left[2] + up[2] - upper_left[2]).clamp(0, 255) + i32::from(delta[2]))
                        & 255;
                    upper_left = up;
                    left = [r, g, b];
                    *prev = left;
                    *slot = [r as u8, g as u8, b as u8];
                }
            }
        } else {
            let max = self.layout.maximum.map(|m| m as i32);
            let row_bytes = w * stride;
            for dy in 0..h {
                let src_row = &data[dy * row_bytes..(dy + 1) * row_bytes];
                let out = dst.row_mut(dy, 0, w);
                let mut left = [0i32; 3];
                let mut upper_left = [0i32; 3];
                for ((chunk, prev), slot) in src_row
                    .chunks_exact(stride)
                    .zip(previous.iter_mut())
                    .zip(out.iter_mut())
                {
                    let up = *prev;
                    let delta = self.layout.tight_channels(chunk);
                    left = std::array::from_fn(|c| {
                        ((left[c] + up[c] - upper_left[c]).clamp(0, max[c]) + delta[c] as i32)
                            & max[c]
                    });
                    upper_left = up;
                    *prev = left;
                    *slot = self.layout.rgb(left.map(|n| n as u32));
                }
            }
        }
        Ok(())
    }
}
