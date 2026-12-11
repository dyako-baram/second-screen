use hmac::{Hmac, KeyInit, Mac};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use sha2::Sha256;
use socket2::Socket;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
mod macos_capture;

const MAGIC: &[u8; 4] = b"SDSP";
const HEADER_SIZE: usize = 32;
const PROTOCOL_VERSION: u16 = 6;
const SESSION_CONFIG: u16 = 1;
const CODEC_CONFIG: u16 = 2;
const VIDEO_FRAME: u16 = 3;
const PING: u16 = 4;
const PONG: u16 = 5;
const INPUT_EVENT: u16 = 6;
const AUTH_CHALLENGE: u16 = 7;
const AUTH_PROOF: u16 = 8;
const AUTH_RESULT: u16 = 9;
const REQUEST_KEYFRAME: u16 = 10;
const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
const FPS: u32 = 60;
const DEFAULT_CAPTURE_WIDTH: u32 = 960;
const DEFAULT_CAPTURE_HEIGHT: u32 = 624;
const DEFAULT_CAPTURE_FPS: u32 = 60;
const DEFAULT_CAPTURE_BITRATE: u32 = 2_500_000;
const INPUT_PORT: u16 = 24802;
const MAX_CONTROL_PAYLOAD_SIZE: usize = 32;
const MAX_PENDING_AUTHENTICATIONS: usize = 4;
const MAX_PENDING_AUTHENTICATIONS_PER_PEER: usize = 3;
const AUTHENTICATION_TIMEOUT: Duration = Duration::from_secs(3);
const SECURE_WRITE_CHUNK_SIZE: usize = 16 * 1024;
const SECURE_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const TIMESTAMP_BASIS_PACKET_SEND: u32 = 0;
const TIMESTAMP_BASIS_CAPTURE_CALLBACK: u32 = 1;
const AUTH_DOMAIN: &[u8] = b"SecondScreen authenticated stream v1";
#[cfg(target_os = "macos")]
static ACCESSIBILITY_WARNING_REPORTED: AtomicBool = AtomicBool::new(false);

pub(crate) type SecureStream = StreamOwned<ServerConnection, TcpStream>;
type TrackedSocket = Arc<Mutex<Option<TcpStream>>>;

#[derive(Clone)]
struct AccessUnit {
    bytes: Vec<u8>,
    is_keyframe: bool,
}

#[derive(Clone, Copy)]
struct CaptureSettings {
    max_width: u32,
    max_height: u32,
    fps: u32,
    bitrate: u32,
}

struct TrackedSocketGuard(TrackedSocket);

impl Drop for TrackedSocketGuard {
    fn drop(&mut self) {
        if let Ok(mut socket) = self.0.lock() {
            *socket = None;
        }
    }
}

fn track_socket(stream: &TcpStream, slot: &TrackedSocket) -> io::Result<()> {
    let tracked = stream.try_clone()?;
    let mut active = slot
        .lock()
        .map_err(|_| io::Error::other("active socket state was poisoned"))?;
    *active = Some(tracked);
    Ok(())
}

fn shutdown_tracked_socket(slot: &TrackedSocket) {
    if let Ok(active) = slot.lock()
        && let Some(stream) = active.as_ref()
    {
        let _ = stream.shutdown(Shutdown::Both);
    }
}

fn request_host_shutdown(
    shutdown: &AtomicBool,
    video_socket: &TrackedSocket,
    clock_socket: &TrackedSocket,
    input_socket: &TrackedSocket,
) {
    shutdown.store(true, Ordering::Release);
    shutdown_tracked_socket(video_socket);
    shutdown_tracked_socket(clock_socket);
    shutdown_tracked_socket(input_socket);
}

fn reap_finished_threads(threads: &mut Vec<thread::JoinHandle<()>>) {
    let mut index = 0;
    while index < threads.len() {
        if threads[index].is_finished() {
            let finished = threads.swap_remove(index);
            let _ = finished.join();
        } else {
            index += 1;
        }
    }
}

