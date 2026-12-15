use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;
use vmware_vnc::{config::Config, service::Service};

struct Peer {
    port: u16,
    tile_blue: Arc<AtomicU8>,
    events: Arc<Mutex<Vec<Vec<u8>>>>,
    requests: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Peer {
    async fn new() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let events = Arc::new(Mutex::new(Vec::new()));
        let requests = Arc::new(AtomicUsize::new(0));
        let tile_blue = Arc::new(AtomicU8::new(97));
        let tile = tile_blue.clone();
        let e = events.clone();
        let count = requests.clone();
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let e = e.clone();
                let count = count.clone();
                let tile = tile.clone();
                tokio::spawn(async move {
                    let _ = serve(socket, e, count, tile).await;
                });
            }
        });
        Self {
            port,
            tile_blue,
            events,
            requests,
            task,
        }
    }
}

async fn serve(
    mut s: TcpStream,
    events: Arc<Mutex<Vec<Vec<u8>>>>,
    requests: Arc<AtomicUsize>,
    tile_blue: Arc<AtomicU8>,
) -> std::io::Result<()> {
    s.write_all(b"RFB 003.008\n").await?;
    let mut version = [0; 12];
    s.read_exact(&mut version).await?;
    s.write_all(&[1, 1]).await?;
    s.read_u8().await?;
    s.write_u32(0).await?;
    s.read_u8().await?;
    let mut init = vec![
        0, 5, 0, 4, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0,
    ];
    init.extend([0, 0, 0, 4, b't', b'e', b's', b't']);
    s.write_all(&init).await?;
    loop {
        let msg = s.read_u8().await?;
        match msg {
            0 => {
                s.read_exact(&mut [0; 19]).await?;
            }
            2 => {
                s.read_u8().await?;
                let n = s.read_u16().await?;
                s.read_exact(&mut vec![0; n as usize * 4]).await?;
            }
            3 => {
                s.read_u8().await?;
                let mut coords = [0; 4];
                for item in &mut coords {
                    *item = s.read_u16().await?;
                }
                let [x, y, w, h] = coords;
                requests.fetch_add(1, Ordering::SeqCst);
                let mut packet = vec![0, 0, 0, 1];
                for n in coords {
                    packet.extend(n.to_be_bytes());
                }
                packet.extend([0; 4]);
                for row in y..y + h {
                    for col in x..x + w {
                        let blue = if (col, row) == (2, 1) {
                            tile_blue.load(Ordering::SeqCst)
                        } else {
                            97
                        };
                        packet.extend([blue, row as u8, col as u8, 0]);
                    }
                }
                s.write_all(&packet).await?;
            }
            4 | 5 => {
                let n = if msg == 4 { 7 } else { 5 };
                let mut data = vec![0; n];
                s.read_exact(&mut data).await?;
                data.insert(0, msg);
                events.lock().unwrap().push(data);
            }
            6 => {
                s.read_exact(&mut [0; 3]).await?;
                let n = s.read_i32().await?.unsigned_abs();
                s.read_exact(&mut vec![0; n as usize]).await?;
            }
            _ => panic!("unexpected client message {msg}"),
        }
    }
}

fn engine() -> Arc<Service> {
    let mut c = Config::read().unwrap();
    c.timeout = Duration::from_secs(2);
    c.mode = "refresh".into();
    c.profiles = None;
    c.sessions = 4;
    Service::new(c)
}

async fn call(s: &Service, op: &str, a: Value) -> anyhow::Result<vmware_vnc::picture::Reply> {
    s.call(&format!("vnc_{op}"), a, CancellationToken::new())
        .await
}

async fn connect(s: &Service, p: &Peer, name: &str) -> String {
    call(
        s,
        "connect",
        json!({"host":"127.0.0.1","port":p.port,"session_id":name}),
    )
    .await
    .unwrap()
    .data["connection_id"]
        .as_str()
        .unwrap()
        .into()
}

fn ids(s: &str, id: &str, mut v: Value) -> Value {
    v["session_id"] = s.into();
    v["connection_id"] = id.into();
    v
}

