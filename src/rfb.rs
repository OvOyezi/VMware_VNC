use crate::{
    auth::VncAuth,
    clipboard::{Clipboard, LIMIT},
    codec::{Decoder, bytes},
    config::{Config, Endpoint},
    frame::{Coverage, Frame, Rect, Surface, push_dirty},
    transport::{self, Socket},
};
use anyhow::{Context, Result, bail, ensure};
use des::{
    Des,
    cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray},
};
use parking_lot::Mutex;
use serde::Serialize;
use std::{
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context as Task, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf, WriteHalf},
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
    time::timeout,
};

pub type State = Arc<Mutex<Live>>;
const LED_VM: i32 = 0x574d5668;
const EXT_CLIP: i32 = 0xc0a1e5ceu32 as i32;
const MAX_PENDING_REPLIES: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Leds {
    pub source: &'static str,
    pub caps_lock: Option<bool>,
    pub num_lock: Option<bool>,
    pub scroll_lock: Option<bool>,
}

impl Leds {
    pub fn field(&self, name: &str) -> Option<bool> {
        match name {
            "caps_lock" => self.caps_lock,
            "num_lock" => self.num_lock,
            "scroll_lock" => self.scroll_lock,
            _ => None,
        }
    }

    pub fn clear_field(&mut self, name: &str) {
        match name {
            "caps_lock" => self.caps_lock = None,
            "num_lock" => self.num_lock = None,
            "scroll_lock" => self.scroll_lock = None,
            _ => {}
        }
    }
}

struct PendingCapture {
    coverage: Coverage,
    fence_token: Option<[u8; 8]>,
    changes: Vec<Rect>,
    reply: oneshot::Sender<Result<(Frame, u64)>>,
}

pub struct Live {
    pub desktop: Rect,
    pub frame: Option<Frame>,
    pub leds: Option<Leds>,
    pub clipboard: Clipboard,
    pub fence: bool,
    pub continuous: bool,
    pub failure: Option<String>,
    pub connected: bool,
    capture: Option<PendingCapture>,
    fence_seq: u64,
    pub resizes: u64,
}

struct WriteOp {
    data: Vec<u8>,
    offer: Option<u64>,
    ack: Option<oneshot::Sender<Result<()>>>,
}

struct ProtocolReply {
    data: Vec<u8>,
    offer: Option<u64>,
    block_after: bool,
}

impl ProtocolReply {
    fn packet(data: Vec<u8>) -> Self {
        Self {
            data,
            offer: None,
            block_after: false,
        }
    }
}

struct ConnectionState {
    live: State,
    events: watch::Sender<()>,
    failure: Option<String>,
}

impl ConnectionState {
    fn new(desktop: Rect) -> (Self, watch::Receiver<()>) {
        let live = Arc::new(Mutex::new(Live {
            desktop,
            frame: None,
            leds: None,
            clipboard: Clipboard::default(),
            fence: false,
            continuous: false,
            failure: None,
            connected: true,
            capture: None,
            fence_seq: 0,
            resizes: 0,
        }));
        let (events, updates) = watch::channel(());
        (
            Self {
                live,
                events,
                failure: None,
            },
            updates,
        )
    }

    async fn run<R: AsyncRead + Unpin>(
        mut self,
        read: R,
        writer: mpsc::Sender<WriteOp>,
        write_failed: watch::Receiver<Option<String>>,
        surface: Surface,
        layout: crate::pixel::Layout,
        scope: Option<Rect>,
    ) {
        let result = receive(read, &writer, write_failed, &self, surface, layout, scope).await;
        self.failure = result.err().map(|e| e.to_string());
        drop(self);
    }
}

impl Drop for ConnectionState {
    fn drop(&mut self) {
        let mut live = self.live.lock();
        live.connected = false;
        live.frame = None;
        live.leds = None;
        live.clipboard = Clipboard::default();
        live.failure = self.failure.take();
        live.capture = None;
        drop(live);
        self.events.send_replace(());
    }
}