fn main() -> io::Result<()> {
    let mut capture_mode = false;
    let mut wifi_mode = false;
    let mut managed_child = false;
    let mut stream_path = None;
    let mut explicit_bind = None;
    let mut identity_directory = None;
    let mut certificate_path = None;
    let mut private_key_path = None;
    let mut pairing_key_path = None;
    let mut capture_settings = CaptureSettings {
        max_width: DEFAULT_CAPTURE_WIDTH,
        max_height: DEFAULT_CAPTURE_HEIGHT,
        fps: DEFAULT_CAPTURE_FPS,
        bitrate: DEFAULT_CAPTURE_BITRATE,
    };
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--capture" => capture_mode = true,
            "--wifi" => wifi_mode = true,
            "--managed" => managed_child = true,
            "--tls-cert" => certificate_path = args.next().map(PathBuf::from),
            "--tls-key" => private_key_path = args.next().map(PathBuf::from),
            "--pairing-key" => pairing_key_path = args.next().map(PathBuf::from),
            "--identity-dir" => identity_directory = args.next().map(PathBuf::from),
            "--max-width" => {
                capture_settings.max_width = parse_u32_option(args.next(), "--max-width")?;
            }
            "--max-height" => {
                capture_settings.max_height = parse_u32_option(args.next(), "--max-height")?;
            }
            "--fps" => capture_settings.fps = parse_u32_option(args.next(), "--fps")?,
            "--bitrate" => {
                capture_settings.bitrate = parse_u32_option(args.next(), "--bitrate")?;
            }
            value if value.parse::<IpAddr>().is_ok() => explicit_bind = Some(value.to_owned()),
            value if stream_path.is_none() => stream_path = Some(PathBuf::from(value)),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unexpected argument: {arg}"),
                ));
            }
        }
    }
    if capture_mode && !cfg!(target_os = "macos") {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "--capture is only available on macOS",
        ));
    }
    if capture_mode && stream_path.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a pattern file cannot be combined with --capture",
        ));
    }
    if identity_directory.is_some()
        && (certificate_path.is_some() || private_key_path.is_some() || pairing_key_path.is_some())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "use --identity-dir or the explicit TLS file options, not both",
        ));
    }
    let (certificate_path, private_key_path, pairing_key_path) =
        if let Some(directory) = identity_directory {
            let identity = second_screen_host::identity::load_or_create(&directory)?;
            println!("Host SHA-256 fingerprint: {}", identity.fingerprint);
            println!("Tablet pairing code: {}", identity.pairing_code);
            (
                identity.certificate_path,
                identity.private_key_path,
                identity.pairing_key_path,
            )
        } else {
            (
                certificate_path.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--tls-cert or --identity-dir is required",
                    )
                })?,
                private_key_path.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--tls-key or --identity-dir is required",
                    )
                })?,
                pairing_key_path.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--pairing-key or --identity-dir is required",
                    )
                })?,
            )
        };
    let tls_config = Arc::new(load_tls_config(&certificate_path, &private_key_path)?);
    let pairing_key = fs::read(pairing_key_path)?;
    if pairing_key.len() != 12 || !pairing_key.iter().all(u8::is_ascii_digit) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "pairing code must be exactly 12 decimal digits",
        ));
    }
    if capture_settings.max_width < 2
        || capture_settings.max_width > 8192
        || capture_settings.max_height < 2
        || capture_settings.max_height > 8192
        || !(1..=240).contains(&capture_settings.fps)
        || !(100_000..=100_000_000).contains(&capture_settings.bitrate)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "capture options out of range (dimensions 2..8192, fps 1..240, bitrate 100000..100000000)",
        ));
    }
    let pattern = if capture_mode {
        println!("macOS display mirroring with ScreenCaptureKit + VideoToolbox H.264");
        None
    } else {
        let default_stream =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../assets/test-pattern.h264");
        let stream_path = stream_path.unwrap_or(default_stream);
        let stream_data = fs::read(&stream_path)?;
        let (codec_config, access_units) = parse_annex_b(&stream_data)?;
        println!(
            "Pattern stream: {} frames from {}",
            access_units.len(),
            stream_path.display()
        );
        Some((codec_config, access_units))
    };
    let default_bind = if wifi_mode { "0.0.0.0" } else { "127.0.0.1" };
    let address = explicit_bind.as_deref().unwrap_or(default_bind);
    let video_listener = TcpListener::bind(format!("{address}:24800"))?;
    video_listener.set_nonblocking(true)?;
    let control_listener = TcpListener::bind(format!("{address}:24801"))?;
    control_listener.set_nonblocking(true)?;
    let _discovery = if wifi_mode {
        let daemon = ServiceDaemon::new().map_err(io::Error::other)?;
        let properties = [
            ("clock_port", "24801"),
            ("input_port", "24802"),
            ("protocol", "6"),
        ];
        let service = ServiceInfo::new(
            "_secondscreen._tcp.local.",
            "Second Screen Host",
            "secondscreen.local.",
            &[] as &[IpAddr],
            24800,
            &properties[..],
        )
        .map_err(io::Error::other)?
        .enable_addr_auto();
        daemon.register(service).map_err(io::Error::other)?;
        println!("Advertising Second Screen over mDNS on the local network");
        Some(daemon)
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    let input_listener = TcpListener::bind(format!("{address}:{INPUT_PORT}"))?;
    #[cfg(target_os = "macos")]
    input_listener.set_nonblocking(true)?;

    let shutdown_requested = Arc::new(AtomicBool::new(false));
    let video_socket = Arc::new(Mutex::new(None));
    let clock_socket = Arc::new(Mutex::new(None));
    let input_socket = Arc::new(Mutex::new(None));
    let shutdown_thread = if managed_child {
        let shutdown = Arc::clone(&shutdown_requested);
        let video_socket = Arc::clone(&video_socket);
        let clock_socket = Arc::clone(&clock_socket);
        let input_socket = Arc::clone(&input_socket);
        Some(
            thread::Builder::new()
                .name("host-shutdown-monitor".into())
                .spawn(move || {
                    let stdin = io::stdin();
                    let mut reader = io::BufReader::new(stdin.lock());
                    loop {
                        let mut command = String::new();
                        match reader.read_line(&mut command) {
                            Ok(0) => break,
                            Ok(_) if command.trim() == "STOP" => break,
                            Ok(_) => {}
                            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                            Err(error) => {
                                eprintln!("host shutdown input failed: {error}");
                                break;
                            }
                        }
                    }
                    request_host_shutdown(&shutdown, &video_socket, &clock_socket, &input_socket);
                })?,
        )
    } else {
        None
    };
    let started_at = Arc::new(Instant::now());
    let control_clock = Arc::clone(&started_at);
    let active_client = Arc::new(ActiveClientSession::default());
    let auth_limiter = Arc::new(AuthLimiter::default());
    let pending_authentications = Arc::new(Mutex::new(PendingAuthenticationState::default()));
    let keyframe_requested = Arc::new(AtomicBool::new(false));

    let clock_listener_thread = thread::Builder::new().name("clock-control".into()).spawn({
        let tls_config = Arc::clone(&tls_config);
        let pairing_key = pairing_key.clone();
        let active_client = Arc::clone(&active_client);
        let auth_limiter = Arc::clone(&auth_limiter);
        let pending_authentications = Arc::clone(&pending_authentications);
        let keyframe_requested = Arc::clone(&keyframe_requested);
        let shutdown = Arc::clone(&shutdown_requested);
        let active_socket = Arc::clone(&clock_socket);
        move || {
            if let Err(error) = accept_clock_clients(
                control_listener,
                control_clock,
                tls_config,
                pairing_key,
                active_client,
                auth_limiter,
                pending_authentications,
                keyframe_requested,
                shutdown,
                active_socket,
            ) {
                eprintln!("clock listener failed: {error}");
            }
        }
    })?;

    #[cfg(target_os = "macos")]
    let input_listener_thread = {
        let input_clock = Arc::clone(&started_at);
        thread::Builder::new()
            .name("input-listener".into())
            .spawn({
                let tls_config = Arc::clone(&tls_config);
                let pairing_key = pairing_key.clone();
                let active_client = Arc::clone(&active_client);
                let auth_limiter = Arc::clone(&auth_limiter);
                let pending_authentications = Arc::clone(&pending_authentications);
                let started_at = input_clock;
                let shutdown = Arc::clone(&shutdown_requested);
                let active_socket = Arc::clone(&input_socket);
                move || {
                    if let Err(error) = accept_input_clients(
                        input_listener,
                        tls_config,
                        pairing_key,
                        active_client,
                        auth_limiter,
                        pending_authentications,
                        started_at,
                        shutdown,
                        active_socket,
                    ) {
                        eprintln!("input listener failed: {error}");
                    }
                }
            })?
    };

    println!(
        "Listening for video on {address}:24800, clock probes on {address}:24801, and input on {address}:{INPUT_PORT}"
    );
    println!("TLS 1.2/1.3 is required; only paired tablets can receive video or send input");
    println!("On the tablet, open Second Screen and connect");

    let mut video_client_threads = Vec::new();
    loop {
        if shutdown_requested.load(Ordering::Acquire) {
            break;
        }
        reap_finished_threads(&mut video_client_threads);
        match video_listener.accept() {
            Ok((stream, peer_address)) => {
                let Some(pending_authentication) = PendingAuthenticationGuard::try_acquire(
                    Arc::clone(&pending_authentications),
                    peer_address.ip(),
                ) else {
                    eprintln!("Rejected a video client because authentication is busy");
                    continue;
                };
                if let Err(error) = configure_accepted_socket(&stream, true) {
                    eprintln!("video client setup failed: {error}");
                    continue;
                }
                if shutdown_requested.load(Ordering::Acquire) {
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                }
                let peer = peer_address.to_string();
                let started_at = Arc::clone(&started_at);
                let tls_config = Arc::clone(&tls_config);
                let pairing_key = pairing_key.clone();
                let active_client = Arc::clone(&active_client);
                let peer_ip = peer_address.ip();
                let auth_limiter = Arc::clone(&auth_limiter);
                let active_socket = Arc::clone(&video_socket);
                let shutdown_check = Arc::clone(&shutdown_requested);
                if capture_mode {
                    let settings = capture_settings;
                    let keyframe_requested = Arc::clone(&keyframe_requested);
                    let shutdown = Arc::clone(&shutdown_requested);
                    #[cfg(target_os = "macos")]
                    let client_thread = thread::Builder::new()
                        .name("macos-capture-client".into())
                        .spawn(move || {
                            let result = authenticate_client_connection(
                                stream,
                                tls_config,
                                &pairing_key,
                                &auth_limiter,
                                &started_at,
                                peer_ip,
                                ClientChannel::Video,
                                &active_client,
                                pending_authentication,
                                &active_socket,
                            )
                            .and_then(
                                |(stream, _client_guard, _socket_guard)| {
                                    if shutdown_check.load(Ordering::Acquire) {
                                        return Err(io::Error::new(
                                            io::ErrorKind::Interrupted,
                                            "host is shutting down",
                                        ));
                                    }
                                    stream
                                        .sock
                                        .set_write_timeout(Some(Duration::from_millis(250)))?;
                                    println!("tablet_video_connected peer={peer}");
                                    macos_capture::serve_video(
                                        stream,
                                        started_at,
                                        settings,
                                        keyframe_requested,
                                        shutdown,
                                    )
                                },
                            );
                            if let Err(error) = result {
                                eprintln!("macOS capture client ended: {error}");
                            }
                            println!("tablet_video_disconnected");
                        })?;
                    #[cfg(target_os = "macos")]
                    video_client_threads.push(client_thread);
                } else {
                    let (codec_config, access_units) =
                        pattern.as_ref().expect("pattern mode was selected");
                    let codec_config = codec_config.clone();
                    let access_units = access_units.clone();
                    let keyframe_requested = Arc::clone(&keyframe_requested);
                    let shutdown = Arc::clone(&shutdown_requested);
                    let client_thread =
                        thread::Builder::new()
                            .name("video-client".into())
                            .spawn(move || {
                                let result = authenticate_client_connection(
                                    stream,
                                    tls_config,
                                    &pairing_key,
                                    &auth_limiter,
                                    &started_at,
                                    peer_ip,
                                    ClientChannel::Video,
                                    &active_client,
                                    pending_authentication,
                                    &active_socket,
                                )
                                .and_then(
                                    |(stream, _client_guard, _socket_guard)| {
                                        if shutdown_check.load(Ordering::Acquire) {
                                            return Err(io::Error::new(
                                                io::ErrorKind::Interrupted,
                                                "host is shutting down",
                                            ));
                                        }
                                        println!("tablet_video_connected peer={peer}");
                                        serve_video(
                                            stream,
                                            codec_config,
                                            access_units,
                                            started_at,
                                            keyframe_requested,
                                            shutdown,
                                        )
                                    },
                                );
                                if let Err(error) = result {
                                    eprintln!("video client ended: {error}");
                                }
                                println!("tablet_video_disconnected");
                            })?;
                    video_client_threads.push(client_thread);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                eprintln!("video accept failed: {error}");
                break;
            }
        }
    }

    request_host_shutdown(
        &shutdown_requested,
        &video_socket,
        &clock_socket,
        &input_socket,
    );
    #[cfg(target_os = "macos")]
    let _ = input_listener_thread.join();
    let _ = clock_listener_thread.join();
    for client_thread in video_client_threads {
        let _ = client_thread.join();
    }
    if let Some(shutdown_thread) = shutdown_thread {
        let _ = shutdown_thread.join();
    }
    println!("Host shutdown cleanup complete");

    Ok(())
}

fn parse_u32_option(value: Option<String>, flag: &str) -> io::Result<u32> {
    value
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("missing value for {flag}"),
            )
        })?
        .parse::<u32>()
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid value for {flag}"),
            )
        })
}

