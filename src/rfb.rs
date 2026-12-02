use crate::{
    clipboard::{Clipboard, LIMIT},
    codec::{Decoder, bytes},
    config::{Config, Endpoint},
    frame::{Coverage, Frame, Rect, Surface},
    transport::{self, Socket},
};
use anyhow::{Context, Result, bail, ensure};
use des::{
    Des,
    cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray},
};
use serde_json::{Value, json};
use std::{
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context as Task, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader, ReadBuf, WriteHalf},
    sync::{Mutex as AsyncMutex, oneshot, watch},
    task::JoinHandle,
    time::timeout,
};

type Writer = Arc<AsyncMutex<WriteHalf<Socket>>>;
pub type State = Arc<Mutex<Live>>;
const LED_VM: i32 = 0x574d5668;
const EXT_CLIP: i32 = 0xc0a1e5ceu32 as i32;

struct PendingCapture {
    coverage: Coverage,
    reply: oneshot::Sender<(Frame, u64)>,
}

pub struct Live {
    pub desktop: Rect,
    pub frame: Option<Frame>,
    pub leds: Option<Value>,
    pub clipboard: Clipboard,
    pub fence: bool,
    pub continuous: bool,
    pub failure: Option<String>,
    pub connected: bool,
    capture: Option<PendingCapture>,
    pub resizes: u64,
}
struct Counted<R> {
    io: R,
    bytes: Arc<AtomicU64>,
}
impl<R: AsyncRead + Unpin> AsyncRead for Counted<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Task<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let prev = buf.filled().len();
        let res = Pin::new(&mut self.io).poll_read(cx, buf);
        self.bytes
            .fetch_add((buf.filled().len() - prev) as u64, Ordering::Relaxed);
        res
    }
}
pub struct Link {
    pub name: String,
    pub state: State,
    writer: Writer,
    updates: watch::Receiver<u64>,
    reader: JoinHandle<()>,
    pub bytes: Arc<AtomicU64>,
}
impl<W: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for Counted<W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Task<'_>,
        data: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, data)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Task<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Task<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}