async fn run_writer(
    mut tx: WriteHalf<Socket>,
    mut rx: mpsc::Receiver<WriteOp>,
    live: State,
    events: watch::Sender<()>,
    budget: Duration,
    failed: watch::Sender<Option<String>>,
) {
    while let Some(op) = rx.recv().await {
        let result = timeout(budget, async {
            tx.write_all(&op.data).await?;
            tx.flush().await
        })
        .await;
        match result {
            Ok(Ok(())) => {
                if let Some(id) = op.offer {
                    live.lock().clipboard.delivered_offer = Some(id);
                    events.send_replace(());
                }
                if let Some(ack) = op.ack {
                    let _ = ack.send(Ok(()));
                }
            }
            Ok(Err(err)) => {
                let msg = err.to_string();
                if let Some(ack) = op.ack {
                    let _ = ack.send(Err(anyhow::anyhow!(msg.clone())));
                }
                let _ = failed.send(Some(msg));
                break;
            }
            Err(_) => {
                let msg = "RFB protocol write timed out".to_owned();
                if let Some(ack) = op.ack {
                    let _ = ack.send(Err(anyhow::anyhow!(msg.clone())));
                }
                let _ = failed.send(Some(msg));
                break;
            }
        }
    }
    let _ = timeout(budget.min(Duration::from_secs(1)), tx.shutdown()).await;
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
        let count = buf.filled().len() - prev;
        if count != 0 {
            self.bytes.fetch_add(count as u64, Ordering::Relaxed);
        }
        res
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for Counted<W> {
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

pub struct Link {
    pub name: String,
    pub state: State,
    writer: Option<mpsc::Sender<WriteOp>>,
    updates: watch::Receiver<()>,
    reader: Option<JoinHandle<()>>,
    writer_task: Option<JoinHandle<()>>,
    pub bytes: Arc<AtomicU64>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.writer.take();
        if let Some(reader) = &self.reader {
            reader.abort();
        }
        if let Some(writer) = &self.writer_task {
            writer.abort();
        }
    }
}

async fn handshake(
    socket: &mut Socket,
    password: &VncAuth,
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
    socket.flush().await?;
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
        socket.flush().await?;
        u32::from(choice)
    };
    match auth {
        1 => {}
        2 => {
            let cipher = Des::new_from_slice(password.key()?)?;
            let mut challenge = [0u8; 16];
            socket.read_exact(&mut challenge).await?;
            for block in challenge.chunks_exact_mut(8) {
                cipher.encrypt_block(GenericArray::from_mut_slice(block));
            }
            socket.write_all(&challenge).await?;
            socket.flush().await?;
        }
        _ => bail!("unsupported RFB authentication"),
    }
    if auth == 2 || version == 8 {
        ensure!(socket.read_u32().await? == 0, "VNC authentication failed");
    }
    socket.write_u8(1).await?;
    socket.flush().await?;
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
        "zrle" => vec![16, 1, 0],
        "tight" => vec![7, 1, 0],
        "hextile" => vec![5, 1, 0],
        _ => vec![0],
    };
    formats.extend([-223, -224, -239, -232, EXT_CLIP, -312, LED_VM, -261]);
    setup.extend([2, 0]);
    setup.extend((formats.len() as u16).to_be_bytes());
    for f in formats {
        setup.extend(f.to_be_bytes());
    }
    socket.write_all(&setup).await?;
    socket.flush().await?;
    Ok((name, Rect::full(width.into(), height.into()), layout))
}

fn request_packet(area: Rect, incremental: bool) -> [u8; 10] {
    let mut packet = [3, u8::from(incremental), 0, 0, 0, 0, 0, 0, 0, 0];
    packet[2..4].copy_from_slice(&(area.x as u16).to_be_bytes());
    packet[4..6].copy_from_slice(&(area.y as u16).to_be_bytes());
    packet[6..8].copy_from_slice(&(area.width as u16).to_be_bytes());
    packet[8..10].copy_from_slice(&(area.height as u16).to_be_bytes());
    packet
}

fn request(area: Rect) -> Vec<u8> {
    request_packet(area, false).to_vec()
}

fn incremental_fence_request(area: Rect, token: &[u8; 8]) -> [u8; 27] {
    let mut packet = [0u8; 27];
    packet[..10].copy_from_slice(&request_packet(area, true));
    packet[10] = 248;
    // Request (bit 31) | BlockBefore (bit 0)
    packet[14..18].copy_from_slice(&(0x8000_0001u32).to_be_bytes());
    packet[18] = 8;
    packet[19..27].copy_from_slice(token);
    packet
}

impl Link {
    pub async fn open(
        endpoint: &Endpoint,
        password: &VncAuth,
        cfg: &Config,
        fetch_initial_frame: bool,
    ) -> Result<Self> {
        Ok(
            Self::initialize(endpoint, password, cfg, None, fetch_initial_frame, false)
                .await?
                .0,
        )
    }

    pub async fn snapshot(
        endpoint: &Endpoint,
        password: &VncAuth,
        cfg: &Config,
        region: Option<Rect>,
    ) -> Result<(Frame, u64)> {
        let (mut link, frame) =
            Self::initialize(endpoint, password, cfg, region, true, true).await?;
        let received = link.bytes.load(Ordering::Relaxed);
        link.close().await;
        Ok((
            frame.context("short capture connection returned no complete frame")?,
            received,
        ))
    }

