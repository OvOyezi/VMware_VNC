use image::{ImageFormat, load_from_memory};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Output},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

fn serve(mut stream: TcpStream) -> std::io::Result<()> {
    stream.write_all(b"RFB 003.008\n")?;
    stream.read_exact(&mut [0; 12])?;
    stream.write_all(&[1, 1])?;
    stream.read_exact(&mut [0; 1])?;
    stream.write_all(&[0; 4])?;
    stream.read_exact(&mut [0; 1])?;
    stream.write_all(&[
        0, 4, 0, 3, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0, 0, 0, 0, 1, b'Q',
    ])?;
    loop {
        let mut ty = [0; 1];
        stream.read_exact(&mut ty)?;
        match ty[0] {
            0 => stream.read_exact(&mut [0; 19])?,
            2 => {
                let mut head = [0; 3];
                stream.read_exact(&mut head)?;
                let count = u16::from_be_bytes([head[1], head[2]]);
                stream.read_exact(&mut vec![0; usize::from(count) * 4])?;
            }
            3 => {
                let mut request = [0; 9];
                stream.read_exact(&mut request)?;
                let w = u16::from_be_bytes([request[5], request[6]]);
                let h = u16::from_be_bytes([request[7], request[8]]);
                let mut reply = vec![0, 0, 0, 1];
                reply.extend_from_slice(&request[1..]);
                reply.extend_from_slice(&[0; 4]);
                for _ in 0..w * h {
                    reply.extend_from_slice(&[10, 20, 30, 0]);
                }
                stream.write_all(&reply)?;
            }
            _ => return Ok(()),
        }
    }
}

struct Desktop {
    port: String,
    stop: Arc<AtomicBool>,
    accept: Option<thread::JoinHandle<()>>,
}
impl Desktop {
    fn new() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let accept = thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stopping.load(Ordering::Acquire) {
                    break;
                }
                thread::spawn(move || {
                    let _ = serve(stream);
                });
            }
        });
        Self {
            port,
            stop,
            accept: Some(accept),
        }
    }
    fn cli(&self, dir: &Path, op: &str, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_vmware-vnc"))
            .current_dir(dir)
            .env("VNC_PROFILES_FILE", "")
            .env("VNC_TIMEOUT", "3")
            .args([
                op,
                "--host",
                "127.0.0.1",
                "--port",
                &self.port,
                "--screenshot-mode",
                "refresh",
                "--encoding",
                "raw",
            ])
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(("127.0.0.1", self.port.parse().unwrap()));
        self.accept.take().unwrap().join().unwrap();
    }
}

fn response(output: &Output, code: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn screenshot_and_wait_use_the_requested_path_format_and_publish_complete_images() {
    let desktop = Desktop::new();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let shot = response(
        &desktop.cli(dir, "screenshot", &["--output", "shots/initial.png"]),
        0,
    );
    let bytes = std::fs::read(shot["saved"].as_str().unwrap()).unwrap();
    assert_eq!(image::guess_format(&bytes).unwrap(), ImageFormat::Png);
    assert_eq!(
        load_from_memory(&bytes)
            .unwrap()
            .to_rgb8()
            .get_pixel(0, 0)
            .0,
        [30, 20, 10]
    );
    assert_eq!(
        shot["saved_sha256"],
        format!("{:x}", Sha256::digest(&bytes))
    );
    let sample = response(
        &desktop.cli(
            dir,
            "wait-for",
            &[
                "--condition",
                "changed",
                "--wait-timeout",
                "0",
                "--reference-file",
                "shots/initial.png",
                "--output",
                "shots/last.JPEG",
            ],
        ),
        3,
    );
    assert_eq!(sample["timed_out"], true);
    let encoded = std::fs::read(sample["saved"].as_str().unwrap()).unwrap();
    assert_eq!(image::guess_format(&encoded).unwrap(), ImageFormat::Jpeg);
    assert_eq!(
        sample["saved_sha256"],
        format!("{:x}", Sha256::digest(&encoded))
    );
    let bad = desktop.cli(
        dir,
        "screenshot",
        &["--format", "png", "--output", "shots/last.JPEG"],
    );
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("--format"));
    assert_eq!(std::fs::read(dir.join("shots/last.JPEG")).unwrap(), encoded);
}

#[test]
fn failed_flat_inspection_preserves_existing_images_and_isolated_runs_never_mix() {
    let desktop = Desktop::new();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let images = dir.join("inspection");
    std::fs::create_dir_all(images.join("detail_current.png")).unwrap();
    std::fs::write(images.join("current.png"), b"previous").unwrap();
    let args = [
        "--output-dir",
        "inspection",
        "--detail-region",
        "0",
        "0",
        "1",
        "2",
    ];
    let failed = desktop.cli(dir, "inspect", &args);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("detail_current.png"));
    assert!(failed.stdout.is_empty());
    assert_eq!(
        std::fs::read(images.join("current.png")).unwrap(),
        b"previous"
    );
    assert_eq!(std::fs::read_dir(&images).unwrap().count(), 2);
    let results = thread::scope(|scope| {
        let first =
            scope.spawn(|| desktop.cli(dir, "inspect", &[&args[..], &["--unique"]].concat()));
        let second = desktop.cli(dir, "inspect", &["--output-dir", "inspection", "--unique"]);
        [response(&first.join().unwrap(), 0), response(&second, 0)]
    });
    let mut sources = vec![];
    for reply in results {
        let saved = reply["saved"].as_object().unwrap();
        let parent = Path::new(saved["current"].as_str().unwrap())
            .parent()
            .unwrap();
        assert_eq!(std::fs::read_dir(parent).unwrap().count(), saved.len());
        for (name, path) in saved {
            let bytes = std::fs::read(path.as_str().unwrap()).unwrap();
            assert_eq!(
                reply["saved_sha256"][name],
                format!("{:x}", Sha256::digest(bytes))
            );
        }
        sources.push(parent.to_owned());
    }
    assert_ne!(sources[0], sources[1]);
    assert_eq!(
        std::fs::read(images.join("current.png")).unwrap(),
        b"previous"
    );
}

#[cfg(windows)]
#[test]
fn blocked_windows_rename_restores_already_published_files() {
    use std::os::windows::fs::OpenOptionsExt;
    let desktop = Desktop::new();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::write(dir.join("current.png"), b"previous current").unwrap();
    let detail = dir.join("detail_current.png");
    std::fs::write(&detail, b"previous detail").unwrap();
    let _reader = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1 | 2)
        .open(&detail)
        .unwrap();
    let result = desktop.cli(
        dir,
        "inspect",
        &["--output-dir", ".", "--detail-region", "0", "0", "1", "2"],
    );
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains("could not publish") && error.contains("detail_current.png"),
        "{error}"
    );
    assert!(result.stdout.is_empty());
    assert_eq!(
        std::fs::read(dir.join("current.png")).unwrap(),
        b"previous current"
    );
    assert_eq!(std::fs::read(&detail).unwrap(), b"previous detail");
    assert_eq!(std::fs::read_dir(dir).unwrap().count(), 2);
}