fn load_tls_config(
    certificate_path: &PathBuf,
    private_key_path: &PathBuf,
) -> io::Result<ServerConfig> {
    let certificate = CertificateDer::from(fs::read(certificate_path)?);
    let private_key = PrivateKeyDer::try_from(fs::read(private_key_path)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![certificate], private_key)
        .map_err(io::Error::other)
}

fn configure_accepted_socket(stream: &TcpStream, video: bool) -> io::Result<()> {
    // Do not assume accept() cleared O_NONBLOCK from the listener. macOS may
    // preserve nonblocking behavior on accepted sockets, which makes rustls
    // fail immediately with EAGAIN during its handshake reads.
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    if video {
        let socket = Socket::from(stream.try_clone()?);
        socket.set_send_buffer_size(64 * 1024)?;
    }
    Ok(())
}

fn secure_stream(stream: TcpStream, configuration: Arc<ServerConfig>) -> io::Result<SecureStream> {
    let connection = ServerConnection::new(configuration).map_err(io::Error::other)?;
    let mut secure = StreamOwned::new(connection, stream);
    while secure.conn.is_handshaking() {
        secure.conn.complete_io(&mut secure.sock)?;
    }
    Ok(secure)
}

fn authenticate_client(
    stream: &mut SecureStream,
    pairing_key: &[u8],
    auth_limiter: &AuthLimiter,
    started_at: &Instant,
    peer_ip: IpAddr,
    channel: ClientChannel,
    active_client: &Arc<ActiveClientSession>,
) -> io::Result<ActiveClientGuard> {
    let mut challenge = [0_u8; 32];
    getrandom::fill(&mut challenge)
        .map_err(|error| io::Error::other(format!("secure random generation failed: {error}")))?;
    write_packet(stream, AUTH_CHALLENGE, 0, now_ns(started_at), &challenge)?;
    let (kind, _sequence, _timestamp, proof) =
        read_packet_with_limit(stream, MAX_CONTROL_PAYLOAD_SIZE)?;
    let valid = kind == AUTH_PROOF && verify_pairing_proof(pairing_key, &challenge, &proof);
    if !valid {
        write_packet(stream, AUTH_RESULT, 0, now_ns(started_at), &[0])?;
        auth_limiter.throttle_failure();
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "tablet authentication failed",
        ));
    }
    let guard = active_client.try_activate(peer_ip, channel);
    let guard = match guard {
        Some(guard) => guard,
        None => {
            write_packet(stream, AUTH_RESULT, 0, now_ns(started_at), &[2])?;
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "another authenticated tablet is already connected",
            ));
        }
    };
    write_packet(stream, AUTH_RESULT, 0, now_ns(started_at), &[1])?;
    Ok(guard)
}

#[allow(clippy::too_many_arguments)]
fn authenticate_client_connection(
    stream: TcpStream,
    tls_config: Arc<ServerConfig>,
    pairing_key: &[u8],
    auth_limiter: &AuthLimiter,
    started_at: &Instant,
    peer_ip: IpAddr,
    channel: ClientChannel,
    active_client: &Arc<ActiveClientSession>,
    pending_authentication: PendingAuthenticationGuard,
    active_socket: &TrackedSocket,
) -> io::Result<(SecureStream, ActiveClientGuard, TrackedSocketGuard)> {
    let mut deadline = AuthenticationDeadline::start(&stream, AUTHENTICATION_TIMEOUT)?;
    stream.set_read_timeout(Some(AUTHENTICATION_TIMEOUT))?;
    stream.set_write_timeout(Some(AUTHENTICATION_TIMEOUT))?;
    let mut secure = secure_stream(stream, tls_config)?;
    let active_guard = authenticate_client(
        &mut secure,
        pairing_key,
        auth_limiter,
        started_at,
        peer_ip,
        channel,
        active_client,
    )?;
    deadline.cancel();
    drop(pending_authentication);
    secure.sock.set_read_timeout(None)?;
    secure.sock.set_write_timeout(None)?;
    track_socket(&secure.sock, active_socket)?;
    Ok((
        secure,
        active_guard,
        TrackedSocketGuard(Arc::clone(active_socket)),
    ))
}

fn verify_pairing_proof(pairing_key: &[u8], challenge: &[u8; 32], proof: &[u8]) -> bool {
    if proof.len() != 32 {
        return false;
    }
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(pairing_key) else {
        return false;
    };
    mac.update(AUTH_DOMAIN);
    mac.update(challenge);
    mac.verify_slice(proof).is_ok()
}

#[derive(Default)]
struct AuthLimiter {
    last_failure: Mutex<Option<Instant>>,
}

impl AuthLimiter {
    fn throttle_failure(&self) {
        if let Ok(mut last_failure) = self.last_failure.lock() {
            if let Some(previous) = *last_failure {
                let remaining = Duration::from_secs(1).saturating_sub(previous.elapsed());
                if !remaining.is_zero() {
                    thread::sleep(remaining);
                }
            }
            *last_failure = Some(Instant::now());
        }
    }
}

#[derive(Clone, Copy)]
enum ClientChannel {
    Video,
    Clock,
    Input,
}

impl ClientChannel {
    fn bit(self) -> u8 {
        match self {
            Self::Video => 1 << 0,
            Self::Clock => 1 << 1,
            Self::Input => 1 << 2,
        }
    }
}

#[derive(Default)]
struct ActiveClientState {
    peer_ip: Option<IpAddr>,
    channels: u8,
}

#[derive(Default)]
struct ActiveClientSession {
    state: Mutex<ActiveClientState>,
}