    async fn initialize(
        endpoint: &Endpoint,
        password: &VncAuth,
        cfg: &Config,
        scope: Option<Rect>,
        fetch_initial_frame: bool,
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
        let (connection, updates) = ConnectionState::new(desktop);
        let state = connection.live.clone();
        let events = connection.events.clone();
        let (rx, tx) = tokio::io::split(socket);
        let (writer_tx, writer_rx) = mpsc::channel(MAX_PENDING_REPLIES);
        let (failed_tx, failed_rx) = watch::channel(None);
        let writer_task = tokio::spawn(run_writer(
            tx,
            writer_rx,
            state.clone(),
            events,
            cfg.timeout,
            failed_tx,
        ));
        let reader = tokio::spawn(connection.run(
            BufReader::with_capacity(128 * 1024, rx),
            writer_tx.clone(),
            failed_rx,
            surface,
            layout,
            scope,
        ));
        let link = Self {
            name,
            state,
            writer: Some(writer_tx),
            updates,
            reader: Some(reader),
            writer_task: Some(writer_task),
            bytes: count,
        };
        let frame = if fetch_initial_frame {
            if desktop.area() > 0 || require_frame {
                match link.capture(scope, cfg.timeout).await {
                    Ok((frame, _)) => Some(frame),
                    Err(e) if require_frame || !link.state.lock().connected => return Err(e),
                    Err(_) => None,
                }
            } else {
                link.send(&request(Rect::full(1, 1))).await?;
                None
            }
        } else {
            None
        };
        Ok((link, frame))
    }

    pub async fn send(&self, data: &[u8]) -> Result<()> {
        let writer = self.writer.as_ref().context("RFB stream closed")?;
        let (ack_tx, ack_rx) = oneshot::channel();
        writer
            .send(WriteOp {
                data: data.to_vec(),
                offer: None,
                ack: Some(ack_tx),
            })
            .await
            .map_err(|_| anyhow::anyhow!("RFB stream closed"))?;
        ack_rx
            .await
            .map_err(|_| anyhow::anyhow!("RFB stream closed"))?
    }

    pub async fn close(&mut self) {
        if let Some(reader) = self.reader.take() {
            reader.abort();
            let _ = reader.await;
        }
        self.writer.take();
        if let Some(writer_task) = self.writer_task.take() {
            let _ = writer_task.await;
        }
    }

