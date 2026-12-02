use super::*;
use tokio::io::{DuplexStream, duplex};

struct TestLink {
    peer: DuplexStream,
    state: State,
    updates: watch::Receiver<()>,
    reader: JoinHandle<()>,
}
impl TestLink {
    fn new(budget: Duration) -> Self {
        let (app, peer) = duplex(8);
        let (read, write) = tokio::io::split(Box::new(app) as Socket);
        let surface = Surface::new(1, 1).unwrap();
        let (connection, updates) = ConnectionState::new(surface.bounds());
        let state = connection.live.clone();
        let layout =
            crate::pixel::Layout::parse(&[32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0])
                .unwrap();
        let reader = tokio::spawn(connection.run(
            read,
            Arc::new(AsyncMutex::new(write)),
            surface,
            layout,
            None,
            budget,
        ));
        Self {
            peer,
            state,
            updates,
            reader,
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