impl ActiveClientSession {
    fn try_activate(
        self: &Arc<Self>,
        peer_ip: IpAddr,
        channel: ClientChannel,
    ) -> Option<ActiveClientGuard> {
        let mut state = self.state.lock().ok()?;
        let channel_bit = channel.bit();
        if state
            .peer_ip
            .is_some_and(|active_peer| active_peer != peer_ip)
            || state.channels & channel_bit != 0
        {
            return None;
        }
        state.peer_ip = Some(peer_ip);
        state.channels |= channel_bit;
        Some(ActiveClientGuard {
            session: Arc::clone(self),
            peer_ip,
            channel_bit,
        })
    }
}

struct ActiveClientGuard {
    session: Arc<ActiveClientSession>,
    peer_ip: IpAddr,
    channel_bit: u8,
}

impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        let Ok(mut state) = self.session.state.lock() else {
            return;
        };
        if state.peer_ip == Some(self.peer_ip) {
            state.channels &= !self.channel_bit;
            if state.channels == 0 {
                state.peer_ip = None;
            }
        }
    }
}

#[derive(Default)]
struct PendingAuthenticationState {
    total: usize,
    by_peer: HashMap<IpAddr, usize>,
}

struct PendingAuthenticationGuard {
    state: Arc<Mutex<PendingAuthenticationState>>,
    peer: IpAddr,
}

impl PendingAuthenticationGuard {
    fn try_acquire(state: Arc<Mutex<PendingAuthenticationState>>, peer: IpAddr) -> Option<Self> {
        let mut counts = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let peer_count = counts.by_peer.get(&peer).copied().unwrap_or(0);
        if counts.total >= MAX_PENDING_AUTHENTICATIONS
            || peer_count >= MAX_PENDING_AUTHENTICATIONS_PER_PEER
        {
            return None;
        }
        counts.total += 1;
        *counts.by_peer.entry(peer).or_default() += 1;
        drop(counts);
        Some(Self { state, peer })
    }
}

impl Drop for PendingAuthenticationGuard {
    fn drop(&mut self) {
        let mut counts = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        counts.total = counts.total.saturating_sub(1);
        if let Some(peer_count) = counts.by_peer.get_mut(&self.peer) {
            *peer_count = peer_count.saturating_sub(1);
            if *peer_count == 0 {
                counts.by_peer.remove(&self.peer);
            }
        }
    }
}

struct AuthenticationDeadline {
    state: Arc<(Mutex<bool>, Condvar)>,
    timer: Option<thread::JoinHandle<()>>,
}

impl AuthenticationDeadline {
    fn start(stream: &TcpStream, timeout: Duration) -> io::Result<Self> {
        let socket = stream.try_clone()?;
        let state = Arc::new((Mutex::new(false), Condvar::new()));
        let timer_state = Arc::clone(&state);
        let timer = thread::Builder::new()
            .name("authentication-deadline".into())
            .spawn(move || {
                let (lock, wake) = &*timer_state;
                if let Ok(done) = lock.lock()
                    && let Ok((done, _)) = wake.wait_timeout_while(done, timeout, |done| !*done)
                    && !*done
                {
                    let _ = socket.shutdown(Shutdown::Both);
                }
            })?;
        Ok(Self {
            state,
            timer: Some(timer),
        })
    }

    fn cancel(&mut self) {
        let (lock, wake) = &*self.state;
        if let Ok(mut done) = lock.lock() {
            *done = true;
            wake.notify_one();
        }
        if let Some(timer) = self.timer.take() {
            let _ = timer.join();
        }
    }
}

impl Drop for AuthenticationDeadline {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn serve_video(
    mut stream: SecureStream,
    codec_config: Vec<u8>,
    access_units: Vec<AccessUnit>,
    started_at: Arc<Instant>,
    keyframe_requested: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
) -> io::Result<()> {
    let mut config = Vec::with_capacity(12);
    config.extend_from_slice(&WIDTH.to_be_bytes());
    config.extend_from_slice(&HEIGHT.to_be_bytes());
    config.extend_from_slice(&FPS.to_be_bytes());
    config.extend_from_slice(&TIMESTAMP_BASIS_PACKET_SEND.to_be_bytes());
    write_packet(&mut stream, SESSION_CONFIG, 0, now_ns(&started_at), &config)?;
    write_packet(
        &mut stream,
        CODEC_CONFIG,
        0,
        now_ns(&started_at),
        &codec_config,
    )?;

    let frame_interval = Duration::from_nanos(1_000_000_000 / u64::from(FPS));
    let mut schedule_start = Instant::now();
    let mut sequence = 0_u64;
    loop {
        if shutdown.load(Ordering::Acquire) {
            return Ok(());
        }
        if keyframe_requested.swap(false, Ordering::AcqRel) {
            let current = sequence as usize % access_units.len();
            let next_keyframe = (1..=access_units.len())
                .map(|offset| (current + offset) % access_units.len())
                .find(|index| access_units[*index].is_keyframe);
            if let Some(index) = next_keyframe {
                let skipped = (index + access_units.len() - current) % access_units.len();
                sequence = sequence.saturating_add(skipped as u64);
                schedule_start = Instant::now()
                    .checked_sub(frame_interval.saturating_mul(sequence as u32))
                    .unwrap_or_else(Instant::now);
            }
        }
        let deadline = schedule_start + frame_interval.saturating_mul(sequence as u32);
        let now = Instant::now();
        let late_by = now.saturating_duration_since(deadline);
        if late_by > frame_interval.saturating_mul(2) {
            let ideal_sequence =
                now.duration_since(schedule_start).as_nanos() / frame_interval.as_nanos();
            let mut next_sequence = (ideal_sequence.min(u64::MAX as u128) as u64).max(sequence);
            while !access_units[next_sequence as usize % access_units.len()].is_keyframe {
                next_sequence = next_sequence.saturating_add(1);
            }
            if next_sequence > sequence {
                eprintln!(
                    "dropping {} stale frames to resume at an IDR",
                    next_sequence - sequence
                );
                sequence = next_sequence;
                let rebased_at = Instant::now();
                schedule_start = rebased_at
                    .checked_sub(frame_interval.saturating_mul(sequence as u32))
                    .unwrap_or(rebased_at);
            }
        }
        let deadline = schedule_start + frame_interval.saturating_mul(sequence as u32);
        if let Some(wait) = deadline.checked_duration_since(Instant::now()) {
            thread::sleep(wait);
        }
        let access_unit = &access_units[sequence as usize % access_units.len()];
        let write_started = Instant::now();
        write_packet(
            &mut stream,
            VIDEO_FRAME,
            sequence,
            now_ns(&started_at),
            &access_unit.bytes,
        )?;
        let write_duration = write_started.elapsed();
        if write_duration > frame_interval {
            eprintln!(
                "frame {sequence} write blocked for {:.1} ms ({} bytes)",
                write_duration.as_secs_f64() * 1_000.0,
                access_unit.bytes.len()
            );
        }
        sequence += 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn accept_clock_clients(
    listener: TcpListener,
    started_at: Arc<Instant>,
    tls_config: Arc<ServerConfig>,
    pairing_key: Vec<u8>,
    active_client: Arc<ActiveClientSession>,
    auth_limiter: Arc<AuthLimiter>,
    pending_authentications: Arc<Mutex<PendingAuthenticationState>>,
    keyframe_requested: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    active_socket: TrackedSocket,
) -> io::Result<()> {
    let mut client_threads = Vec::new();
    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        reap_finished_threads(&mut client_threads);
        match listener.accept() {
            Ok((stream, peer_address)) => {
                let Some(pending_authentication) = PendingAuthenticationGuard::try_acquire(
                    Arc::clone(&pending_authentications),
                    peer_address.ip(),
                ) else {
                    eprintln!("Rejected a clock client because authentication is busy");
                    continue;
                };
                if let Err(error) = configure_accepted_socket(&stream, false) {
                    eprintln!("clock client setup failed: {error}");
                    continue;
                }
                if shutdown.load(Ordering::Acquire) {
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                }
                let client_clock = Arc::clone(&started_at);
                let client_active = Arc::clone(&active_client);
                let peer_ip = peer_address.ip();
                let client_tls = Arc::clone(&tls_config);
                let client_pairing_key = pairing_key.clone();
                let client_auth_limiter = Arc::clone(&auth_limiter);
                let client_keyframe_requested = Arc::clone(&keyframe_requested);
                let client_active_socket = Arc::clone(&active_socket);
                let client_shutdown = Arc::clone(&shutdown);
                let client_thread =
                    thread::Builder::new()
                        .name("clock-client".into())
                        .spawn(move || {
                            let result = authenticate_client_connection(
                                stream,
                                client_tls,
                                &client_pairing_key,
                                &client_auth_limiter,
                                &client_clock,
                                peer_ip,
                                ClientChannel::Clock,
                                &client_active,
                                pending_authentication,
                                &client_active_socket,
                            )
                            .and_then(
                                |(secure, _client_guard, _socket_guard)| {
                                    if client_shutdown.load(Ordering::Acquire) {
                                        return Err(io::Error::new(
                                            io::ErrorKind::Interrupted,
                                            "host is shutting down",
                                        ));
                                    }
                                    serve_clock(secure, client_clock, &client_keyframe_requested)
                                },
                            );
                            if let Err(error) = result {
                                eprintln!("clock client ended: {error}");
                            }
                        })?;
                client_threads.push(client_thread);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                eprintln!("clock accept failed: {error}");
                break;
            }
        }
    }
    for client_thread in client_threads {
        let _ = client_thread.join();
    }
    Ok(())
}

fn serve_clock(
    mut stream: SecureStream,
    started_at: Arc<Instant>,
    keyframe_requested: &AtomicBool,
) -> io::Result<()> {
    loop {
        let packet = read_packet_with_limit(&mut stream, MAX_CONTROL_PAYLOAD_SIZE)?;
        if packet.0 == REQUEST_KEYFRAME && packet.3.is_empty() {
            keyframe_requested.store(true, Ordering::Release);
            continue;
        }
        if packet.0 != PING || !packet.3.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected empty PING packet",
            ));
        }
        let received_at = now_ns(&started_at);
        let sent_at = now_ns(&started_at);
        let mut payload = Vec::with_capacity(24);
        payload.extend_from_slice(&packet.2.to_be_bytes());
        payload.extend_from_slice(&received_at.to_be_bytes());
        payload.extend_from_slice(&sent_at.to_be_bytes());
        write_packet(&mut stream, PONG, packet.1, sent_at, &payload)?;
    }
}