#[tokio::test]
async fn four_desktops_and_a_reconnect_keep_input_isolated() {
    let service = engine();
    let mut peers = vec![];
    let mut names = vec![];
    for n in 0..4 {
        let p = Peer::new().await;
        let name = format!("desk{n}");
        let id = connect(&service, &p, &name).await;
        peers.push(p);
        names.push((name, id));
    }
    assert!(
        call(
            &service,
            "connect",
            json!({"host":"127.0.0.1","port":peers[0].port,"session_id":"extra"})
        )
        .await
        .is_err()
    );
    for (n, (name, id)) in names.iter().enumerate() {
        call(&service, "move", ids(name, id, json!({"x":n,"y":1})))
            .await
            .unwrap();
    }
    let fresh = connect(&service, &peers[0], &names[0].0).await;
    assert_ne!(fresh, names[0].1);
    assert!(
        call(
            &service,
            "click",
            ids(&names[0].0, &names[0].1, json!({"x":1,"y":1}))
        )
        .await
        .is_err()
    );
    tokio::time::sleep(Duration::from_millis(40)).await;
    for (n, p) in peers.iter().enumerate() {
        assert_eq!(
            *p.events.lock().unwrap(),
            vec![vec![5, 0, 0, n as u8, 0, 1]]
        );
    }
    assert_eq!(
        call(&service, "sessions", json!({})).await.unwrap().data["session_count"],
        4
    );
    service.shutdown().await;
}