impl Drop for Link {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

async fn handshake(
    socket: &mut Socket,
    password: &str,
    encoding: &str,
) -> Result<(String, Rect, crate::pixel::Layout)> {
    let mut banner = [0; 12];
    socket.read_exact(&mut banner).await?;
    ensure!(
        &banner[..8] == b"RFB 003." && banner[11] == b'\n',
        "unrecognized RFB version"
    );
    let v: u8 = std::str::from_utf8(&banner[8..11])?.parse()?;
    ensure!(v >= 3, "unsupported RFB version");
    let version = if v >= 8 {
        8
    } else if v >= 7 {
        7
    } else {
        3
    };
    socket
        .write_all(format!("RFB 003.{version:03}\n").as_bytes())
        .await?;
    let auth = if version == 3 {
        socket.read_u32().await?
    } else {
        let n = socket.read_u8().await?;
        ensure!(n > 0, "server refused the connection");
        let offered = bytes(socket, n as usize).await?;
        let choice = if offered.contains(&2) && !password.is_empty() {
            2
        } else if offered.contains(&1) {
            1
        } else if offered.contains(&2) {
            2
        } else {
            bail!("no supported authentication method")
        };
        socket.write_u8(choice).await?;
        u32::from(choice)
    };
    match auth {
        1 => {}
        2 => {
            ensure!(
                !password.is_empty(),
                "VNC authentication requires a password"
            );
            let mut key = [0; 8];
            let latin = password
                .chars()
                .map(|c| u8::try_from(c as u32))
                .collect::<Result<Vec<_>, _>>()
                .context("VNC password must be Latin-1")?;
            for (dst, src) in key.iter_mut().zip(latin) {
                *dst = src.reverse_bits();
            }
            let cipher = Des::new_from_slice(&key)?;
            let mut challenge = [0; 16];
            socket.read_exact(&mut challenge).await?;
            for block in challenge.chunks_exact_mut(8) {
                cipher.encrypt_block(GenericArray::from_mut_slice(block));
            }
            socket.write_all(&challenge).await?;
        }
        _ => bail!("unsupported RFB authentication"),
    }
    if auth == 2 || version == 8 {
        ensure!(socket.read_u32().await? == 0, "VNC authentication failed");
    }
    socket.write_u8(1).await?;
    let width = socket.read_u16().await?;
    let height = socket.read_u16().await?;
    let format = bytes(socket, 16).await?;
    let layout = crate::pixel::Layout::parse(&format)?;
    let n = socket.read_u32().await? as usize;
    ensure!(n <= 65536, "desktop name exceeds limit");
    let name = String::from_utf8_lossy(&bytes(socket, n).await?).into_owned();
    let mut setup = vec![0, 0, 0, 0];
    setup.extend(format);
    let mut formats: Vec<i32> = match encoding {
        "auto" => vec![16, 7, 5, 1, 0],
        "zrle" => vec![16, 0],
        "tight" => vec![7, 0],
        "hextile" => vec![5, 0],
        _ => vec![0],
    };
    formats.extend([-223, -224, -239, -232, EXT_CLIP, -312, -313, LED_VM, -261]);
    setup.extend([2, 0]);
    setup.extend((formats.len() as u16).to_be_bytes());
    for f in formats {
        setup.extend(f.to_be_bytes());
    }
    socket.write_all(&setup).await?;
    socket.flush().await?;
    Ok((name, Rect::full(width.into(), height.into()), layout))
}
fn request(area: Rect) -> Vec<u8> {
    let mut packet = vec![3, 0];
    for n in area.array() {
        packet.extend((n as u16).to_be_bytes());
    }
    packet
}
async fn send(writer: &Writer, data: &[u8]) -> Result<()> {
    let mut io = writer.lock().await;
    io.write_all(data).await?;
    io.flush().await?;
    Ok(())
}
impl Link {
    pub async fn open(endpoint: &Endpoint, password: &str, cfg: &Config) -> Result<Self> {
        Ok(Self::initialize(endpoint, password, cfg, None, false)
            .await?
            .0)
    }
    pub async fn snapshot(
        endpoint: &Endpoint,
        password: &str,
        cfg: &Config,
        region: Option<Rect>,
    ) -> Result<(Frame, u64)> {
        let (link, frame) = Self::initialize(endpoint, password, cfg, region, true).await?;
        let received = link.bytes.load(Ordering::Relaxed);
        link.close().await;
        Ok((
            frame.context("short capture connection returned no complete frame")?,
            received,
        ))
    }
    async fn initialize(
        endpoint: &Endpoint,
        password: &str,
        cfg: &Config,
        scope: Option<Rect>,
        require_frame: bool,
    ) -> Result<(Self, Option<Frame>)> {
        let count = Arc::new(AtomicU64::new(0));
        let (socket, name, desktop, layout) = timeout(cfg.timeout, async {
            let stream = transport::open(endpoint, cfg.ca.as_deref()).await?;
            let mut socket: Socket = Box::new(Counted {
                io: stream,
                bytes: count.clone(),
            });
            let (name, desktop, layout) = handshake(&mut socket, password, &cfg.encoding).await?;
            Ok::<_, anyhow::Error>((socket, name, desktop, layout))
        })
        .await
        .context("RFB handshake timeout")??;
        let surface = Surface::new(desktop.width, desktop.height)?;
        if let Some(region) = scope.filter(|_| desktop.area() > 0) {
            ensure!(
                desktop.contains(region),
                "snapshot region is outside the desktop"
            );
        }
        let state = Arc::new(Mutex::new(Live {
            desktop,
            frame: None,
            leds: None,
            clipboard: Clipboard::default(),
            fence: false,
            continuous: false,
            failure: None,
            connected: true,
            capture: None,
            resizes: 0,
        }));
        let (rx, tx) = tokio::io::split(socket);
        let writer = Arc::new(AsyncMutex::new(tx));
        let (events, updates) = watch::channel(0);
        let counted = BufReader::new(rx);
        let (s, w) = (state.clone(), writer.clone());
        let reader = tokio::spawn(async move {
            let result = receive(counted, &w, &s, &events, surface, layout, scope).await;
            let mut live = s.lock().unwrap();
            live.connected = false;
            live.frame = None;
            live.capture = None;
            live.leds = None;
            live.clipboard = Clipboard::default();
            live.failure = Some(
                result
                    .err()
                    .map_or_else(|| "RFB stream closed".into(), |e| e.to_string()),
            );
            events.send_modify(|n| *n += 1);
        });
        let link = Self {
            name,
            state,
            writer,
            updates,
            reader,
            bytes: count,
        };
        let frame = if desktop.area() > 0 || require_frame {
            match link.capture(scope, cfg.timeout).await {
                Ok((frame, _)) => Some(frame),
                Err(e) if require_frame || !link.state.lock().unwrap().connected => return Err(e),
                Err(_) => None,
            }
        } else {
            link.send(&request(Rect::full(1, 1))).await?;
            None
        };
        Ok((link, frame))
    }
    pub async fn send(&self, data: &[u8]) -> Result<()> {
        send(&self.writer, data).await
    }
    pub async fn close(&self) {
        self.reader.abort();
        let _ = self.writer.lock().await.shutdown().await;
    }
    pub async fn capture(&self, region: Option<Rect>, duration: Duration) -> Result<(Frame, u64)> {
        let mut events = self.updates.clone();
        events.borrow_and_update();
        timeout(duration, async {
            // RFB replies carry no request ID. Drain a timed-out request before issuing another.
            let (mut reply, area) = loop {
                {
                    let mut s = self.state.lock().unwrap();
                    ensure!(s.connected, "RFB connection closed");
                    if s.capture.is_none() {
                        let area = if s.desktop.area() == 0 {
                            s.desktop
                        } else {
                            region.unwrap_or(s.desktop)
                        };
                        if area.area() > 0 {
                            ensure!(s.desktop.contains(area), "capture outside desktop");
                        }
                        let (sender, receiver) = oneshot::channel();
                        s.capture = Some(PendingCapture { coverage: Coverage::new(area), reply: sender });
                        break (
                            receiver,
                            if area.area() == 0 {
                                Rect::full(1, 1)
                            } else {
                                area
                            },
                        );
                    }
                }
                events.changed().await.context("RFB stream closed")?;
            };
            self.send(&request(area)).await?;
            loop {
                tokio::select! {
                    biased;
                    result = &mut reply => return result.map_err(|_| {
                        let live = self.state.lock().unwrap();
                        anyhow::anyhow!("{}", live.failure.as_deref().unwrap_or("RFB stream closed"))
                    }),
                    update = events.changed() => {
                        update.context("RFB stream closed")?;
                        let live = self.state.lock().unwrap();
                        if let Some(r) = region.filter(|_| live.desktop.area() > 0) {
                            ensure!(live.desktop.contains(r), "capture outside resized desktop");
                        }
                    }
                }
            }
        })
        .await
        .context("timed out waiting for a complete framebuffer update")?
    }
    pub async fn set_clipboard(&self, text: &str) -> Result<(&'static str, Option<u64>)> {
        let ((data, encoding, deferred), epoch) = {
            let mut s = self.state.lock().unwrap();
            let epoch = s.clipboard.sent_generation;
            (s.clipboard.set(text)?, epoch)
        };
        self.send(&data).await?;
        Ok((encoding, deferred.then_some(epoch)))
    }
    pub async fn await_clipboard(&self, epoch: u64, duration: Duration) -> Result<bool> {
        let mut rx = self.updates.clone();
        rx.borrow_and_update();
        timeout(duration, async {
            loop {
                {
                    let s = self.state.lock().unwrap();
                    ensure!(s.connected, "connection closed during clipboard delivery");
                    if s.clipboard.sent_generation > epoch {
                        return Ok::<_, anyhow::Error>(true);
                    }
                }
                rx.changed().await?;
            }
        })
        .await
        .unwrap_or(Ok(false))
    }
}
async fn receive<R: AsyncRead + Unpin>(
    mut r: R,
    w: &Writer,
    state: &State,
    events: &watch::Sender<u64>,
    mut surface: Surface,
    layout: crate::pixel::Layout,
    scope: Option<Rect>,
) -> Result<()> {
    let mut decoder = Decoder::new(layout);
    loop {
        match r.read_u8().await? {
            0 => {
                r.read_u8().await?;
                let count = r.read_u16().await?;
                let mut changes = Vec::new();
                let mut resized = false;
                for _ in 0..count {
                    let x = r.read_u16().await? as u32;
                    let y = r.read_u16().await? as u32;
                    let width = r.read_u16().await? as u32;
                    let height = r.read_u16().await? as u32;
                    let encoding = r.read_i32().await?;
                    let rect = Rect::new(x, y, width, height);
                    match encoding {
                        -224 => break,
                        -232 => {}
                        -239 => {
                            bytes(
                                &mut r,
                                rect.area() * layout.stride
                                    + width.div_ceil(8) as usize * height as usize,
                            )
                            .await?;
                        }
                        -223 => {
                            surface = Surface::new(width, height)?;
                            changes.clear();
                            resized = true;
                            let mut s = state.lock().unwrap();
                            s.desktop = surface.bounds();
                            s.resizes += 1;
                            s.frame = None;
                            if let Some(capture) = &mut s.capture {
                                capture.coverage = Coverage::new(surface.bounds());
                            }
                        }
                        LED_VM | -261 => {
                            let bits = if encoding == LED_VM {
                                r.read_u32().await?
                            } else {
                                r.read_u8().await? as u32
                            };
                            state.lock().unwrap().leds = Some(
                                json!({"source":if encoding==LED_VM{"vmware"}else{"qemu"},"caps_lock":bits&4!=0,"num_lock":bits&2!=0,"scroll_lock":bits&1!=0}),
                            );
                        }
                        _ => {
                            ensure!(
                                surface.bounds().contains(rect),
                                "RFB rectangle outside the current desktop"
                            );
                            if encoding == 1 {
                                let sx = r.read_u16().await? as u32;
                                let sy = r.read_u16().await? as u32;
                                surface.copy(rect, sx, sy)?;
                            } else {
                                let (pixels, name) = decoder.decode(&mut r, rect, encoding).await?;
                                surface.put(rect, pixels, name)?;
                            }
                            changes.push(rect);
                        }
                    }
                }
                let frame = if scope.is_none() {
                    surface.publish()
                } else {
                    surface.publish_region(scope)
                };
                let follow_up = {
                    let mut s = state.lock().unwrap();
                    if let Some(capture) = &mut s.capture {
                        for change in &changes {
                            capture.coverage.mark(*change);
                        }
                    }
                    if let Some(frame) = frame {
                        if s.capture
                            .as_ref()
                            .is_some_and(|pending| pending.coverage.complete())
                        {
                            let pending = s.capture.take().unwrap();
                            let _ = pending.reply.send((frame.clone(), s.resizes));
                        }
                        s.frame = Some(frame);
                    }
                    if resized && s.capture.is_some() && s.desktop.area() > 0 {
                        Some(s.desktop)
                    } else {
                        None
                    }
                };
                if let Some(area) = follow_up {
                    send(w, &request(area)).await?;
                }
            }
            1 => {
                r.read_u8().await?;
                r.read_u16().await?;
                let n = r.read_u16().await?;
                bytes(&mut r, n as usize * 6).await?;
            }
            2 => {}
            3 => {
                bytes(&mut r, 3).await?;
                let len = r.read_i32().await?;
                let n = len.unsigned_abs() as usize;
                ensure!(n <= LIMIT + 65536, "clipboard message exceeds limit");
                let data = bytes(&mut r, n).await?;
                let answer = state.lock().unwrap().clipboard.incoming(len < 0, &data)?;
                if let Some(data) = answer {
                    send(w, &data).await?;
                }
            }
            150 => state.lock().unwrap().continuous = true,
            248 => {
                bytes(&mut r, 3).await?;
                let flags = r.read_u32().await?;
                let len = r.read_u8().await?;
                ensure!(len <= 64, "invalid fence payload");
                let payload = bytes(&mut r, len.into()).await?;
                state.lock().unwrap().fence = true;
                if flags & 0x8000_0000 != 0 {
                    let mut packet = vec![248, 0, 0, 0];
                    packet.extend((flags & 3).to_be_bytes());
                    packet.push(len);
                    packet.extend(payload);
                    send(w, &packet).await?;
                }
            }
            msg => bail!("unrecognized RFB server message {msg}"),
        }
        events.send_modify(|n| *n += 1);
    }
}
pub fn pointer(x: u32, y: u32, mask: u8) -> Vec<u8> {
    let mut out = vec![5, mask];
    out.extend((x as u16).to_be_bytes());
    out.extend((y as u16).to_be_bytes());
    out
}
pub fn key(code: u32, down: bool) -> [u8; 8] {
    let mut out = [4, down.into(), 0, 0, 0, 0, 0, 0];
    out[4..].copy_from_slice(&code.to_be_bytes());
    out
}
pub fn monotonic(t: Instant) -> f64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let base = *START.get_or_init(Instant::now);
    if t >= base {
        t.duration_since(base).as_secs_f64()
    } else {
        0.0
    }
}