#[cfg(target_os = "macos")]
#[allow(clippy::too_many_arguments)]
fn accept_input_clients(
    listener: TcpListener,
    tls_config: Arc<ServerConfig>,
    pairing_key: Vec<u8>,
    active_client: Arc<ActiveClientSession>,
    auth_limiter: Arc<AuthLimiter>,
    pending_authentications: Arc<Mutex<PendingAuthenticationState>>,
    started_at: Arc<Instant>,
    shutdown: Arc<AtomicBool>,
    active_socket: TrackedSocket,
) -> io::Result<()> {
    let mut client_threads = Vec::new();
    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        reap_finished_threads(&mut client_threads);
        match listener.accept() {
            Ok((stream, peer_address)) => {
                let Some(pending_authentication) = PendingAuthenticationGuard::try_acquire(
                    Arc::clone(&pending_authentications),
                    peer_address.ip(),
                ) else {
                    eprintln!("Rejected an input client because authentication is busy");
                    continue;
                };
                if let Err(error) = configure_accepted_socket(&stream, false) {
                    eprintln!("input client setup failed: {error}");
                    continue;
                }
                if shutdown.load(Ordering::Acquire) {
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                }
                let client_active = Arc::clone(&active_client);
                let peer_ip = peer_address.ip();
                let client_tls = Arc::clone(&tls_config);
                let client_clock = Arc::clone(&started_at);
                let client_pairing_key = pairing_key.clone();
                let client_auth_limiter = Arc::clone(&auth_limiter);
                let client_active_socket = Arc::clone(&active_socket);
                let client_shutdown = Arc::clone(&shutdown);
                let client_thread =
                    thread::Builder::new()
                        .name("input-client".into())
                        .spawn(move || {
                            let result = authenticate_client_connection(
                                stream,
                                client_tls,
                                &client_pairing_key,
                                &client_auth_limiter,
                                &client_clock,
                                peer_ip,
                                ClientChannel::Input,
                                &client_active,
                                pending_authentication,
                                &client_active_socket,
                            )
                            .and_then(
                                |(secure, _client_guard, _socket_guard)| {
                                    if client_shutdown.load(Ordering::Acquire) {
                                        return Err(io::Error::new(
                                            io::ErrorKind::Interrupted,
                                            "host is shutting down",
                                        ));
                                    }
                                    serve_input(secure)
                                },
                            );
                            if let Err(error) = result {
                                eprintln!("input client ended: {error}");
                            }
                        })?;
                client_threads.push(client_thread);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                eprintln!("input accept failed: {error}");
                break;
            }
        }
    }
    for client_thread in client_threads {
        let _ = client_thread.join();
    }
    Ok(())
}

struct PointerEvent {
    tool: u8,
    phase: u8,
    buttons: u32,
    x: f32,
    y: f32,
    pressure: f32,
    tilt_x: f32,
    tilt_y: f32,
    pointer_id: u32,
}

fn parse_pointer_event(payload: &[u8]) -> io::Result<PointerEvent> {
    if payload.len() != 32 || payload[0] != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected version 1 pointer input packet",
        ));
    }
    let tool = payload[1];
    let phase = payload[2];
    let buttons = u32::from_be_bytes(payload[4..8].try_into().expect("fixed input field"));
    let tip_contact = buttons & 1 != 0;
    if tool > 2
        || phase > 5
        || payload[3] != 0
        || buttons & !0x0f != 0
        || (tool == 0 && buttons & ((1_u32 << 1) | (1_u32 << 2)) != 0)
        || (tool != 2 && buttons & (1_u32 << 3) != 0)
        || (phase == 1 && !tip_contact)
        || ((phase == 0 || phase == 3 || phase == 4 || phase == 5) && tip_contact)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported pointer input values",
        ));
    }

    let x = f32::from_bits(u32::from_be_bytes(
        payload[8..12].try_into().expect("fixed input field"),
    ));
    let y = f32::from_bits(u32::from_be_bytes(
        payload[12..16].try_into().expect("fixed input field"),
    ));
    let pressure = f32::from_bits(u32::from_be_bytes(
        payload[16..20].try_into().expect("fixed input field"),
    ));
    let tilt_x = f32::from_bits(u32::from_be_bytes(
        payload[20..24].try_into().expect("fixed input field"),
    ));
    let tilt_y = f32::from_bits(u32::from_be_bytes(
        payload[24..28].try_into().expect("fixed input field"),
    ));
    let pointer_id = u32::from_be_bytes(payload[28..32].try_into().expect("fixed input field"));
    if ![x, y, pressure, tilt_x, tilt_y]
        .iter()
        .all(|value| value.is_finite())
        || !(0.0..=1.0).contains(&x)
        || !(0.0..=1.0).contains(&y)
        || !(0.0..=1.0).contains(&pressure)
        || !(-1.0..=1.0).contains(&tilt_x)
        || !(-1.0..=1.0).contains(&tilt_y)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "pointer input is outside its valid range",
        ));
    }
    Ok(PointerEvent {
        tool,
        phase,
        buttons,
        x,
        y,
        pressure,
        tilt_x,
        tilt_y,
        pointer_id,
    })
}