#[test]
fn mcp_images_use_standard_padded_base64() {
    for (bytes, expected) in [
        (vec![0xfb], "+w=="),
        (vec![0xfb, 0xff], "+/8="),
        (vec![0xfb, 0xff, 0x00], "+/8A"),
    ] {
        let reply = vmware_vnc::picture::Reply {
            data: json!({}),
            images: vec![(String::new(), json!({"format":"png"}), bytes)],
        };
        let blocks = reply.content_blocks();
        match &blocks[1] {
            rmcp::model::ContentBlock::Image(img) => {
                assert_eq!(img.mime_type, "image/png");
                assert_eq!(img.data, expected);
            }
            other => panic!("expected image block, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn guarded_click_skips_changed_targets_and_clicks_matching_targets() {
    let s = engine();
    let peer = Peer::new().await;
    let id = connect(&s, &peer, "editor").await;
    let args = |a| ids("editor", &id, a);
    let region = json!({"x":1,"y":1,"width":3,"height":2});
    let saved = call(
        &s,
        "screenshot",
        args(json!({"remember":true,"region":region})),
    )
    .await
    .unwrap();
    let key = &saved.data["reference_id"];
    let target = json!({"x":2,"y":1,"reference_id":key});
    peer.tile_blue.store(96, Ordering::SeqCst);
    let declined = call(&s, "click_if_matches", args(target.clone()))
        .await
        .unwrap();
    assert_eq!(declined.data["click_sent"], false);
    assert_eq!(declined.data["pointer_positioned"], false);
    assert_eq!(declined.data["difference"]["changed_pixels"], 1);
    let seen = call(
        &s,
        "inspect",
        args(json!({"frame_id":declined.data["frame_id"],"points":[{"x":2,"y":1}]})),
    )
    .await
    .unwrap();
    assert_eq!(seen.data["points"][0]["rgb"], json!([2, 1, 96]));
    for invalid in [
        json!({"x":2,"y":1}),
        json!({"x":0,"y":1,"reference_id":key}),
        json!({"x":2,"y":1,"reference_id":"outdated"}),
        json!({"x":2,"y":1,"reference_id":key,"region":{"x":0,"y":0,"width":5,"height":4}}),
    ] {
        assert!(call(&s, "click_if_matches", args(invalid)).await.is_err());
    }
    assert!(call(&s, "click", args(target)).await.is_err());
    assert!(peer.events.lock().unwrap().is_empty());
    let unchanged = json!({"x":1,"y":2,"width":2,"height":1});
    let accepted = call(
        &s,
        "click_if_matches",
        args(json!({"x":1,"y":2,"region":unchanged,"reference_id":key})),
    )
    .await
    .unwrap();
    assert_eq!(accepted.data["click_sent"], true);
    assert!(accepted.data.get("application_verified").is_none());
    tokio::time::timeout(Duration::from_secs(1), async {
        while peer.events.lock().unwrap().len() < 3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        *peer.events.lock().unwrap(),
        vec![
            vec![5, 0, 0, 1, 0, 2],
            vec![5, 1, 0, 1, 0, 2],
            vec![5, 0, 0, 1, 0, 2]
        ]
    );
    s.shutdown().await;
}

#[tokio::test]
async fn cli_guard_reads_a_cropped_png_and_reports_a_mismatch_without_clicking() {
    let peer = Peer::new().await;
    let dir = tempfile::tempdir().unwrap();
    let reference = dir.path().join("button.png");
    let port = peer.port.to_string();
    for (command, expected) in [
        ("screenshot", 0),
        ("click-if-matches", 3),
        ("click-if-matches", 0),
    ] {
        let mut process = tokio::process::Command::new(env!("CARGO_BIN_EXE_vmware-vnc"));
        process.arg(command);
        if command == "screenshot" {
            process.arg("--output");
        } else {
            peer.tile_blue
                .store(if expected == 3 { 96 } else { 97 }, Ordering::SeqCst);
            process.args(["2", "1", "--reference-file"]);
        }
        let out = process
            .arg(&reference)
            .args([
                "--region",
                "1",
                "1",
                "3",
                "2",
                "--host",
                "127.0.0.1",
                "--port",
                &port,
            ])
            .env("VNC_PROFILES_FILE", "")
            .output()
            .await
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(expected),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        if command != "screenshot" {
            let data: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(data["click_sent"], expected == 0);
        }
        if expected == 3 {
            assert!(peer.events.lock().unwrap().is_empty());
        }
    }
    assert_eq!(peer.events.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn click_if_matches_optional_verify_after_move_detects_post_hover_changes() {
    let s = engine();
    let peer = Peer::new().await;
    let id = connect(&s, &peer, "hover").await;
    let reference = call(
        &s,
        "screenshot",
        ids("hover", &id, json!({"remember":true})),
    )
    .await
    .unwrap();
    let worker = s.clone();
    let args = ids(
        "hover",
        &id,
        json!({
            "x": 2,
            "y": 1,
            "reference_id": reference.data["reference_id"],
            "verify_after_move": true
        }),
    );
    let action = tokio::spawn(async move { call(&worker, "click_if_matches", args).await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while peer.events.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    peer.tile_blue.store(15, Ordering::SeqCst);
    let reply = action.await.unwrap().unwrap();
    assert_eq!(reply.data["pointer_positioned"], true);
    assert_eq!(reply.data["click_sent"], false);
    assert_eq!(reply.data["difference"]["changed_pixels"], 1);
    assert_eq!(*peer.events.lock().unwrap(), vec![vec![5, 0, 0, 2, 0, 1]]);
    s.shutdown().await;
}

#[tokio::test]
async fn exact_pixels_and_references_are_scoped_to_the_capture() {
    let engine = engine();
    let p = Peer::new().await;
    let id = connect(&engine, &p, "a").await;
    let target = |value| ids("a", &id, value);
    let snap = call(&engine, "screenshot", target(json!({"remember":true})))
        .await
        .unwrap();
    assert_eq!(
        image::load_from_memory(&snap.images[0].2)
            .unwrap()
            .into_rgb8()
            .get_pixel(4, 3)
            .0,
        [4, 3, 97]
    );
    let before = p.requests.load(Ordering::SeqCst);
    let region = json!({"x":1,"y":1,"width":3,"height":2});
    let inspection = call(
        &engine,
        "inspect",
        target(json!({
            "frame_id": snap.data["frame_id"],
            "region": region,
            "reference_id": snap.data["reference_id"],
            "points": [{"x":2,"y":1}]
        })),
    )
    .await
    .unwrap();
    assert_eq!(inspection.data["points"][0]["rgb"], json!([2, 1, 97]));
    assert_eq!(inspection.data["comparison"]["total_pixels"], 6);
    assert_eq!(p.requests.load(Ordering::SeqCst), before);
    let result = call(
        &engine,
        "wait_for",
        target(json!({"condition":"matches","timeout":0,"reference_id":snap.data["reference_id"]})),
    )
    .await
    .unwrap();
    assert_eq!(result.data["matched"], true);
    assert!(
        call(
            &engine,
            "inspect",
            target(json!({"frame_id":snap.data["frame_id"]}))
        )
        .await
        .is_err()
    );
    assert!(
        call(
            &engine,
            "text",
            target(json!({"text":"试","unknown_field":1}))
        )
        .await
        .is_err()
    );
    assert!(
        call(&engine, "text", target(json!({"text":"试"})))
            .await
            .is_err()
    );
    assert!(p.events.lock().unwrap().is_empty());
    engine.shutdown().await;
}

#[tokio::test]
async fn timeout_and_cancellation_preserve_connection_and_do_not_send_extra_input() {
    let mut c = Config::read().unwrap();
    c.timeout = Duration::from_secs(1);
    c.budget = Duration::from_millis(300);
    c.mode = "refresh".into();
    c.profiles = None;
    let s = Service::new(c);
    let p = Peer::new().await;
    let id = connect(&s, &p, "short").await;
    assert!(
        call(
            &s,
            "type_keys",
            ids("short", &id, json!({"text":"abcdef","delay_ms":100}))
        )
        .await
        .is_err()
    );
    let token = CancellationToken::new();
    let ct = token.clone();
    let worker = s.clone();
    let args = ids(
        "short",
        &id,
        json!({"condition":"stable","timeout":3.0,"stable_for":2.0}),
    );
    let pending = tokio::spawn(async move { worker.call("vnc_wait_for", args, ct).await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    token.cancel();
    assert!(pending.await.unwrap().is_err());
    assert!(p.events.lock().unwrap().is_empty());
    assert_eq!(
        call(&s, "status", json!({"session_id":"short"}))
            .await
            .unwrap()
            .data["connection_id"],
        id
    );
    s.shutdown().await;
}

#[tokio::test]
async fn readonly_screenshot_timeout_preserves_the_live_connection() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        s.write_all(b"RFB 003.008\n").await.unwrap();
        s.read_exact(&mut [0; 12]).await.unwrap();
        s.write_all(&[1, 1]).await.unwrap();
        s.read_u8().await.unwrap();
        s.write_u32(0).await.unwrap();
        s.read_u8().await.unwrap();
        let mut init = vec![
            0, 2, 0, 2, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0,
        ];
        init.extend([0, 0, 0, 1, b't']);
        s.write_all(&init).await.unwrap();
        let mut first_reply_sent = false;
        while let Ok(msg) = s.read_u8().await {
            match msg {
                0 => {
                    s.read_exact(&mut [0; 19]).await.unwrap();
                }
                2 => {
                    s.read_u8().await.unwrap();
                    let n = s.read_u16().await.unwrap();
                    s.read_exact(&mut vec![0; n as usize * 4]).await.unwrap();
                }
                3 => {
                    let mut req = [0; 9];
                    s.read_exact(&mut req).await.unwrap();
                    if !first_reply_sent {
                        first_reply_sent = true;
                        let mut reply = vec![0, 0, 0, 1, 0, 0, 0, 0, 0, 2, 0, 2, 0, 0, 0, 0];
                        reply.extend([10, 20, 30, 0].repeat(4));
                        s.write_all(&reply).await.unwrap();
                    }
                    // Second screenshot request intentionally stalls to trigger action budget timeout.
                }
                5 => {
                    s.read_exact(&mut [0; 5]).await.unwrap();
                }
                _ => break,
            }
        }
    });

    let mut c = Config::read().unwrap();
    c.timeout = Duration::from_secs(2);
    c.budget = Duration::from_millis(120);
    c.mode = "refresh".into();
    c.profiles = None;
    let s = Service::new(c);
    let id = call(
        &s,
        "connect",
        json!({"session_id":"ro","host":"127.0.0.1","port":port}),
    )
    .await
    .unwrap()
    .data["connection_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Screenshot times out under action budget, but must NOT tear down the live connection.
    assert!(
        call(&s, "screenshot", ids("ro", &id, json!({})))
            .await
            .is_err()
    );
    let status = call(&s, "status", json!({"session_id":"ro"}))
        .await
        .unwrap()
        .data;
    assert_eq!(status["connected"], true);
    assert_eq!(status["connection_id"], id);
    call(&s, "move", ids("ro", &id, json!({"x":1,"y":1})))
        .await
        .unwrap();

    s.shutdown().await;
    server.abort();
}

#[tokio::test]
async fn cancelled_calls_do_not_reserve_replace_or_operate_a_desktop() {
    let s = engine();
    let p = Peer::new().await;
    let id = connect(&s, &p, "current").await;
    let token = CancellationToken::new();
    token.cancel();
    for name in ["current", "a", "b", "c", "d"] {
        let args = json!({"session_id":name,"host":"127.0.0.1","port":p.port});
        assert!(s.call("vnc_connect", args, token.clone()).await.is_err());
    }
    let args = ids("current", &id, json!({"key":"Return"}));
    assert!(s.call("vnc_keypress", args, token).await.is_err());
    assert_eq!(
        call(&s, "sessions", json!({})).await.unwrap().data["session_count"],
        1
    );
    assert_eq!(
        call(&s, "status", json!({"session_id":"current"}))
            .await
            .unwrap()
            .data["connection_id"],
        id
    );
    assert!(p.events.lock().unwrap().is_empty());
    s.shutdown().await;
}

#[tokio::test]
async fn queue_timeout_does_not_interrupt_the_active_handshake() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let mut c = Config::read().unwrap();
    c.timeout = Duration::from_secs(3);
    c.budget = Duration::from_millis(80);
    let s = Service::new(c);
    let token = CancellationToken::new();
    let ct = token.clone();
    let worker = s.clone();
    let port = listener.local_addr().unwrap().port();
    let connecting = tokio::spawn(async move {
        worker
            .call(
                "vnc_connect",
                json!({"session_id":"queued","host":"127.0.0.1","port":port}),
                ct,
            )
            .await
    });
    let (_socket, _) = listener.accept().await.unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        call(&s, "status", json!({"session_id":"queued"})),
    )
    .await
    .unwrap();
    assert!(
        result
            .err()
            .unwrap()
            .to_string()
            .contains("queue timed out")
    );
    assert!(!connecting.is_finished());
    token.cancel();
    assert!(connecting.await.unwrap().is_err());
    assert_eq!(
        call(&s, "sessions", json!({})).await.unwrap().data["session_count"],
        0
    );
}

#[tokio::test]
async fn completed_waits_can_return_while_the_desktop_is_typing() {
    let s = engine();
    let p = Peer::new().await;
    let id = connect(&s, &p, "waiter").await;
    let reference = call(
        &s,
        "screenshot",
        ids("waiter", &id, json!({"remember":true})),
    )
    .await
    .unwrap()
    .data["reference_id"]
        .clone();
    let before = p.requests.load(Ordering::SeqCst);
    let waiter = s.clone();
    let args = ids(
        "waiter",
        &id,
        json!({"condition":"changed","reference_id":reference,"timeout":0.3,"interval":0.1}),
    );
    let visual = tokio::spawn(async move { call(&waiter, "wait_for", args).await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while p.requests.load(Ordering::SeqCst) == before {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let worker = s.clone();
    let args = ids("waiter", &id, json!({"text":"abcdef", "delay_ms":175}));
    let typing = tokio::spawn(async move { call(&worker, "type_keys", args).await });
    let observation = visual.await.unwrap().unwrap();
    assert_eq!(observation.data["timed_out"], true);
    assert!(!typing.is_finished());
    assert!(!p.events.lock().unwrap().is_empty());
    typing.await.unwrap().unwrap();
    s.shutdown().await;
}

#[tokio::test]
async fn shutdown_releases_the_current_key_and_stops_pending_input() {
    let s = engine();
    let peer = Peer::new().await;
    let id = connect(&s, &peer, "active").await;
    let worker = s.clone();
    let args = ids("active", &id, json!({"text":"abcd", "delay_ms":250}));
    let typing = tokio::spawn(async move { call(&worker, "type_keys", args).await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while peer.events.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let queued = s.clone();
    let args = ids("active", &id, json!({"key":"Return"}));
    let enter = tokio::spawn(async move { call(&queued, "keypress", args).await });
    s.shutdown().await;
    assert!(typing.await.unwrap().is_err() && enter.await.unwrap().is_err());
    assert!(
        call(
            &s,
            "connect",
            json!({"session_id":"after","host":"127.0.0.1","port":peer.port})
        )
        .await
        .is_err()
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while peer.events.lock().unwrap().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        *peer.events.lock().unwrap(),
        vec![
            vec![4, 1, 0, 0, 0, 0, 0, b'a'],
            vec![4, 0, 0, 0, 0, 0, 0, b'a']
        ]
    );
}

#[tokio::test]
async fn closing_host_stdin_cancels_an_active_stdio_request() {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    let peer = Peer::new().await;
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_vmware-vnc"))
        .arg("mcp")
        .env("VNC_PROFILES_FILE", "")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    async fn send(input: &mut tokio::process::ChildStdin, msg: Value) {
        input
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .unwrap();
        input.flush().await.unwrap();
    }
    send(&mut input, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"host-close-test","version":"1"}}})).await;
    assert!(
        lines
            .next_line()
            .await
            .unwrap()
            .unwrap()
            .contains("serverInfo")
    );
    send(
        &mut input,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
    .await;
    send(&mut input, json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"vnc_connect","arguments":{"session_id":"stdio","host":"127.0.0.1","port":peer.port}}})).await;
    let line: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_ne!(line["result"]["isError"], true, "{line}");
    let cid = line["result"]["structuredContent"]["connection_id"]
        .as_str()
        .unwrap()
        .to_owned();
    send(&mut input,json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"vnc_type_keys","arguments":{"session_id":"stdio","connection_id":cid,"text":"abcd","delay_ms":400}}})).await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while peer.events.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(input);
    tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        *peer.events.lock().unwrap(),
        vec![
            vec![4, 1, 0, 0, 0, 0, 0, b'a'],
            vec![4, 0, 0, 0, 0, 0, 0, b'a']
        ]
    );
}

#[tokio::test]
async fn the_idle_reaper_skips_active_waits_and_reclaims_finished_sessions() {
    let mut c = Config::read().unwrap();
    c.idle = Duration::from_millis(65);
    c.pending = 1;
    let s = Service::new(c);
    let p = Peer::new().await;
    let id = connect(&s, &p, "idle").await;
    Service::start_reaper(&s);
    let worker = s.clone();
    let args = ids(
        "idle",
        &id,
        json!({"condition":"stable","timeout":0.24,"interval":0.1,"stable_for":0.2}),
    );
    let wait = tokio::spawn(async move { call(&worker, "wait_for", args).await });
    tokio::time::sleep(Duration::from_millis(130)).await;
    assert_eq!(
        call(&s, "sessions", json!({})).await.unwrap().data["session_count"],
        1
    );
    let queued = call(&s, "move", ids("idle", &id, json!({"x":1,"y":1}))).await;
    assert!(queued.err().unwrap().to_string().contains("queue is full"));
    wait.await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while call(&s, "sessions", json!({})).await.unwrap().data["session_count"] != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(p.events.lock().unwrap().is_empty());
}

#[tokio::test]
async fn cli_screenshot_reuses_initial_frame_and_keypress_skips_initial_frame() {
    let peer = Peer::new().await;
    let dir = tempfile::tempdir().unwrap();
    let out_file = dir.path().join("single.png");
    let port = peer.port.to_string();
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_vmware-vnc"))
        .args([
            "screenshot",
            "--output",
            out_file.to_str().unwrap(),
            "--host",
            "127.0.0.1",
            "--port",
            &port,
        ])
        .env("VNC_PROFILES_FILE", "")
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(peer.requests.load(Ordering::SeqCst), 1);
    let img = image::open(&out_file).unwrap().into_rgb8();
    assert_eq!(img.dimensions(), (5, 4));
    assert_eq!(img.get_pixel(4, 3).0, [4, 3, 97]);

    // Non-visual CLI commands skip downloading a full-screen framebuffer on connect.
    let key_out = tokio::process::Command::new(env!("CARGO_BIN_EXE_vmware-vnc"))
        .args(["keypress", "enter", "--host", "127.0.0.1", "--port", &port])
        .env("VNC_PROFILES_FILE", "")
        .output()
        .await
        .unwrap();
    assert!(
        key_out.status.success(),
        "{}",
        String::from_utf8_lossy(&key_out.stderr)
    );
    assert_eq!(peer.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn scroll_is_fast_and_key_up_can_release_individual_keys() {
    let s = engine();
    let peer = Peer::new().await;
    let id = connect(&s, &peer, "fast").await;

    let started = Instant::now();
    call(
        &s,
        "scroll",
        ids(
            "fast",
            &id,
            json!({"x":2,"y":1,"direction":"down","amount":20}),
        ),
    )
    .await
    .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "20 scroll notches should not sleep 80ms/notch"
    );

    call(&s, "key_down", ids("fast", &id, json!({"key":"ctrl+a"})))
        .await
        .unwrap();
    // Releasing an individual key from a held chord succeeds without requiring the full chord.
    call(&s, "key_up", ids("fast", &id, json!({"key":"a"})))
        .await
        .unwrap();
    call(&s, "key_up", ids("fast", &id, json!({"key":"ctrl"})))
        .await
        .unwrap();
    s.shutdown().await;
}

#[tokio::test]
async fn direct_typing_coalesces_consecutive_shift_and_releases_before_unshifted_keys() {
    let s = engine();
    let peer = Peer::new().await;
    let id = connect(&s, &peer, "shift").await;
    let reply = call(
        &s,
        "type_keys",
        ids("shift", &id, json!({"text":"AB cD","delay_ms":10})),
    )
    .await
    .unwrap();
    assert_eq!(reply.data["inter_key_gap_ms"], 10);
    tokio::time::timeout(Duration::from_secs(1), async {
        while peer.events.lock().unwrap().len() < 14 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let keys: Vec<(bool, u32)> = peer
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e[0] == 4)
        .map(|e| (e[1] != 0, u32::from_be_bytes([e[4], e[5], e[6], e[7]])))
        .collect();
    assert_eq!(
        keys,
        vec![
            (true, 0xffe1),
            (true, b'A' as u32),
            (false, b'A' as u32),
            (true, b'B' as u32),
            (false, b'B' as u32),
            (false, 0xffe1),
            (true, 32),
            (false, 32),
            (true, b'c' as u32),
            (false, b'c' as u32),
            (true, 0xffe1),
            (true, b'D' as u32),
            (false, b'D' as u32),
            (false, 0xffe1),
        ]
    );
    s.shutdown().await;
}

async fn led_peer(initial_num_lock: bool) -> (u16, Arc<Mutex<Vec<(bool, u32)>>>, JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let events = Arc::new(Mutex::new(Vec::new()));
    let log = events.clone();
    let task = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        s.write_all(b"RFB 003.008\n").await.unwrap();
        s.read_exact(&mut [0; 12]).await.unwrap();
        s.write_all(&[1, 1]).await.unwrap();
        s.read_u8().await.unwrap();
        s.write_u32(0).await.unwrap();
        s.read_u8().await.unwrap();
        let mut init = vec![
            0, 5, 0, 4, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0,
        ];
        init.extend([0, 0, 0, 4, b'l', b'e', b'd', b's']);
        s.write_all(&init).await.unwrap();
        let mut num_lock = initial_num_lock;
        let mut pending_led = false;
        let send_leds = |flag: bool| -> Vec<u8> {
            let mut p = vec![0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
            p.extend(0x574d5668i32.to_be_bytes());
            p.extend((if flag { 2u32 } else { 0u32 }).to_be_bytes());
            p
        };
        while let Ok(msg) = s.read_u8().await {
            match msg {
                0 => {
                    s.read_exact(&mut [0; 19]).await.unwrap();
                }
                2 => {
                    s.read_u8().await.unwrap();
                    let n = s.read_u16().await.unwrap();
                    s.read_exact(&mut vec![0; n as usize * 4]).await.unwrap();
                    s.write_all(&send_leds(num_lock)).await.unwrap();
                }
                3 => {
                    let incremental = s.read_u8().await.unwrap() != 0;
                    let mut coords = [0; 4];
                    for item in &mut coords {
                        *item = s.read_u16().await.unwrap();
                    }
                    if incremental && pending_led {
                        pending_led = false;
                        s.write_all(&send_leds(num_lock)).await.unwrap();
                    } else if !incremental {
                        let [_, _, w, h] = coords;
                        let mut packet = vec![0, 0, 0, 1];
                        for n in coords {
                            packet.extend(n.to_be_bytes());
                        }
                        packet.extend([0; 4]);
                        packet.extend(vec![0; usize::from(w) * usize::from(h) * 4]);
                        s.write_all(&packet).await.unwrap();
                    }
                }
                4 => {
                    let mut data = [0; 7];
                    s.read_exact(&mut data).await.unwrap();
                    let down = data[0] != 0;
                    let sym = u32::from_be_bytes([data[3], data[4], data[5], data[6]]);
                    log.lock().unwrap().push((down, sym));
                    if down && sym == 0xff7f {
                        num_lock = !num_lock;
                        pending_led = true;
                    }
                }
                5 => {
                    s.read_exact(&mut [0; 5]).await.unwrap();
                }
                _ => break,
            }
        }
    });
    (port, events, task)
}

#[tokio::test]
async fn win_alt_toggles_and_restores_num_lock_and_status_reports_keyboard_fields() {
    let s = engine();
    let plain = Peer::new().await;
    let plain_id = connect(&s, &plain, "plain").await;
    let err = call(
        &s,
        "type_keys",
        ids(
            "plain",
            &plain_id,
            json!({"text":"hi","entry_mode":"win-alt"}),
        ),
    )
    .await
    .err()
    .unwrap();
    assert!(err.to_string().contains("Num Lock"));
    assert!(plain.events.lock().unwrap().is_empty());

    let ime_err = call(
        &s,
        "type_keys",
        ids(
            "plain",
            &plain_id,
            json!({"text":"hi","ime_mode":"alphanumeric"}),
        ),
    )
    .await
    .err()
    .unwrap();
    assert!(ime_err.to_string().contains("Windows guest profile"));
    assert!(plain.events.lock().unwrap().is_empty());

    let (port, events, task) = led_peer(false).await;
    let id = call(
        &s,
        "connect",
        json!({"host":"127.0.0.1","port":port,"session_id":"win"}),
    )
    .await
    .unwrap()
    .data["connection_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let kb = call(
        &s,
        "status",
        json!({"session_id":"win","keyboard_fields":["caps_lock","num_lock","ime_mode"]}),
    )
    .await
    .unwrap()
    .data;
    assert_eq!(kb["keyboard_state"]["fields"]["caps_lock"]["value"], false);
    assert_eq!(kb["keyboard_state"]["fields"]["num_lock"]["value"], false);
    assert_eq!(
        kb["keyboard_state"]["unresolved_fields"],
        json!(["ime_mode"])
    );

    assert!(
        call(
            &s,
            "type_keys",
            ids("win", &id, json!({"text":"中文","entry_mode":"win-alt"}))
        )
        .await
        .is_err()
    );
    assert!(events.lock().unwrap().is_empty());

    let reply = call(
        &s,
        "type_keys",
        ids(
            "win",
            &id,
            json!({"text":"Ah\n","entry_mode":"win-alt","expect_caps_lock":false}),
        ),
    )
    .await
    .unwrap();
    assert_eq!(reply.data["entry_mode"], "win-alt");
    assert_eq!(reply.data["input_method_sensitive"], false);
    assert_eq!(reply.data["num_lock_toggled"], true);
    tokio::time::timeout(Duration::from_secs(1), async {
        while events.lock().unwrap().len() < 20 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            (true, 0xff7f),
            (false, 0xff7f),
            (true, 0xffe9),
            (true, 0xffb6),
            (false, 0xffb6),
            (true, 0xffb5),
            (false, 0xffb5),
            (false, 0xffe9),
            (true, 0xffe9),
            (true, 0xffb1),
            (false, 0xffb1),
            (true, 0xffb0),
            (false, 0xffb0),
            (true, 0xffb4),
            (false, 0xffb4),
            (false, 0xffe9),
            (true, 0xff0d),
            (false, 0xff0d),
            (true, 0xff7f),
            (false, 0xff7f),
        ]
    );
    let second = call(
        &s,
        "type_keys",
        ids("win", &id, json!({"text":"!","entry_mode":"win-alt"})),
    )
    .await
    .unwrap();
    assert_eq!(second.data["num_lock_toggled"], true);
    assert_eq!(
        call(&s, "status", json!({"session_id":"win"}))
            .await
            .unwrap()
            .data["keyboard_state"]["leds"]["num_lock"],
        false
    );
    s.shutdown().await;
    task.abort();

    let s = engine();
    let (port_on, events_on, task_on) = led_peer(true).await;
    let id_on = call(
        &s,
        "connect",
        json!({"host":"127.0.0.1","port":port_on,"session_id":"win_on"}),
    )
    .await
    .unwrap()
    .data["connection_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let reply_on = call(
        &s,
        "type_keys",
        ids("win_on", &id_on, json!({"text":"A","entry_mode":"win-alt"})),
    )
    .await
    .unwrap();
    assert_eq!(reply_on.data["num_lock_toggled"], false);
    tokio::time::timeout(Duration::from_secs(1), async {
        while events_on.lock().unwrap().len() < 6 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        *events_on.lock().unwrap(),
        vec![
            (true, 0xffe9),
            (true, 0xffb6),
            (false, 0xffb6),
            (true, 0xffb5),
            (false, 0xffb5),
            (false, 0xffe9),
        ]
    );
    s.shutdown().await;
    task_on.abort();
}

#[tokio::test]
async fn connect_auto_binds_unique_profile_and_tolerates_unrelated_missing_vmx() {
    let dir = tempfile::tempdir().unwrap();
    let vmx = dir.path().join("win11.vmx");
    std::fs::write(&vmx, "").unwrap();
    let peer = Peer::new().await;
    let unique = dir.path().join("unique.toml");
    // Includes an unrelated profile whose VMX is missing on disk; loading must still succeed.
    std::fs::write(
        &unique,
        format!(
            "version = 1\n[profiles.win11]\nhost = '127.0.0.1'\nport = {}\nvmx = 'win11.vmx'\nguest_os = 'windows'\nguest_temp_dir = 'C:/Windows/Temp'\nusername_env = 'U'\npassword_env = 'P'\n[profiles.stale]\nhost = '127.0.0.1'\nport = 5999\nvmx = 'missing.vmx'\nguest_os = 'windows'\nguest_temp_dir = 'C:/Windows/Temp'\nusername_env = 'U'\npassword_env = 'P'\n",
            peer.port
        ),
    )
    .unwrap();
    let mut cfg = Config::read().unwrap();
    cfg.timeout = Duration::from_secs(2);
    cfg.mode = "refresh".into();
    cfg.profiles = Some(unique);
    let service = Service::new(cfg);
    let connected = call(
        &service,
        "connect",
        json!({"host":"127.0.0.1","port":peer.port,"session_id":"auto"}),
    )
    .await
    .unwrap();
    assert_eq!(connected.data["guest_profile"], "win11");
    assert_eq!(connected.data["capabilities"]["guest_unicode"], true);
    assert_eq!(connected.data["capabilities"]["guest_ime"], true);
    service.shutdown().await;

    let ambiguous = dir.path().join("ambiguous.toml");
    std::fs::write(
        &ambiguous,
        format!(
            "version = 1\n[profiles.a]\nhost = '127.0.0.1'\nport = {0}\nvmx = 'win11.vmx'\nguest_os = 'windows'\nguest_temp_dir = 'C:/Windows/Temp'\nusername_env = 'U'\npassword_env = 'P'\n[profiles.b]\nhost = '127.0.0.1'\nport = {0}\nvmx = 'win11.vmx'\nguest_os = 'windows'\nguest_temp_dir = 'C:/Windows/Temp'\nusername_env = 'U'\npassword_env = 'P'\n",
            peer.port
        ),
    )
    .unwrap();
    let mut cfg = Config::read().unwrap();
    cfg.timeout = Duration::from_secs(2);
    cfg.mode = "refresh".into();
    cfg.profiles = Some(ambiguous);
    let service = Service::new(cfg);
    let connected = call(
        &service,
        "connect",
        json!({"host":"127.0.0.1","port":peer.port,"session_id":"ambig"}),
    )
    .await
    .unwrap();
    assert_eq!(connected.data["guest_profile"], Value::Null);
    service.shutdown().await;
}
