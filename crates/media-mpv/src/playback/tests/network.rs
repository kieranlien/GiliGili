use std::{
    io::{BufRead, BufReader},
    net::{TcpListener, TcpStream},
    process,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use super::*;

pub(in crate::playback) static TEST_CA: std::sync::OnceLock<String> = std::sync::OnceLock::new();

const AGENT: &str = "GiliGili libmpv test";
const REFERER: &str = "https://www.bilibili.com/";
const CHILD: &str = "GILIGILI_MPV_LOOPBACK_CHILD";

fn isolated(env: &[(&str, &str)]) {
    let mut child = process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", thread::current().name().unwrap(), "--nocapture"])
        .env(CHILD, "1");
    for name in [
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
        "request_method",
        "ssl_cert_file",
        "ssl_cert_dir",
        "curl_ca_bundle",
    ] {
        child.env_remove(name).env_remove(name.to_ascii_uppercase());
    }
    child.envs(env.iter().copied());
    let output = child.output().unwrap();
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn wave() -> Vec<u8> {
    let rate = 192000u32;
    let bytes = rate * 6 * 24;
    let mut data = b"RIFF".to_vec();
    data.extend((bytes + 36).to_le_bytes());
    data.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    data.extend(rate.to_le_bytes());
    data.extend((rate * 6).to_le_bytes());
    data.extend(b"\x06\0\x18\0data");
    data.extend(bytes.to_le_bytes());
    data.resize(bytes as usize + 44, 0);
    data
}

fn respond(
    stream: TcpStream,
    tls: Option<&Arc<rustls::ServerConfig>>,
    data: &[u8],
    log: &Mutex<Vec<String>>,
) -> io::Result<()> {
    let timeout = Some(Duration::from_secs(10));
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)?;
    if let Some(config) = tls {
        let session = rustls::ServerConnection::new(config.clone()).unwrap();
        transfer(rustls::StreamOwned::new(session, stream), data, log)
    } else {
        transfer(stream, data, log)
    }
}

fn transfer(mut stream: impl io::Read + Write, data: &[u8], log: &Mutex<Vec<String>>) -> io::Result<()> {
    let mut reader = BufReader::new(&mut stream);
    let mut request = String::new();
    while !request.ends_with("\r\n\r\n") {
        if reader.read_line(&mut request)? == 0 {
            return Ok(());
        }
    }

    log.lock().unwrap().push(request.clone());
    if data.is_empty() {
        return stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
    }
    if request.starts_with("GET /start ") {
        return stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /audio.wav\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
    }
    let offset = request
        .lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("range: bytes=")?
                .split_once('-')?
                .0
                .parse::<usize>()
                .ok()
        })
        .unwrap_or(0);
    if request.starts_with("GET /slow.wav ") && offset > 10_000_000 {
        thread::sleep(Duration::from_secs(7));
    }
    let len = data.len();
    if offset >= len {
        return write!(
            stream,
            "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\nConnection: close\r\n\r\n"
        );
    }
    write!(
        stream,
        "HTTP/1.1 206 Partial Content\r\nContent-Type: audio/wav\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {offset}-{}/{len}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        len - 1,
        len - offset
    )?;
    stream.write_all(&data[offset..])
}

fn serve(
    data: Vec<u8>,
    tls: Option<Arc<rustls::ServerConfig>>,
    run: impl FnOnce(u16, &Mutex<Vec<String>>),
) -> Vec<String> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let log = Mutex::new(Vec::new());
    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            for socket in listener.incoming() {
                let stream = socket.unwrap();
                if stop.load(Ordering::Acquire) {
                    break;
                }
                scope.spawn(|| {
                    if let Err(error) = respond(stream, tls.as_ref(), &data, &log) {
                        assert!(
                            matches!(
                                error.kind(),
                                io::ErrorKind::BrokenPipe
                                    | io::ErrorKind::ConnectionReset
                                    | io::ErrorKind::ConnectionAborted
                            ),
                            "{error}"
                        );
                    }
                });
            }
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(addr.port(), &log)));
        stop.store(true, Ordering::Release);
        drop(TcpStream::connect(addr).unwrap());
        if let Err(e) = result {
            std::panic::resume_unwind(e)
        }
    });
    log.into_inner().unwrap()
}

