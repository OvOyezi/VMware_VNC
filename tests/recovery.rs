use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use vmware_vnc::{config::Config, picture::Reply, service::Service};

const FULL: [u16; 4] = [0, 0, 5, 4];
const LIMIT: Duration = Duration::from_secs(3);

async fn handshake(listener: &TcpListener) -> TcpStream {
    let (mut socket, _) = timeout(LIMIT, listener.accept()).await.unwrap().unwrap();
    socket.set_nodelay(true).unwrap();
    socket.write_all(b"RFB 003.008\n").await.unwrap();
    socket.read_exact(&mut [0; 12]).await.unwrap();
    socket.write_all(&[1, 1]).await.unwrap();
    socket.read_u8().await.unwrap();
    socket.write_u32(0).await.unwrap();
    socket.read_u8().await.unwrap();
    socket
        .write_all(&[
            0, 5, 0, 4, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0, 0, 0, 0, 1, b'd',
        ])
        .await
        .unwrap();
    socket.read_exact(&mut [0; 20]).await.unwrap();
    assert_eq!(socket.read_u8().await.unwrap(), 2);
    socket.read_u8().await.unwrap();
    let count = socket.read_u16().await.unwrap();
    socket
        .read_exact(&mut vec![0; count as usize * 4])
        .await
        .unwrap();
    socket
}

async fn request(socket: &mut TcpStream) -> [u16; 4] {
    let mut packet = [0; 10];
    timeout(LIMIT, socket.read_exact(&mut packet))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(packet[..2], [3, 0]);
    std::array::from_fn(|i| u16::from_be_bytes([packet[2 + i * 2], packet[3 + i * 2]]))
}

async fn send(socket: &mut TcpStream, rect: [u16; 4], color: Option<u8>) {
    let mut packet = vec![0, 0, 0, 1];
    for n in rect {
        packet.extend(n.to_be_bytes());
    }
    let encoding = if color.is_some() { 0i32 } else { -223 };
    packet.extend(encoding.to_be_bytes());
    if let Some(level) = color {
        for _ in 0..usize::from(rect[2]) * usize::from(rect[3]) {
            packet.extend([1, 2, level, 0]);
        }
    }
    socket.write_all(&packet).await.unwrap();
}

struct Session {
    service: Arc<Service>,
    listener: TcpListener,
    socket: TcpStream,
    id: String,
}