#[cfg(target_os = "macos")]
fn serve_input(mut stream: SecureStream) -> io::Result<()> {
    let mut active_pointer: Option<(u8, u32, f32, f32, f32, f32, f32)> = None;
    let mut active_buttons = 0_u32;
    let mut last_pointer: Option<(u8, f32, f32, f32, f32, f32)> = None;
    let result = (|| loop {
        let (kind, _sequence, _client_timestamp_ns, payload) =
            read_packet_with_limit(&mut stream, MAX_CONTROL_PAYLOAD_SIZE)?;
        if kind != INPUT_EVENT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected version 1 pointer input packet",
            ));
        }
        let event = parse_pointer_event(&payload)?;
        let PointerEvent {
            tool,
            phase,
            buttons,
            x,
            y,
            pressure,
            tilt_x,
            tilt_y,
            pointer_id,
        } = event;
        let tip_contact = buttons & 1 != 0;
        last_pointer = Some((tool, x, y, pressure, tilt_x, tilt_y));
        // Use the last successfully injected barrel-button state for pointer
        // motion. This avoids emitting a drag before the corresponding button
        // down, and keeps an up transition ordered after its final movement.
        let pointer_buttons = (buttons & 1) | active_buttons;
        let pointer_posted = phase == 5
            || macos_capture::post_pointer(
                phase,
                tool,
                pointer_buttons,
                x,
                y,
                pressure,
                tilt_x,
                tilt_y,
                pointer_id,
            );
        if !pointer_posted && !ACCESSIBILITY_WARNING_REPORTED.swap(true, Ordering::AcqRel) {
            eprintln!(
                "macOS could not post pointer input; grant Accessibility access to Second Screen Host"
            );
        }

        if pointer_posted {
            if tip_contact {
                active_pointer = Some((tool, buttons, x, y, pressure, tilt_x, tilt_y));
            } else if phase == 3 || phase == 4 {
                active_pointer = None;
            }
        }

        // Android button-state bits 1 and 2 represent the S Pen's primary and
        // secondary barrel buttons. Keep them independent from the pen-tip
        // contact so pressing a barrel button cannot turn the tip into a mouse
        // right-click. The macOS mapping is primary → right, secondary → middle.
        let barrel_button_mask = (1_u32 << 1) | (1_u32 << 2);
        let requested_buttons = if phase == 4 || phase == 5 {
            0
        } else {
            buttons & barrel_button_mask
        };
        for (mask, button) in [(1_u32 << 1, 1_u8), (1_u32 << 2, 2_u8)] {
            let was_pressed = active_buttons & mask != 0;
            let is_pressed = requested_buttons & mask != 0;
            if was_pressed != is_pressed {
                let event_buttons = if is_pressed {
                    active_buttons | mask
                } else {
                    active_buttons & !mask
                };
                let point_buttons = (buttons & !barrel_button_mask) | event_buttons;
                if macos_capture::post_button(
                    button,
                    is_pressed,
                    tool,
                    point_buttons,
                    x,
                    y,
                    pressure,
                    tilt_x,
                    tilt_y,
                ) {
                    active_buttons = event_buttons;
                } else {
                    eprintln!("macOS could not post S Pen button {button}");
                }
            }
        }

        // Release barrel buttons while the pen is still in proximity, then send
        // the hover exit. If a button release fails, disconnect so the cleanup
        // path retries the release before leaving proximity.
        if phase == 5 {
            if active_buttons != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "could not release an S Pen button before hover exit",
                ));
            }
            let proximity_exit_posted = macos_capture::post_pointer(
                phase,
                tool,
                (buttons & 1) | active_buttons,
                x,
                y,
                pressure,
                tilt_x,
                tilt_y,
                pointer_id,
            );
            if !proximity_exit_posted
                && !ACCESSIBILITY_WARNING_REPORTED.swap(true, Ordering::AcqRel)
            {
                eprintln!(
                    "macOS could not post pointer input; grant Accessibility access to Second Screen Host"
                );
            }
            if !proximity_exit_posted {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "could not end S Pen proximity before hover exit",
                ));
            }
        }
    })();

    if let Some((tool, buttons, x, y, _pressure, tilt_x, tilt_y)) = active_pointer
        && !macos_capture::post_pointer(4, tool, buttons, x, y, 0.0, tilt_x, tilt_y, 0)
    {
        eprintln!("could not release the active pointer after input disconnect");
    }
    if active_buttons != 0
        && let Some((tool, x, y, pressure, tilt_x, tilt_y)) = last_pointer
    {
        let mut remaining_buttons = active_buttons;
        for (mask, button) in [(1_u32 << 1, 1_u8), (1_u32 << 2, 2_u8)] {
            if remaining_buttons & mask != 0 {
                remaining_buttons &= !mask;
                if !macos_capture::post_button(
                    button,
                    false,
                    tool,
                    remaining_buttons,
                    x,
                    y,
                    pressure,
                    tilt_x,
                    tilt_y,
                ) {
                    eprintln!("could not release S Pen button {button} after input disconnect");
                }
            }
        }
    }
    if let Some((tool, x, y, _pressure, tilt_x, tilt_y)) = last_pointer
        && tool != 0
        && !macos_capture::post_pointer(5, tool, 0, x, y, 0.0, tilt_x, tilt_y, 0)
    {
        eprintln!("could not leave S Pen proximity after input disconnect");
    }
    result
}

fn write_packet<S: Write>(
    stream: &mut S,
    kind: u16,
    sequence: u64,
    timestamp_ns: u64,
    payload: &[u8],
) -> io::Result<()> {
    if payload.len() > 8 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "packet payload exceeds the 8 MiB protocol limit",
        ));
    }
    let packet = encode_packet(kind, sequence, timestamp_ns, payload)?;
    stream.write_all(&packet)
}

fn write_secure_packet(
    stream: &mut SecureStream,
    kind: u16,
    sequence: u64,
    timestamp_ns: u64,
    payload: &[u8],
) -> io::Result<()> {
    let packet = encode_packet(kind, sequence, timestamp_ns, payload)?;
    let deadline = Instant::now() + SECURE_WRITE_TIMEOUT;
    for chunk in packet.chunks(SECURE_WRITE_CHUNK_SIZE) {
        let mut remaining = chunk;
        while !remaining.is_empty() {
            match stream.conn.writer().write(remaining) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero)),
                Ok(written) => remaining = &remaining[written..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    flush_secure_output(stream, deadline)?;
                    if Instant::now() >= deadline {
                        return Err(error);
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => return Err(error),
            }
        }
        flush_secure_output(stream, deadline)?;
    }
    stream.sock.flush()
}

fn flush_secure_output(stream: &mut SecureStream, deadline: Instant) -> io::Result<()> {
    while stream.conn.wants_write() {
        match stream.conn.write_tls(&mut stream.sock) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero)),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if Instant::now() >= deadline {
                    return Err(error);
                }
                thread::sleep(Duration::from_millis(1));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn encode_packet(
    kind: u16,
    sequence: u64,
    timestamp_ns: u64,
    payload: &[u8],
) -> io::Result<Vec<u8>> {
    if payload.len() > 8 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "packet payload exceeds the 8 MiB protocol limit",
        ));
    }
    let length = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "packet payload too large"))?;
    let mut header = [0_u8; HEADER_SIZE];
    header[0..4].copy_from_slice(MAGIC);
    header[4..6].copy_from_slice(&PROTOCOL_VERSION.to_be_bytes());
    header[6..8].copy_from_slice(&kind.to_be_bytes());
    header[8..12].copy_from_slice(&length.to_be_bytes());
    header[12..20].copy_from_slice(&sequence.to_be_bytes());
    header[20..28].copy_from_slice(&timestamp_ns.to_be_bytes());
    header[28..32].copy_from_slice(&1_u32.to_be_bytes());
    let mut packet = Vec::with_capacity(HEADER_SIZE + payload.len());
    packet.extend_from_slice(&header);
    packet.extend_from_slice(payload);
    Ok(packet)
}