fn play(url: String, check: impl FnOnce(&dyn Player, &mut Updates)) {
    let backend = MpvBackend::default();
    let mut options = video_options(false);
    options.mode = Mode::Audio;
    options.target = None;
    let media = Media {
        audio_key: None,
        volume: None,
        candidates: vec![MediaCandidate { url, audio: None }],
        referer: REFERER.into(),
    };
    let (player, mut updates) = backend
        .start(Source::Online(media), String::new(), options, AGENT)
        .unwrap();
    check(&*player, &mut updates);
    drop(player);
    backend.wait_for_stopped_players();
}

#[test]
fn redirect_keeps_headers_and_five_second_rewind_hits_cache() {
    if std::env::var_os(CHILD).is_none() {
        return isolated(&[]);
    }
    check_rewind("http", None);
}

fn with_environment_proxy() {
    let requests = serve(Vec::new(), None, |port, _| {
        let proxy = format!("http://127.0.0.1:{port}");
        isolated(
            &["http_proxy", "HTTP_PROXY", "https_proxy", "HTTPS_PROXY", "ALL_PROXY"]
                .map(|key| (key, proxy.as_str())),
        );
    });
    assert!(requests.is_empty(), "{requests:?}");
}

#[test]
fn http_playback_ignores_environment_proxies() {
    if std::env::var_os(CHILD).is_none() {
        return with_environment_proxy();
    }
    check_rewind("http", None);
}

#[test]
fn https_redirect_and_rewind_with_a_local_ca() {
    if std::env::var_os(CHILD).is_none() {
        return with_environment_proxy();
    }
    let identity = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der());
    let tls =
        rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![identity.cert.der().clone()], key.into())
            .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ca = dir.path().join("ca.pem");
    std::fs::write(&ca, identity.cert.pem()).unwrap();
    TEST_CA.set(ca.to_str().unwrap().to_owned()).unwrap();
    check_rewind("https", Some(Arc::new(tls)));
}

fn check_rewind(scheme: &str, tls: Option<Arc<rustls::ServerConfig>>) {
    assert_eq!(BACKWARD_CACHE_MIB, 8);
    let log = serve(wave(), tls, |port, log| {
        play(format!("{scheme}://127.0.0.1:{port}/start"), |player, updates| {
            next_matching(updates, |update| {
                update.status.as_ref().is_some_and(|s| {
                    s.phase == Phase::Playing
                        && s.stats.buffer_seconds.is_some_and(|seconds| seconds > 0.)
                        && s.stats.buffer_end_seconds.is_some_and(|end| end > 14.)
                })
            });
            player.send(Command::SetPaused(true));
            let count = log.lock().unwrap().len();
            for (revision, position) in [(1, 10.), (2, 5.)] {
                player.send(Command::SeekTo { position, revision });
                next_matching(updates, |update| {
                    update.status.as_ref().is_some_and(|s| {
                        s.phase == Phase::Paused
                            && s.seek_revision == revision
                            && s.confirmed_position
                                .is_some_and(|p| (p.as_secs_f64() - position).abs() < 0.35)
                    })
                });
                assert_eq!(log.lock().unwrap().len(), count);
            }
        });
    });

    for path in ["/start", "/audio.wav"] {
        let request = log.iter().find(|req| req.starts_with(&format!("GET {path} "))).unwrap();
        for header in [
            format!("Referer: {REFERER}"),
            format!("User-Agent: {AGENT}"),
            "Range: bytes=0-".into(),
        ] {
            assert!(
                request.lines().any(|line| line.eq_ignore_ascii_case(&header)),
                "missing {header} in {request}"
            );
        }
    }
}

