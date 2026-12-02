use anyhow::{Result, ensure};
use flate2::{Compression, Decompress, FlushDecompress, Status, write::ZlibEncoder};
use std::io::Write;

const CAPS: u32 = 1 << 24;
const REQUEST: u32 = 1 << 25;
const PEEK: u32 = 1 << 26;
const NOTIFY: u32 = 1 << 27;
const PROVIDE: u32 = 1 << 28;
const TEXT: u32 = 1;
pub const LIMIT: usize = 1024 * 1024;

#[derive(Default)]
pub struct Clipboard {
    pub enabled: bool,
    pub received: Option<String>,
    pub encoding: Option<&'static str>,
    offer_id: u64,
    pub delivered_offer: Option<u64>,
    actions: u32,
    max_size: usize,
    offer: Option<Vec<u8>>,
}
fn packet(data: &[u8], extended: bool) -> Vec<u8> {
    let n = if extended {
        -(data.len() as i32)
    } else {
        data.len() as i32
    };
    let mut out = vec![6, 0, 0, 0];
    out.extend(n.to_be_bytes());
    out.extend(data);
    out
}
fn action(flags: u32, data: &[u8]) -> Vec<u8> {
    let mut body = flags.to_be_bytes().to_vec();
    body.extend(data);
    packet(&body, true)
}
fn provide(data: &[u8]) -> Result<Vec<u8>> {
    let mut compressed = ZlibEncoder::new(Vec::new(), Compression::fast());
    compressed.write_all(&(data.len() as u32).to_be_bytes())?;
    compressed.write_all(data)?;
    Ok(action(PROVIDE | TEXT, &compressed.finish()?))
}
fn unzip(data: &[u8]) -> Result<Vec<u8>> {
    let mut decoder = Decompress::new(true);
    let mut out = Vec::with_capacity(4096);
    let mut buf = [0u8; 8192];
    loop {
        let used = decoder.total_in() as usize;
        let before = decoder.total_out();
        let status = decoder.decompress(&data[used..], &mut buf, FlushDecompress::Sync)?;
        let n = (decoder.total_out() - before) as usize;
        ensure!(
            out.len() + n <= LIMIT + 4,
            "clipboard expansion exceeds the limit"
        );
        out.extend_from_slice(&buf[..n]);
        if status == Status::StreamEnd {
            ensure!(
                decoder.total_in() as usize == data.len(),
                "extra bytes after clipboard stream"
            );
            return Ok(out);
        }
        if decoder.total_in() as usize == data.len() && n < buf.len() {
            ensure!(
                data.ends_with(&[0, 0, 255, 255]),
                "incomplete clipboard stream"
            );
            return Ok(out);
        }
        ensure!(
            n != 0 || used != decoder.total_in() as usize,
            "stalled clipboard stream"
        );
    }
}
impl Clipboard {
    pub fn set(&mut self, text: &str) -> Result<(Vec<u8>, &'static str, Option<u64>)> {
        ensure!(
            text.len() <= LIMIT && !text.contains('\0'),
            "clipboard text exceeds the limit or contains NUL"
        );
        if !self.enabled {
            let data = text
                .chars()
                .map(|c| u8::try_from(c as u32))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok((packet(&data, false), "iso-8859-1", None));
        }
        let mut data = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\n', "\r\n")
            .into_bytes();
        data.push(0);
        ensure!(
            data.len() <= LIMIT,
            "clipboard exceeds the negotiated implementation limit"
        );
        let immediate = self.actions & PROVIDE != 0 && self.max_size >= data.len();
        let frame = if immediate {
            provide(&data)?
        } else {
            ensure!(
                self.actions & NOTIFY != 0,
                "server cannot receive clipboard offers"
            );
            action(NOTIFY | TEXT, &[])
        };
        self.offer = Some(data);
        self.offer_id = self.offer_id.wrapping_add(1);
        self.delivered_offer = None;
        Ok((frame, "utf-8", (!immediate).then_some(self.offer_id)))
    }
    pub fn incoming(
        &mut self,
        extended: bool,
        data: &[u8],
    ) -> Result<Option<(Vec<u8>, Option<u64>)>> {
        if !extended {
            ensure!(data.len() <= LIMIT, "clipboard exceeds size limit");
            self.offer = None;
            self.received = Some(data.iter().map(|b| char::from(*b)).collect());
            self.encoding = Some("iso-8859-1");
            return Ok(None);
        }
        ensure!(data.len() >= 4, "incomplete clipboard header");
        let flags = u32::from_be_bytes(data[..4].try_into()?);
        let body = &data[4..];
        if flags & CAPS != 0 {
            ensure!(
                body.len() == 4 * (flags & 0xffff).count_ones() as usize,
                "invalid clipboard capabilities"
            );
            self.actions = flags;
            self.enabled = flags & TEXT != 0 && flags & PROVIDE != 0;
            if flags & TEXT != 0 {
                self.max_size = u32::from_be_bytes(body[..4].try_into()?) as usize;
            }
            return Ok(Some((
                action(
                    CAPS | REQUEST | PEEK | NOTIFY | PROVIDE | TEXT,
                    &(LIMIT as u32).to_be_bytes(),
                ),
                None,
            )));
        }
        let response = match flags & 0xff00_0000 {
            REQUEST if flags & TEXT != 0 => {
                return self
                    .offer
                    .as_ref()
                    .map(|data| Ok((provide(data)?, Some(self.offer_id))))
                    .transpose();
            }
            PEEK => Some(action(NOTIFY | u32::from(self.offer.is_some()), &[])),
            NOTIFY if flags & TEXT != 0 => Some(action(REQUEST | TEXT, &[])),
            PROVIDE if flags & TEXT != 0 => {
                let decoded = unzip(body)?;
                ensure!(
                    decoded.len() >= 5 && decoded.len() <= LIMIT + 4,
                    "invalid clipboard size"
                );
                let n = u32::from_be_bytes(decoded[..4].try_into()?) as usize;
                ensure!(
                    n > 0
                        && n == decoded.len() - 4
                        && decoded[3 + n] == 0
                        && !decoded[4..3 + n].contains(&0),
                    "invalid clipboard text"
                );
                self.offer = None;
                self.received =
                    Some(std::str::from_utf8(&decoded[4..3 + n])?.replace("\r\n", "\n"));
                self.encoding = Some("utf-8");
                None
            }
            _ => None,
        };
        Ok(response.map(|data| (data, None)))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deferred_clipboard_transfer_and_change_of_owner() {
        let mut sender = Clipboard::default();
        let mut caps = (CAPS | PROVIDE | NOTIFY | REQUEST | TEXT)
            .to_be_bytes()
            .to_vec();
        caps.extend(1u32.to_be_bytes());
        sender.incoming(true, &caps).unwrap();
        let (_, _, deferred) = sender.set("é\n中").unwrap();
        assert!(deferred.is_some());
        let (provided, delivery) = sender
            .incoming(true, &(REQUEST | TEXT).to_be_bytes())
            .unwrap()
            .unwrap();
        assert_eq!(delivery, deferred);
        assert_eq!(sender.delivered_offer, None);
        sender.incoming(true, &provided[8..]).unwrap();
        assert_eq!(sender.received.as_deref(), Some("é\n中"));
        assert!(
            sender
                .incoming(true, &(REQUEST | TEXT).to_be_bytes())
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn invalid_compressed_payload_and_embedded_nul_are_rejected() {
        let mut state = Clipboard::default();
        let mut data = provide(b"ok\0").unwrap();
        data.extend([2, 3]);
        assert!(state.incoming(true, &data[8..]).is_err());
        assert!(
            state
                .incoming(true, &provide(b"a\0b\0").unwrap()[8..])
                .is_err()
        );
        let payload = [0, 0, 0, 3, b'o', b'k', 0];
        let mut stream = flate2::Compress::new(Compression::fast(), true);
        let mut data = Vec::with_capacity(128);
        stream
            .compress_vec(&payload, &mut data, flate2::FlushCompress::Sync)
            .unwrap();
        assert_eq!(unzip(&data).unwrap(), payload);
        data.pop();
        assert!(unzip(&data).is_err());
    }
}
