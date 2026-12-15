use super::*;
use tokio::io::{DuplexStream, duplex};

struct TestLink {
    peer: DuplexStream,
    state: State,
    updates: watch::Receiver<()>,
    reader: JoinHandle<()>,
    _writer: JoinHandle<()>,
}

impl TestLink {
    fn new(budget: Duration) -> Self {
        let (app, peer) = duplex(8);
        let (read, write) = tokio::io::split(Box::new(app) as Socket);
        let surface = Surface::new(1, 1).unwrap();
        let (connection, updates) = ConnectionState::new(surface.bounds());
        let state = connection.live.clone();
        let events = connection.events.clone();
        let layout =
            crate::pixel::Layout::parse(&[32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0])
                .unwrap();
        let (writer_tx, writer_rx) = mpsc::channel(MAX_PENDING_REPLIES);
        let (failed_tx, failed_rx) = watch::channel(None);
        let writer = tokio::spawn(run_writer(
            write,
            writer_rx,
            state.clone(),
            events,
            budget,
            failed_tx,
        ));
        let reader =
            tokio::spawn(connection.run(read, writer_tx, failed_rx, surface, layout, None));
        Self {
            peer,
            state,
            updates,
            reader,
            _writer: writer,
        }
    }

    async fn until(&mut self, predicate: impl Fn(&Live) -> bool) {
        timeout(Duration::from_secs(2), async {
            while !predicate(&self.state.lock()) {
                self.updates.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_pending_clipboard_write_allows_frame_updates_and_confirms_only_after_flush() {
    let mut link = TestLink::new(Duration::from_secs(3));
    let offer = {
        let mut live = link.state.lock();
        live.clipboard
            .incoming(true, &[0x1b, 0, 0, 1, 0, 0, 0, 1])
            .unwrap();
        live.clipboard
            .set("A deferred clipboard transfer")
            .unwrap()
            .2
            .unwrap()
    };
    let request = [3, 0, 0, 0, 255, 255, 255, 252, 2, 0, 0, 1];
    let frame = [
        0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 21, 22, 23, 0,
    ];
    link.peer.write_all(&request).await.unwrap();
    link.peer.write_all(&frame).await.unwrap();
    link.until(|s| s.frame.is_some()).await;
    assert_eq!(link.state.lock().clipboard.delivered_offer, None);
    assert_eq!(link.peer.read_u32().await.unwrap(), 6u32 << 24);
    let n = link.peer.read_i32().await.unwrap().unsigned_abs() as usize;
    let reply = bytes(&mut link.peer, n).await.unwrap();
    assert_eq!(&reply[..4], &[0x10, 0, 0, 1]);
    link.until(|s| s.clipboard.delivered_offer == Some(offer))
        .await;
    drop(link.peer);
    link.reader.await.unwrap();
    assert!(!link.state.lock().connected);
}

#[tokio::test]
async fn a_block_after_fence_orders_responses_and_subsequent_server_messages() {
    let mut link = TestLink::new(Duration::from_secs(3));
    let mut request = [248, 0, 0, 0, 128, 0, 0, 0, 4, 1, 2, 3, 4];
    link.peer.write_all(&request).await.unwrap();
    request[7] = 2;
    request[12] = 5;
    link.peer.write_all(&request).await.unwrap();
    link.peer.write_u8(150).await.unwrap();
    let mut response = [0; 13];
    link.peer.read_exact(&mut response).await.unwrap();
    assert_eq!(response, [248, 0, 0, 0, 0, 0, 0, 0, 4, 1, 2, 3, 4]);
    assert!(!link.state.lock().continuous);
    link.peer.read_exact(&mut response).await.unwrap();
    assert_eq!(response, [248, 0, 0, 0, 0, 0, 0, 2, 4, 1, 2, 3, 5]);
    link.until(|s| s.continuous).await;
}

#[tokio::test]
async fn a_write_deadline_closes_its_connection_and_releases_pending_observers() {
    let mut link = TestLink::new(Duration::from_millis(50));
    let (reply, capture) = oneshot::channel();
    link.state.lock().capture = Some(PendingCapture {
        coverage: Coverage::new(Rect::full(1, 1)),
        fence_token: None,
        changes: Vec::new(),
        reply,
    });
    link.peer
        .write_all(&[248, 0, 0, 0, 128, 0, 0, 0, 1, 42])
        .await
        .unwrap();
    link.until(|s| !s.connected).await;
    assert!(capture.await.is_err());
    assert_eq!(
        link.state.lock().failure.as_deref(),
        Some("RFB protocol write timed out")
    );
    link.reader.await.unwrap();
}

#[tokio::test]
async fn cancelling_the_reader_wakes_waiters_and_discards_the_disconnected_state() {
    let link = TestLink::new(Duration::from_secs(3));
    let state = link.state.clone();
    let mut events = link.updates;
    link.reader.abort();
    assert!(link.reader.await.unwrap_err().is_cancelled());
    events.changed().await.unwrap();
    let live = state.lock();
    assert!(!live.connected && live.frame.is_none() && live.capture.is_none());
}

#[tokio::test]
async fn incremental_fence_capture_reuses_unchanged_frame_and_applies_dirty_rect() {
    let (app, mut peer) = duplex(1024);
    let (read, write) = tokio::io::split(Box::new(app) as Socket);
    let surface = Surface::new(2, 1).unwrap();
    let (connection, updates) = ConnectionState::new(surface.bounds());
    let state = connection.live.clone();
    let events = connection.events.clone();
    let layout = crate::pixel::Layout::default();
    let (writer_tx, writer_rx) = mpsc::channel(MAX_PENDING_REPLIES);
    let (failed_tx, failed_rx) = watch::channel(None);
    let writer_task = tokio::spawn(run_writer(
        write,
        writer_rx,
        state.clone(),
        events,
        Duration::from_secs(3),
        failed_tx,
    ));
    let reader = tokio::spawn(connection.run(
        BufReader::with_capacity(1024, read),
        writer_tx.clone(),
        failed_rx,
        surface,
        layout,
        None,
    ));
    let link = Link {
        name: "fence".into(),
        state: state.clone(),
        writer: Some(writer_tx),
        updates,
        reader: Some(reader),
        writer_task: Some(writer_task),
        bytes: Arc::new(AtomicU64::new(0)),
    };

    peer.write_all(&[248, 0, 0, 0, 128, 0, 0, 0, 1, 7])
        .await
        .unwrap();
    let mut fence_ack = [0u8; 10];
    peer.read_exact(&mut fence_ack).await.unwrap();
    assert_eq!(fence_ack, [248, 0, 0, 0, 0, 0, 0, 0, 1, 7]);

    let first_task = tokio::spawn({
        let fut_state = state.clone();
        async move {
            while !fut_state.lock().fence {
                tokio::task::yield_now().await;
            }
        }
    });
    first_task.await.unwrap();

    let server = async {
        let mut req = [0u8; 10];
        peer.read_exact(&mut req).await.unwrap();
        assert_eq!(req[..2], [3, 0]);
        peer.write_all(&[
            0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 1, 0, 0, 0, 0, 10, 20, 30, 0, 40, 50, 60, 0,
        ])
        .await
        .unwrap();

        let mut inc_fence = [0u8; 27];
        peer.read_exact(&mut inc_fence).await.unwrap();
        assert_eq!(inc_fence[..2], [3, 1]);
        assert_eq!(inc_fence[10], 248);
        assert_eq!(&inc_fence[14..19], &[0x80, 0, 0, 1, 8]);
        let mut reply = [0u8; 17];
        reply[0] = 248;
        reply[8] = 8;
        reply[9..17].copy_from_slice(&inc_fence[19..27]);
        peer.write_all(&reply).await.unwrap();

        peer.read_exact(&mut inc_fence).await.unwrap();
        assert_eq!(inc_fence[..2], [3, 1]);
        peer.write_all(&[
            0, 0, 0, 1, 0, 1, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 99, 88, 77, 0,
        ])
        .await
        .unwrap();
        reply[9..17].copy_from_slice(&inc_fence[19..27]);
        peer.write_all(&reply).await.unwrap();
    };

    let client = async {
        let (f1, _) = link.capture(None, Duration::from_secs(2)).await.unwrap();
        assert_eq!(f1.image.get_pixel(0, 0).0, [30, 20, 10]);
        assert_eq!(f1.image.get_pixel(1, 0).0, [60, 50, 40]);

        let (f2, _) = link.capture(None, Duration::from_secs(2)).await.unwrap();
        assert!(Arc::ptr_eq(&f2.image, &f1.image));
        assert!(f2.updated.is_empty());

        let (f3, _) = link.capture(None, Duration::from_secs(2)).await.unwrap();
        assert_eq!(f3.image.get_pixel(0, 0).0, [30, 20, 10]);
        assert_eq!(f3.image.get_pixel(1, 0).0, [77, 88, 99]);
        assert_eq!(f3.updated, vec![Rect::new(1, 0, 1, 1)]);
    };

    tokio::join!(server, client);
}