#[test]
fn slow_seek_uses_backup_at_last_target_and_preserves_pause() {
    if std::env::var_os(CHILD).is_none() {
        return isolated(&[]);
    }
    serve(wave(), None, |port, log| {
        let backend = MpvBackend::default();
        let mut options = video_options(true);
        options.mode = Mode::Audio;
        options.target = None;
        options.output.buffer = Buffer { mib: 8, seconds: 2 };
        let media = Media {
            audio_key: None,
            volume: None,
            candidates: ["slow", "backup"]
                .map(|path| MediaCandidate {
                    url: format!("http://127.0.0.1:{port}/{path}.wav"),
                    audio: None,
                })
                .into(),
            referer: REFERER.into(),
        };
        let (player, mut updates) = backend
            .start(Source::Online(media), String::new(), options, AGENT)
            .unwrap();
        next_matching(&mut updates, |u| u.status.as_ref().is_some_and(|s| s.phase == Phase::Paused));
        player.send(Command::SeekTo { position: 14., revision: 1 });
        player.send(Command::SeekTo { position: 20., revision: 2 });
        next_matching(&mut updates, |u| {
            u.status.as_ref().is_some_and(|s| {
                s.phase == Phase::Paused
                    && s.seek_revision == 2
                    && s.confirmed_position
                        .is_some_and(|p| (p.as_secs_f64() - 20.).abs() < 0.35)
                    && s.info
                        .as_ref()
                        .and_then(|i| i.audio_cdn.as_ref())
                        .is_some_and(|e| e.url.ends_with("/backup.wav"))
            })
        });
        assert!(log.lock().unwrap().iter().any(|r| r.starts_with("GET /backup.wav ")));
        drop(player);
        backend.wait_for_stopped_players();
    });
}

#[test]
fn split_switches_preserve_worker_and_request_only_the_active_tracks() {
    let backend = MpvBackend::default();
    let mut position = Duration::from_secs(1);
    let mut worker = None;
    let mut previous = None;
    serve(std::fs::read(video().path()).unwrap(), None, |vp, requests| {
        serve(wave(), None, |ap, _| {
            for mode in [Mode::Video, Mode::Audio, Mode::Video, Mode::Audio, Mode::Video] {
                let video_count = requests.lock().unwrap().len();
                let mut options = video_options(false);
                options.mode = mode;
                options.mode_switch = worker.is_some();
                options.video.rate = 125;
                options.output.volume.level = 45;
                options.start.position = Some(position);
                let audio = format!("http://127.0.0.1:{ap}/audio.wav");
                let candidate = if mode == Mode::Video {
                    MediaCandidate {
                        url: format!("http://127.0.0.1:{vp}/video.y4m"),
                        audio: Some(Arc::new(AudioCandidates { primary: audio, backups: vec![] })),
                    }
                } else {
                    MediaCandidate { url: audio, audio: None }
                };
                let media = Media {
                    audio_key: None,
                    candidates: vec![candidate],
                    volume: Some(TrackVolume {
                        measured_i: -15.,
                        measured_tp: -1.,
                        target_i: -18.,
                        target_tp: -1.,
                    }),
                    referer: REFERER.into(),
                };
                let (player, mut updates) = backend
                    .start(Source::Online(media), String::new(), options, AGENT)
                    .unwrap();
                drop(previous.take());
                let id = backend.session.worker_id().unwrap();
                assert_eq!(id, *worker.get_or_insert(id));
                assert!(!player.switch_audio_only(mode == Mode::Video));
                let levels = player.output_gate().subscribe_levels();
                let mut picture = false;
                loop {
                    let u = next_matching(&mut updates, |_| true);
                    picture |= u.frame.is_some();
                    if let Some(s) = u.status
                        && s.phase == Phase::Playing
                    {
                        assert_eq!(s.volume, Some(45));
                        assert_eq!(s.speed, 1.25);
                        assert!(s.position + 0.12 >= position.as_secs_f64());
                        if s.position > position.as_secs_f64() + 0.22 {
                            assert!(s.position < position.as_secs_f64() + 1.);
                            position = Duration::from_secs_f64(s.position);
                            break;
                        }
                    }
                }
                assert_eq!(picture, mode == Mode::Video);
                assert_eq!(levels.is_empty(), mode == Mode::Video);
                assert_eq!(requests.lock().unwrap().len() > video_count, mode == Mode::Video);
                previous = Some((player, updates));
            }
        });
    });
    drop(previous);
    backend.wait_for_stopped_players();
}
