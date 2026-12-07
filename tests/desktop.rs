use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, AtomicUsize, Ordering},
    },
    time::Duration,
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
    service.shutdown().await.unwrap();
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
        let blocks = reply.content();
        assert_eq!(blocks[1]["mimeType"], "image/png");
        assert_eq!(blocks[1]["data"], expected);
    }
}

#[tokio::test]
async fn guarded_click_skips_changed_or_unobserved_targets() {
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
    assert_eq!(accepted.data["application_verified"], false);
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
    s.shutdown().await.unwrap();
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
async fn hover_that_changes_the_control_prevents_the_button_press() {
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
        json!({"x":2,"y":1,"reference_id":reference.data["reference_id"]}),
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
    s.shutdown().await.unwrap();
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
    let inspection=call(&engine,"inspect",target(json!({"frame_id":snap.data["frame_id"],"region":region,"reference_id":snap.data["reference_id"],"points":[{"x":2,"y":1}]}))).await.unwrap();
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
    engine.shutdown().await.unwrap();
}

#[tokio::test]
async fn sleep_releases_the_desktop_and_detects_replacement() {
    let s = engine();
    let p = Peer::new().await;
    let id = connect(&s, &p, "room").await;
    let worker = s.clone();
    let args = ids("room", &id, json!({"seconds":0.4}));
    let wait = tokio::spawn(async move { call(&worker, "wait", args).await });
    tokio::time::sleep(Duration::from_millis(45)).await;
    let moved = tokio::time::timeout(
        Duration::from_millis(150),
        call(&s, "move", ids("room", &id, json!({"x":1,"y":2}))),
    )
    .await;
    assert!(moved.unwrap().is_ok());
    connect(&s, &p, "room").await;
    assert!(wait.await.unwrap().is_err());
    s.shutdown().await.unwrap();
}

#[tokio::test]
async fn timeout_and_cancellation_do_not_issue_an_extra_input() {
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
    let args = ids("short", &id, json!({"seconds":3}));
    let pending = tokio::spawn(async move { worker.call("vnc_wait", args, ct).await });
    tokio::task::yield_now().await;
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
    s.shutdown().await.unwrap();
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
    s.shutdown().await.unwrap();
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
    let args = ids("waiter", &id, json!({"seconds":0.3}));
    let sleep = tokio::spawn(async move { call(&waiter, "wait", args).await });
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
    assert!(sleep.await.unwrap().is_ok());
    let observation = visual.await.unwrap().unwrap();
    assert_eq!(observation.data["timed_out"], true);
    assert!(!typing.is_finished());
    assert!(!p.events.lock().unwrap().is_empty());
    typing.await.unwrap().unwrap();
    s.shutdown().await.unwrap();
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
    s.shutdown().await.unwrap();
    assert!(typing.await.unwrap().is_err() && enter.await.unwrap().is_err());
    assert!(
        call(&s, "connect", json!({"host":"127.0.0.1","port":peer.port}))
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
    send(&mut input, json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"vnc_connect","arguments":{"host":"127.0.0.1","port":peer.port}}})).await;
    let line: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_ne!(line["result"]["isError"], true, "{line}");
    send(&mut input,json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"vnc_type_keys","arguments":{"text":"abcd","delay_ms":400}}})).await;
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
    let args = ids("idle", &id, json!({"seconds":0.24}));
    let wait = tokio::spawn(async move { call(&worker, "wait", args).await });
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
async fn cli_screenshot_reuses_initial_handshake_frame_without_a_second_capture() {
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
}