#[cfg(test)]
fn read_packet<S: Read>(stream: &mut S) -> io::Result<(u16, u64, u64, Vec<u8>)> {
    read_packet_with_limit(stream, 8 * 1024 * 1024)
}

fn read_packet_with_limit<S: Read>(
    stream: &mut S,
    max_payload_size: usize,
) -> io::Result<(u16, u64, u64, Vec<u8>)> {
    let mut header = [0_u8; HEADER_SIZE];
    stream.read_exact(&mut header)?;
    if &header[0..4] != MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bad packet magic",
        ));
    }
    let version = u16::from_be_bytes([header[4], header[5]]);
    if version != PROTOCOL_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported protocol version",
        ));
    }
    let generation = u32::from_be_bytes(header[28..32].try_into().expect("fixed header field"));
    if generation != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported stream generation",
        ));
    }
    let kind = u16::from_be_bytes([header[6], header[7]]);
    let length = u32::from_be_bytes(header[8..12].try_into().expect("fixed header field")) as usize;
    // Validate the declared size before allocating or reading an untrusted payload.
    if length > max_payload_size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "packet exceeds the receiving channel's payload limit",
        ));
    }
    let sequence = u64::from_be_bytes(header[12..20].try_into().expect("fixed header field"));
    let timestamp_ns = u64::from_be_bytes(header[20..28].try_into().expect("fixed header field"));
    let mut payload = vec![0_u8; length];
    stream.read_exact(&mut payload)?;
    Ok((kind, sequence, timestamp_ns, payload))
}

fn now_ns(started_at: &Instant) -> u64 {
    started_at.elapsed().as_nanos().min(u64::MAX as u128) as u64
}

fn parse_annex_b(data: &[u8]) -> io::Result<(Vec<u8>, Vec<AccessUnit>)> {
    let nals = find_nals(data);
    let mut codec_config = Vec::new();
    let mut access_unit_starts = Vec::new();
    for nal in &nals {
        match nal.kind {
            5 => {}
            7 | 8 => {
                let sps_present = contains_nal_type(&codec_config, 7);
                let pps_present = contains_nal_type(&codec_config, 8);
                if (nal.kind == 7 && !sps_present) || (nal.kind == 8 && !pps_present) {
                    codec_config.extend_from_slice(&[0, 0, 0, 1]);
                    codec_config.extend_from_slice(&data[nal.start..nal.end]);
                }
            }
            9 => access_unit_starts.push(nal.prefix_start),
            _ => {}
        }
    }
    if !contains_nal_type(&codec_config, 7)
        || !contains_nal_type(&codec_config, 8)
        || access_unit_starts.is_empty()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected SPS, PPS, and AUD NAL units",
        ));
    }
    let access_units: Vec<AccessUnit> = access_unit_starts
        .iter()
        .enumerate()
        .map(|(index, start)| {
            let end = access_unit_starts
                .get(index + 1)
                .copied()
                .unwrap_or(data.len());
            let bytes = &data[*start..end];
            AccessUnit {
                bytes: bytes.to_vec(),
                is_keyframe: contains_nal_type(bytes, 5),
            }
        })
        .collect();
    if !access_units.iter().any(|unit| unit.is_keyframe) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "pattern stream has no H.264 IDR access unit",
        ));
    }
    Ok((codec_config, access_units))
}

fn contains_nal_type(data: &[u8], kind: u8) -> bool {
    find_nals(data).iter().any(|nal| nal.kind == kind)
}

struct NalUnit {
    prefix_start: usize,
    start: usize,
    end: usize,
    kind: u8,
}

fn find_nals(data: &[u8]) -> Vec<NalUnit> {
    let mut prefixes = Vec::new();
    let mut cursor = 0;
    while cursor + 3 <= data.len() {
        if cursor + 4 <= data.len() && data[cursor..cursor + 4] == [0, 0, 0, 1] {
            prefixes.push((cursor, cursor + 4));
            cursor += 4;
        } else if data[cursor..cursor + 3] == [0, 0, 1] {
            prefixes.push((cursor, cursor + 3));
            cursor += 3;
        } else {
            cursor += 1;
        }
    }
    prefixes
        .iter()
        .enumerate()
        .filter_map(|(index, (prefix_start, nal_start))| {
            let end = prefixes
                .get(index + 1)
                .map(|prefix| prefix.0)
                .unwrap_or(data.len());
            (nal_start < &end).then_some(NalUnit {
                prefix_start: *prefix_start,
                start: *nal_start,
                end,
                kind: data[*nal_start] & 0x1f,
            })
        })
        .collect()
}

#[cfg(test)]
mod annex_b_tests {
    use super::*;
    use std::io::ErrorKind;

    fn stream(nals: &[&[u8]]) -> Vec<u8> {
        let mut data = Vec::new();
        for nal in nals {
            data.extend_from_slice(&[0, 0, 0, 1]);
            data.extend_from_slice(nal);
        }
        data
    }

    #[test]
    fn parser_accepts_complete_recoverable_pattern_stream() {
        let input = stream(&[&[0x67, 0x64], &[0x68, 0xee], &[0x09, 0xf0], &[0x65, 0x88]]);
        let (codec_config, access_units) = parse_annex_b(&input).unwrap();

        assert!(contains_nal_type(&codec_config, 7));
        assert!(contains_nal_type(&codec_config, 8));
        assert_eq!(access_units.len(), 1);
        assert!(access_units[0].is_keyframe);
    }

    #[test]
    fn parser_rejects_pattern_streams_without_required_nals() {
        let valid_header: [&[u8]; 3] = [&[0x67, 0x64], &[0x68, 0xee], &[0x09, 0xf0]];
        let missing_sps = stream(&[valid_header[1], valid_header[2], &[0x65, 0x88]]);
        let missing_pps = stream(&[valid_header[0], valid_header[2], &[0x65, 0x88]]);
        let missing_aud = stream(&[valid_header[0], valid_header[1], &[0x65, 0x88]]);
        let missing_idr = stream(&[
            valid_header[0],
            valid_header[1],
            valid_header[2],
            &[0x41, 0x9a],
        ]);

        for invalid in [missing_sps, missing_pps, missing_aud, missing_idr] {
            assert_eq!(
                parse_annex_b(&invalid)
                    .err()
                    .expect("invalid pattern must be rejected")
                    .kind(),
                ErrorKind::InvalidData,
            );
        }
    }
}

#[cfg(test)]
mod protocol_tests {
    use super::*;
    use std::io::{Cursor, ErrorKind};

    fn empty_packet_header(payload_length: u32) -> [u8; HEADER_SIZE] {
        let mut header = [0_u8; HEADER_SIZE];
        header[0..4].copy_from_slice(MAGIC);
        header[4..6].copy_from_slice(&PROTOCOL_VERSION.to_be_bytes());
        header[6..8].copy_from_slice(&VIDEO_FRAME.to_be_bytes());
        header[8..12].copy_from_slice(&payload_length.to_be_bytes());
        header[12..20].copy_from_slice(&7_u64.to_be_bytes());
        header[20..28].copy_from_slice(&11_u64.to_be_bytes());
        header[28..32].copy_from_slice(&1_u32.to_be_bytes());
        header
    }

    fn pointer_payload(tool: u8, phase: u8, buttons: u32) -> Vec<u8> {
        let mut payload = vec![0_u8; 32];
        payload[0] = 1;
        payload[1] = tool;
        payload[2] = phase;
        payload[4..8].copy_from_slice(&buttons.to_be_bytes());
        for (offset, value) in [(8, 0.25_f32), (12, 0.75), (16, 0.8), (20, -0.5), (24, 0.5)] {
            payload[offset..offset + 4].copy_from_slice(&value.to_bits().to_be_bytes());
        }
        payload[28..32].copy_from_slice(&17_u32.to_be_bytes());
        payload
    }