    pub async fn capture(&self, region: Option<Rect>, duration: Duration) -> Result<(Frame, u64)> {
        let mut events = self.updates.clone();
        events.borrow_and_update();
        timeout(duration, async {
            // RFB replies carry no request ID. Drain a timed-out request before issuing another.
            let (mut reply, area, fence_token) = loop {
                {
                    let mut s = self.state.lock();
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
                        let use_fence = s.fence && s.frame.is_some() && area.area() > 0;
                        let token = if use_fence {
                            s.fence_seq = s.fence_seq.wrapping_add(1);
                            Some(s.fence_seq.to_be_bytes())
                        } else {
                            None
                        };
                        let (sender, receiver) = oneshot::channel();
                        s.capture = Some(PendingCapture {
                            coverage: Coverage::new(area),
                            fence_token: token,
                            changes: Vec::new(),
                            reply: sender,
                        });
                        break (
                            receiver,
                            if area.area() == 0 {
                                Rect::full(1, 1)
                            } else {
                                area
                            },
                            token,
                        );
                    }
                }
                events.changed().await.context("RFB stream closed")?;
            };
            if let Some(token) = fence_token {
                self.send(&incremental_fence_request(area, &token)).await?;
            } else {
                self.send(&request_packet(area, false)).await?;
            }
            loop {
                tokio::select! {
                    biased;
                    result = &mut reply => match result {
                        Ok(outcome) => return outcome,
                        Err(_) => {
                            let live = self.state.lock();
                            bail!("{}", live.failure.as_deref().unwrap_or("RFB stream closed"));
                        }
                    },
                    update = events.changed() => {
                        update.context("RFB stream closed")?;
                        let live = self.state.lock();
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
        let (data, encoding, deferred) = self.state.lock().clipboard.set(text)?;
        self.send(&data).await?;
        Ok((encoding, deferred))
    }

    pub async fn await_clipboard(&self, epoch: u64, duration: Duration) -> Result<bool> {
        let mut rx = self.updates.clone();
        rx.borrow_and_update();
        timeout(duration, async {
            loop {
                {
                    let s = self.state.lock();
                    ensure!(s.connected, "connection closed during clipboard delivery");
                    if s.clipboard.delivered_offer == Some(epoch) {
                        return Ok::<_, anyhow::Error>(true);
                    }
                }
                rx.changed().await?;
            }
        })
        .await
        .unwrap_or(Ok(false))
    }

    pub async fn await_led(&self, field: &str, expected: bool, duration: Duration) -> Result<bool> {
        let mut rx = self.updates.clone();
        rx.borrow_and_update();
        timeout(duration, async {
            // VMware VNC only flushes LED pseudo-rectangles in response to a FramebufferUpdateRequest.
            let mut probe = tokio::time::interval(Duration::from_millis(40));
            probe.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let can_probe = {
                    let s = self.state.lock();
                    ensure!(s.connected, "connection closed while waiting for LED state");
                    if s.leds.as_ref().and_then(|v| v.field(field)) == Some(expected) {
                        return Ok::<_, anyhow::Error>(true);
                    }
                    s.capture.as_ref().is_none_or(|c| c.reply.is_closed())
                };
                tokio::select! {
                    biased;
                    changed = rx.changed() => {
                        changed?;
                    }
                    _ = probe.tick(), if can_probe => {
                        self.send(&request_packet(Rect::full(1, 1), true)).await?;
                    }
                }
            }
        })
        .await
        .unwrap_or(Ok(false))
    }
}

#[cfg(test)]
#[path = "rfb_tests.rs"]
mod tests;

async fn receive<R: AsyncRead + Unpin>(
    mut r: R,
    writer: &mpsc::Sender<WriteOp>,
    mut write_failed: watch::Receiver<Option<String>>,
    connection: &ConnectionState,
    mut surface: Surface,
    layout: crate::pixel::Layout,
    scope: Option<Rect>,
) -> Result<()> {
    let mut decoder = Decoder::new(layout);
    loop {
        if let Some(err) = write_failed.borrow().clone() {
            bail!("{err}");
        }
        let reply = tokio::select! {
            biased;
            changed = write_failed.changed() => {
                if let Some(err) = write_failed.borrow().clone() {
                    bail!("{err}");
                }
                changed.context("RFB writer stopped")?;
                continue;
            }
            msg = read_message(&mut r, &connection.live, &mut surface, &mut decoder, layout, scope) => msg?,
        };
        if let Some(reply) = reply {
            let (ack_tx, ack_rx) = if reply.block_after {
                let (tx, rx) = oneshot::channel();
                (Some(tx), Some(rx))
            } else {
                (None, None)
            };
            let op = WriteOp {
                data: reply.data,
                offer: reply.offer,
                ack: ack_tx,
            };
            tokio::select! {
                biased;
                _ = write_failed.changed() => {
                    if let Some(err) = write_failed.borrow().clone() {
                        bail!("{err}");
                    }
                }
                sent = writer.send(op) => {
                    sent.map_err(|_| anyhow::anyhow!("RFB writer closed"))?;
                }
            }
            if let Some(ack_rx) = ack_rx {
                ack_rx
                    .await
                    .map_err(|_| anyhow::anyhow!("RFB writer closed"))??;
            }
        }
        connection.events.send_replace(());
    }
}

async fn read_message<R: AsyncRead + Unpin>(
    r: &mut R,
    state: &State,
    surface: &mut Surface,
    decoder: &mut Decoder,
    layout: crate::pixel::Layout,
    scope: Option<Rect>,
) -> Result<Option<ProtocolReply>> {
    match r.read_u8().await? {
        0 => {
            let mut head = [0u8; 3];
            r.read_exact(&mut head).await?;
            let count = u16::from_be_bytes([head[1], head[2]]);
            let mut changes = Vec::new();
            let mut resized = false;
            for _ in 0..count {
                let mut hdr = [0u8; 12];
                r.read_exact(&mut hdr).await?;
                let x = u16::from_be_bytes([hdr[0], hdr[1]]) as u32;
                let y = u16::from_be_bytes([hdr[2], hdr[3]]) as u32;
                let width = u16::from_be_bytes([hdr[4], hdr[5]]) as u32;
                let height = u16::from_be_bytes([hdr[6], hdr[7]]) as u32;
                let encoding = i32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
                let rect = Rect::new(x, y, width, height);
                match encoding {
                    -224 => break,
                    -232 => {}
                    -239 => {
                        bytes(
                            r,
                            rect.area() * layout.stride
                                + width.div_ceil(8) as usize * height as usize,
                        )
                        .await?;
                    }
                    -223 => {
                        *surface = Surface::new(width, height)?;
                        changes.clear();
                        resized = true;
                        let mut s = state.lock();
                        s.desktop = surface.bounds();
                        s.resizes += 1;
                        s.frame = None;
                        if let Some(capture) = &mut s.capture {
                            capture.coverage = Coverage::new(surface.bounds());
                            capture.fence_token = None;
                            capture.changes.clear();
                        }
                    }
                    LED_VM | -261 => {
                        let bits = if encoding == LED_VM {
                            r.read_u32().await?
                        } else {
                            r.read_u8().await? as u32
                        };
                        state.lock().leds = Some(Leds {
                            source: if encoding == LED_VM { "vmware" } else { "qemu" },
                            caps_lock: Some(bits & 4 != 0),
                            num_lock: Some(bits & 2 != 0),
                            scroll_lock: Some(bits & 1 != 0),
                        });
                    }
                    _ => {
                        ensure!(
                            surface.bounds().contains(rect),
                            "RFB rectangle outside the current desktop"
                        );
                        if encoding == 1 {
                            let mut src = [0u8; 4];
                            r.read_exact(&mut src).await?;
                            let sx = u16::from_be_bytes([src[0], src[1]]) as u32;
                            let sy = u16::from_be_bytes([src[2], src[3]]) as u32;
                            surface.copy(rect, sx, sy)?;
                        } else {
                            decoder
                                .decode_to_surface(r, rect, encoding, surface)
                                .await?;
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
                let mut s = state.lock();
                let desktop = s.desktop;
                if let Some(capture) = &mut s.capture {
                    for change in &changes {
                        capture.coverage.mark(*change);
                        if capture.fence_token.is_some() {
                            push_dirty(&mut capture.changes, *change, desktop);
                        }
                    }
                }
                if let Some(frame) = frame {
                    if s.capture.as_ref().is_some_and(|pending| {
                        pending.fence_token.is_none() && pending.coverage.complete()
                    }) {
                        let pending = s.capture.take().unwrap();
                        let _ = pending.reply.send(Ok((frame.clone(), s.resizes)));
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
                return Ok(Some(ProtocolReply::packet(request(area))));
            }
        }
        1 => {
            let mut head = [0u8; 5];
            r.read_exact(&mut head).await?;
            let n = u16::from_be_bytes([head[3], head[4]]);
            bytes(r, n as usize * 6).await?;
        }
        2 => {}
        3 => {
            let mut head = [0u8; 7];
            r.read_exact(&mut head).await?;
            let len = i32::from_be_bytes([head[3], head[4], head[5], head[6]]);
            let n = len.unsigned_abs() as usize;
            ensure!(n <= LIMIT + 65536, "clipboard message exceeds limit");
            let data = bytes(r, n).await?;
            let answer = state.lock().clipboard.incoming(len < 0, &data)?;
            if let Some((data, offer)) = answer {
                return Ok(Some(ProtocolReply {
                    data,
                    offer,
                    block_after: false,
                }));
            }
        }
        150 => state.lock().continuous = true,
        248 => {
            let mut head = [0u8; 8];
            r.read_exact(&mut head).await?;
            let flags = u32::from_be_bytes([head[3], head[4], head[5], head[6]]);
            let len = head[7];
            ensure!(len <= 64, "invalid fence payload");
            let payload = bytes(r, len.into()).await?;
            let mut s = state.lock();
            s.fence = true;
            if flags & 0x8000_0000 != 0 {
                drop(s);
                let mut packet = vec![248, 0, 0, 0];
                packet.extend((flags & 3).to_be_bytes());
                packet.push(len);
                packet.extend(payload);
                return Ok(Some(ProtocolReply {
                    data: packet,
                    offer: None,
                    block_after: flags & 2 != 0,
                }));
            } else if let Ok(token) = <[u8; 8]>::try_from(payload.as_slice())
                && s.capture.as_ref().and_then(|pending| pending.fence_token) == Some(token)
            {
                let pending = s.capture.take().unwrap();
                match surface.snapshot(pending.changes, scope) {
                    Some(frame) => {
                        let _ = pending.reply.send(Ok((frame.clone(), s.resizes)));
                        s.frame = Some(frame);
                    }
                    None => {
                        let _ = pending
                            .reply
                            .send(Err(anyhow::anyhow!("framebuffer is incomplete at fence")));
                    }
                }
            }
        }
        msg => bail!("unrecognized RFB server message {msg}"),
    }
    Ok(None)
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