impl Session {
    async fn new(mode: &str) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut cfg = Config::read().unwrap();
        cfg.mode = mode.into();
        cfg.profiles = None;
        cfg.timeout = Duration::from_millis(500);
        cfg.budget = LIMIT;
        let service = Service::new(cfg);
        let client = service.clone();
        let connect = tokio::spawn(async move {
            client
                .call(
                    "vnc_connect",
                    json!({"session_id":"rec","host":"127.0.0.1","port":port}),
                    CancellationToken::new(),
                )
                .await
                .unwrap()
        });
        let mut socket = handshake(&listener).await;
        assert_eq!(request(&mut socket).await, FULL);
        send(&mut socket, FULL, Some(1)).await;
        let id = connect.await.unwrap().data["connection_id"]
            .as_str()
            .unwrap()
            .into();
        Self {
            service,
            listener,
            socket,
            id,
        }
    }

    fn call(&self, op: &str, mut args: Value) -> JoinHandle<anyhow::Result<Reply>> {
        let service = self.service.clone();
        let name = format!("vnc_{op}");
        args["session_id"] = json!("rec");
        if op != "status" {
            args["connection_id"] = json!(self.id);
        }
        tokio::spawn(async move { service.call(&name, args, CancellationToken::new()).await })
    }

    async fn status(&self) -> Value {
        self.call("status", json!({})).await.unwrap().unwrap().data
    }

    async fn observed(&self, field: &str, expected: Value) -> Value {
        timeout(LIMIT, async {
            loop {
                let status = self.status().await;
                if status[field] == expected {
                    return status;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn resized_desktop_and_return_to_original_size_invalidate_stale_visual_references() {
    let mut s = Session::new("refresh").await;
    let take = s.call("screenshot", json!({"remember":true}));
    assert_eq!(request(&mut s.socket).await, FULL);
    send(&mut s.socket, FULL, Some(3)).await;
    let first = take.await.unwrap().unwrap();
    let larger = [0, 0, 8, 7];
    send(&mut s.socket, larger, None).await;
    send(&mut s.socket, larger, Some(4)).await;
    assert_eq!(
        s.observed("width", 8.into()).await["display_state"],
        "unavailable"
    );
    send(&mut s.socket, FULL, None).await;
    send(&mut s.socket, FULL, Some(5)).await;
    assert_eq!(
        s.observed("width", 5.into()).await["display_state"],
        "unavailable"
    );
    let stale = s
        .call("inspect", json!({"frame_id":first.data["frame_id"]}))
        .await
        .unwrap();
    assert!(stale.is_err());
    let take = s.call("screenshot", json!({}));
    assert_eq!(request(&mut s.socket).await, FULL);
    send(&mut s.socket, FULL, Some(6)).await;
    assert_eq!(take.await.unwrap().unwrap().data["desktop_width"], 5);
    assert_eq!(s.status().await["display_state"], "ready");
    assert!(
        s.call(
            "inspect",
            json!({"reference_id":first.data["reference_id"]})
        )
        .await
        .unwrap()
        .is_err()
    );
}

#[tokio::test]
async fn late_response_to_timed_out_capture_is_never_returned_as_the_next_capture() {
    let mut s = Session::new("refresh").await;
    let first = s.call("screenshot", json!({}));
    assert_eq!(request(&mut s.socket).await, FULL);
    assert!(first.await.unwrap().is_err());
    let next = s.call("screenshot", json!({}));
    tokio::time::sleep(Duration::from_millis(30)).await;
    send(&mut s.socket, FULL, Some(19)).await;
    assert_eq!(request(&mut s.socket).await, FULL);
    tokio::time::sleep(Duration::from_millis(30)).await;
    send(&mut s.socket, FULL, Some(93)).await;
    let result = next.await.unwrap().unwrap();
    let image = image::load_from_memory(&result.images[0].2)
        .unwrap()
        .into_rgb8();
    assert_eq!(image.get_pixel(0, 0).0, [93, 2, 1]);
}

#[tokio::test]
async fn separate_capture_cannot_report_success_after_control_link_drops() {
    let mut s = Session::new("fresh").await;
    let take = s.call("screenshot", json!({}));
    let mut probe = handshake(&s.listener).await;
    assert_eq!(request(&mut probe).await, FULL);
    s.socket.shutdown().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    send(&mut probe, FULL, Some(31)).await;
    assert!(take.await.unwrap().is_err());
    assert_eq!(s.status().await["display_state"], "disconnected");
}

#[tokio::test]
async fn temporary_empty_desktop_recovers_only_when_every_resized_pixel_is_observed() {
    let mut s = Session::new("refresh").await;
    let take = s.call("screenshot", json!({}));
    assert_eq!(request(&mut s.socket).await, FULL);
    send(&mut s.socket, [0, 0, 0, 0], None).await;
    let size = [0, 0, 3, 2];
    send(&mut s.socket, size, None).await;
    assert_eq!(request(&mut s.socket).await, size);
    send(&mut s.socket, [0, 0, 3, 1], Some(39)).await;
    tokio::task::yield_now().await;
    assert!(!take.is_finished());
    send(&mut s.socket, [0, 1, 3, 1], Some(44)).await;
    let reply = take.await.unwrap().unwrap();
    let image = image::load_from_memory(&reply.images[0].2)
        .unwrap()
        .into_rgb8();
    assert_eq!(image.dimensions(), (3, 2));
    assert_eq!(image.get_pixel(2, 0).0, [39, 2, 1]);
    assert_eq!(image.get_pixel(2, 1).0, [44, 2, 1]);
    assert_eq!(s.status().await["display_state"], "ready");
}

#[tokio::test]
async fn completed_snapshot_survives_the_short_capture_socket_closing_after_its_reply() {
    let s = Session::new("fresh").await;
    let take = s.call("screenshot", json!({}));
    let mut probe = handshake(&s.listener).await;
    assert_eq!(request(&mut probe).await, FULL);
    send(&mut probe, FULL, Some(51)).await;
    probe.shutdown().await.unwrap();
    let captured = take.await.unwrap().unwrap();
    let image = image::load_from_memory(&captured.images[0].2)
        .unwrap()
        .into_rgb8();
    assert_eq!(image.get_pixel(0, 0).0, [51, 2, 1]);
    assert_eq!(s.status().await["display_state"], "ready");
}

#[tokio::test]
async fn fresh_probe_rejects_old_epoch_when_control_geometry_returns_to_same_size() {
    let mut s = Session::new("fresh").await;
    let take = s.call("screenshot", json!({}));
    let mut probe = handshake(&s.listener).await;
    assert_eq!(request(&mut probe).await, FULL);
    send(&mut s.socket, [0, 0, 3, 2], None).await;
    send(&mut s.socket, FULL, None).await;
    s.socket
        .write_all(&[248, 0, 0, 0, 128, 0, 0, 0, 1, 42])
        .await
        .unwrap();
    let mut fence = [0; 10];
    timeout(LIMIT, s.socket.read_exact(&mut fence))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fence, [248, 0, 0, 0, 0, 0, 0, 0, 1, 42]);
    send(&mut probe, FULL, Some(81)).await;
    assert!(take.await.unwrap().is_err());

    let retry = s.call("screenshot", json!({}));
    let mut new_probe = handshake(&s.listener).await;
    assert_eq!(request(&mut new_probe).await, FULL);
    send(&mut new_probe, FULL, Some(82)).await;
    assert_eq!(retry.await.unwrap().unwrap().data["desktop_width"], 5);
    assert_eq!(s.status().await["display_state"], "ready");
}

#[tokio::test]
async fn auto_mode_transient_slow_frame_falls_back_once_without_locking_fresh() {
    let mut s = Session::new("auto").await;
    // First capture proves refresh works -> strategy transitions from "probe" to "refresh".
    let initial = s.call("screenshot", json!({}));
    assert_eq!(request(&mut s.socket).await, FULL);
    send(&mut s.socket, FULL, Some(60)).await;
    assert_eq!(
        initial.await.unwrap().unwrap().data["capture_source"],
        "framebuffer-update"
    );
    assert_eq!(
        s.status().await["capabilities"]["refresh_strategy"],
        "refresh"
    );

    // Subsequent transient refresh timeout falls back to fresh once without permanently locking "fresh".
    let first = s.call("screenshot", json!({}));
    assert_eq!(request(&mut s.socket).await, FULL);
    let mut probe = handshake(&s.listener).await;
    assert_eq!(request(&mut probe).await, FULL);
    send(&mut probe, FULL, Some(61)).await;
    let reply = first.await.unwrap().unwrap();
    assert_eq!(reply.data["capture_source"], "fresh-connection");
    assert_eq!(
        s.status().await["capabilities"]["refresh_strategy"],
        "refresh"
    );

    // Drain the late response on the primary socket, then verify next capture still uses refresh.
    send(&mut s.socket, FULL, Some(62)).await;
    let second = s.call("screenshot", json!({}));
    assert_eq!(request(&mut s.socket).await, FULL);
    send(&mut s.socket, FULL, Some(63)).await;
    let reply2 = second.await.unwrap().unwrap();
    assert_eq!(reply2.data["capture_source"], "framebuffer-update");
    assert_eq!(
        s.status().await["capabilities"]["refresh_strategy"],
        "refresh"
    );
}

#[tokio::test]
async fn auto_probe_timeout_locks_fresh_and_allows_win_alt_led_probe() {
    let mut s = Session::new("auto").await;

    // Seed initial VMware LED state: NumLock OFF, CapsLock OFF.
    let mut led_off = vec![0u8, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
    led_off.extend(0x574d5668_i32.to_be_bytes());
    led_off.extend(0u32.to_be_bytes());
    s.socket.write_all(&led_off).await.unwrap();
    timeout(LIMIT, async {
        while s.status().await["keyboard_state"]["leds"]["num_lock"] != json!(false) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    // First screenshot in "probe" mode times out on primary socket -> falls back to fresh AND locks "fresh".
    let shot1 = s.call("screenshot", json!({}));
    assert_eq!(request(&mut s.socket).await, FULL);
    let mut fresh1 = handshake(&s.listener).await;
    assert_eq!(request(&mut fresh1).await, FULL);
    send(&mut fresh1, FULL, Some(71)).await;
    assert_eq!(
        shot1.await.unwrap().unwrap().data["capture_source"],
        "fresh-connection"
    );
    assert_eq!(
        s.status().await["capabilities"]["refresh_strategy"],
        "fresh"
    );

    // Second screenshot immediately uses fresh-connection without probing primary socket again.
    let shot2 = s.call("screenshot", json!({}));
    let mut fresh2 = handshake(&s.listener).await;
    assert_eq!(request(&mut fresh2).await, FULL);
    send(&mut fresh2, FULL, Some(72)).await;
    assert_eq!(
        shot2.await.unwrap().unwrap().data["capture_source"],
        "fresh-connection"
    );

    // Now run win-alt on the SAME session whose primary socket still holds the abandoned probe capture.
    // Await_led must still issue a 1x1 LED probe so VMware can flush NumLock=ON, then restore NumLock=OFF.
    let typed = s.call(
        "type_keys",
        json!({"text":"A","entry_mode":"win-alt","delay_ms":1}),
    );

    let mut num_lock = false;
    let mut led_probes = 0usize;
    let mut server_done = false;
    while !server_done {
        let mut msg_type = [0u8; 1];
        if timeout(
            Duration::from_millis(50),
            s.socket.read_exact(&mut msg_type),
        )
        .await
        .is_err()
        {
            if typed.is_finished() {
                server_done = true;
            }
            continue;
        }
        match msg_type[0] {
            3 => {
                let mut rest = [0u8; 9];
                s.socket.read_exact(&mut rest).await.unwrap();
                led_probes += 1;
                let mut led = vec![0u8, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
                led.extend(0x574d5668_i32.to_be_bytes());
                led.extend((if num_lock { 2u32 } else { 0u32 }).to_be_bytes());
                s.socket.write_all(&led).await.unwrap();
            }
            4 => {
                let mut rest = [0u8; 7];
                s.socket.read_exact(&mut rest).await.unwrap();
                let down = rest[0] != 0;
                let keysym = u32::from_be_bytes([rest[3], rest[4], rest[5], rest[6]]);
                if down && keysym == 0xff7f {
                    num_lock = !num_lock;
                }
            }
            other => panic!("unexpected client RFB message type {other}"),
        }
    }

    let reply = typed.await.unwrap().unwrap();
    assert_eq!(reply.data["entry_mode"], "win-alt");
    assert_eq!(reply.data["typed_characters"], 1);
    assert_eq!(reply.data["num_lock_toggled"], true);
    assert!(led_probes > 0, "expected await_led to send a 1x1 probe");
    assert!(!num_lock, "expected NumLock to be restored OFF");
}