    #[test]
    fn packet_round_trip_preserves_header_and_payload() {
        let payload = [0, 1, 0, 2, 0xff];
        let mut encoded = Vec::new();
        write_packet(&mut encoded, VIDEO_FRAME, 7, 11, &payload).unwrap();

        let (kind, sequence, timestamp, decoded) = read_packet(&mut Cursor::new(encoded)).unwrap();
        assert_eq!(kind, VIDEO_FRAME);
        assert_eq!(sequence, 7);
        assert_eq!(timestamp, 11);
        assert_eq!(decoded, payload);
    }

    #[test]
    fn packet_reader_rejects_invalid_headers_and_oversized_payloads() {
        let mut invalid_packets = Vec::new();

        let mut bad_magic = empty_packet_header(0);
        bad_magic[0] = b'X';
        invalid_packets.push(bad_magic);

        let mut bad_version = empty_packet_header(0);
        bad_version[4..6].copy_from_slice(&(PROTOCOL_VERSION + 1).to_be_bytes());
        invalid_packets.push(bad_version);

        let mut bad_generation = empty_packet_header(0);
        bad_generation[28..32].copy_from_slice(&2_u32.to_be_bytes());
        invalid_packets.push(bad_generation);

        let too_large = (8 * 1024 * 1024 + 1) as u32;
        invalid_packets.push(empty_packet_header(too_large));

        for bytes in invalid_packets {
            assert!(read_packet(&mut Cursor::new(bytes)).is_err());
        }
    }

    #[test]
    fn packet_reader_rejects_truncated_header_and_payload() {
        let short_header = [0_u8; HEADER_SIZE - 1];
        assert_eq!(
            read_packet(&mut Cursor::new(short_header))
                .unwrap_err()
                .kind(),
            ErrorKind::UnexpectedEof
        );

        let mut truncated_payload = empty_packet_header(2).to_vec();
        truncated_payload.push(0xaa);
        assert_eq!(
            read_packet(&mut Cursor::new(truncated_payload))
                .unwrap_err()
                .kind(),
            ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn control_packet_reader_rejects_oversized_payload_before_reading_it() {
        let header = empty_packet_header(33);
        let error = read_packet_with_limit(&mut Cursor::new(header), 32).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn pending_authentication_slots_are_bounded_and_released() {
        let state = Arc::new(Mutex::new(PendingAuthenticationState::default()));
        let first_peer = IpAddr::from([192, 0, 2, 10]);
        let second_peer = IpAddr::from([192, 0, 2, 11]);
        let slots = (0..MAX_PENDING_AUTHENTICATIONS_PER_PEER)
            .map(|_| {
                PendingAuthenticationGuard::try_acquire(Arc::clone(&state), first_peer).unwrap()
            })
            .collect::<Vec<_>>();
        assert!(PendingAuthenticationGuard::try_acquire(Arc::clone(&state), first_peer).is_none());
        let fourth_global =
            PendingAuthenticationGuard::try_acquire(Arc::clone(&state), second_peer).unwrap();
        assert!(PendingAuthenticationGuard::try_acquire(Arc::clone(&state), second_peer).is_none());
        drop(slots);
        assert_eq!(state.lock().unwrap().total, 1);
        drop(fourth_global);
        assert_eq!(state.lock().unwrap().total, 0);
        assert!(PendingAuthenticationGuard::try_acquire(state, first_peer).is_some());
    }

    #[test]
    fn active_client_session_allows_three_channels_for_only_one_peer() {
        let session = Arc::new(ActiveClientSession::default());
        let first_peer = IpAddr::from([192, 0, 2, 10]);
        let second_peer = IpAddr::from([192, 0, 2, 11]);

        let video = session
            .try_activate(first_peer, ClientChannel::Video)
            .unwrap();
        let clock = session
            .try_activate(first_peer, ClientChannel::Clock)
            .unwrap();
        let input = session
            .try_activate(first_peer, ClientChannel::Input)
            .unwrap();

        assert!(
            session
                .try_activate(first_peer, ClientChannel::Video)
                .is_none()
        );
        assert!(
            session
                .try_activate(second_peer, ClientChannel::Input)
                .is_none()
        );

        drop(clock);
        assert!(
            session
                .try_activate(second_peer, ClientChannel::Clock)
                .is_none()
        );
        drop(input);
        drop(video);

        assert!(
            session
                .try_activate(second_peer, ClientChannel::Video)
                .is_some()
        );
    }

    #[test]
    fn authentication_deadline_closes_a_stalled_socket() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        let _deadline = AuthenticationDeadline::start(&server, Duration::from_millis(50)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut byte = [0_u8; 1];
        assert_eq!(client.peek(&mut byte).unwrap(), 0);
    }

    #[test]
    fn pairing_proof_accepts_only_the_expected_key_and_challenge() {
        let key = b"123456789012";
        let challenge = [0x5a; 32];
        let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
        mac.update(AUTH_DOMAIN);
        mac.update(&challenge);
        let proof = mac.finalize().into_bytes();

        assert!(verify_pairing_proof(key, &challenge, &proof));
        assert!(!verify_pairing_proof(b"000000000000", &challenge, &proof));
        assert!(!verify_pairing_proof(key, &[0xa5; 32], &proof));
        assert!(!verify_pairing_proof(key, &challenge, &proof[..31]));
    }

    #[test]
    fn pointer_parser_preserves_valid_pen_data() {
        let event = parse_pointer_event(&pointer_payload(1, 1, 1)).unwrap();
        assert_eq!(event.tool, 1);
        assert_eq!(event.phase, 1);
        assert_eq!(event.buttons, 1);
        assert_eq!(event.x, 0.25);
        assert_eq!(event.y, 0.75);
        assert_eq!(event.pressure, 0.8);
        assert_eq!(event.tilt_x, -0.5);
        assert_eq!(event.tilt_y, 0.5);
        assert_eq!(event.pointer_id, 17);
    }

    #[test]
    fn pointer_parser_rejects_bad_versions_phases_buttons_and_ranges() {
        let mut malformed = Vec::new();

        let mut wrong_length = pointer_payload(1, 1, 1);
        wrong_length.pop();
        malformed.push(wrong_length);

        let mut wrong_version = pointer_payload(1, 1, 1);
        wrong_version[0] = 2;
        malformed.push(wrong_version);

        let mut reserved_byte = pointer_payload(1, 1, 1);
        reserved_byte[3] = 1;
        malformed.push(reserved_byte);

        malformed.push(pointer_payload(3, 1, 1));
        malformed.push(pointer_payload(1, 6, 1));
        malformed.push(pointer_payload(1, 1, 0));
        malformed.push(pointer_payload(0, 1, 1 << 1));

        let mut invalid_coordinate = pointer_payload(1, 1, 1);
        invalid_coordinate[8..12].copy_from_slice(&f32::NAN.to_bits().to_be_bytes());
        malformed.push(invalid_coordinate);

        let mut invalid_tilt = pointer_payload(1, 1, 1);
        invalid_tilt[20..24].copy_from_slice(&1.5_f32.to_bits().to_be_bytes());
        malformed.push(invalid_tilt);

        for payload in malformed {
            assert!(parse_pointer_event(&payload).is_err());
        }
    }
}

#[cfg(test)]
mod socket_tests {
    use super::*;

    #[test]
    fn accepted_socket_is_restored_to_blocking_before_tls() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (accepted, _) = loop {
            match listener.accept() {
                Ok(pair) => break pair,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::yield_now();
                }
                Err(error) => panic!("accept failed: {error}"),
            }
        };
        accepted.set_nonblocking(true).unwrap();
        configure_accepted_socket(&accepted, false).unwrap();

        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            let mut client = client;
            client.write_all(&[0x5a])
        });
        let started = Instant::now();
        let mut byte = [0_u8; 1];
        (&accepted).read_exact(&mut byte).unwrap();
        assert_eq!(byte, [0x5a]);
        assert!(started.elapsed() >= Duration::from_millis(15));
        writer.join().unwrap().unwrap();
    }
}
