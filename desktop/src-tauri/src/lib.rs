use serde::Serialize;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::path::BaseDirectory;
use tauri::{AppHandle, Manager, State};

#[derive(Default)]
struct HostState {
    child: Mutex<Option<ManagedHost>>,
    identity: Mutex<Option<IdentityStatus>>,
    client_connected: Arc<AtomicBool>,
    recent_log: Arc<Mutex<VecDeque<String>>>,
}

#[derive(Clone)]
struct IdentityStatus {
    certificate_path: PathBuf,
    private_key_path: PathBuf,
    pairing_key_path: PathBuf,
    fingerprint: String,
    pairing_code: String,
}

struct ManagedHost {
    process: Child,
    stdin: Option<ChildStdin>,
    wifi_mode: bool,
}

impl Drop for HostState {
    fn drop(&mut self) {
        let slot = self
            .child
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(mut managed) = slot.take() {
            if stop_managed_host(&mut managed).is_err() {
                let _ = managed.process.kill();
                let _ = wait_for_exit(&mut managed.process, Duration::from_secs(1));
            }
        }
    }
}

fn wait_for_exit(process: &mut Child, timeout: Duration) -> Result<bool, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match process
            .try_wait()
            .map_err(|error| format!("Could not inspect host shutdown: {error}"))?
        {
            Some(_) => return Ok(true),
            None if Instant::now() >= deadline => return Ok(false),
            None => thread::sleep(Duration::from_millis(25)),
        }
    }
}

fn stop_managed_host(managed: &mut ManagedHost) -> Result<bool, String> {
    let graceful_stop_sent = if let Some(mut stdin) = managed.stdin.take() {
        stdin
            .write_all(b"STOP\n")
            .and_then(|()| stdin.flush())
            .is_ok()
    } else {
        false
    };

    let graceful_window = if graceful_stop_sent {
        Duration::from_secs(5)
    } else {
        Duration::ZERO
    };
    if wait_for_exit(&mut managed.process, graceful_window)? {
        return Ok(true);
    }
    if let Err(error) = managed.process.kill() {
        if wait_for_exit(&mut managed.process, Duration::ZERO)? {
            return Ok(true);
        }
        return Err(format!("Could not force-stop the host: {error}"));
    }
    if wait_for_exit(&mut managed.process, Duration::from_secs(1))? {
        return Ok(false);
    }
    Err("Host did not exit within one second after forced termination".into())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HostStatus {
    running: bool,
    process_id: Option<u32>,
    wifi_mode: bool,
    client_connected: bool,
    recent_log: Vec<String>,
    message: String,
    tls_fingerprint: String,
    pairing_code: String,
}

#[tauri::command]
fn start_host(
    app: AppHandle,
    state: State<'_, HostState>,
    wifi_mode: bool,
    max_width: u32,
    max_height: u32,
    fps: u32,
    bitrate: u32,
) -> Result<HostStatus, String> {
    if !(2..=8192).contains(&max_width) || !(2..=8192).contains(&max_height) {
        return Err("Capture dimensions must be between 2 and 8192 pixels".into());
    }
    if !(1..=240).contains(&fps) {
        return Err("Frame rate must be between 1 and 240 fps".into());
    }
    if !(100_000..=100_000_000).contains(&bitrate) {
        return Err("Bitrate must be between 0.1 and 100 Mbps".into());
    }
    let identity = ensure_identity(&app, &state)?;

    let mut slot = state
        .child
        .lock()
        .map_err(|_| "Host process state is unavailable".to_string())?;
    if let Some(managed) = slot.as_mut() {
        if managed
            .process
            .try_wait()
            .map_err(|error| format!("Could not inspect host process: {error}"))?
            .is_none()
        {
            return Ok(HostStatus {
                running: true,
                process_id: Some(managed.process.id()),
                wifi_mode: managed.wifi_mode,
                client_connected: state.client_connected.load(Ordering::Acquire),
                recent_log: recent_log_snapshot(&state),
                message: "Host is already running".into(),
                tls_fingerprint: identity.fingerprint,
                pairing_code: identity.pairing_code,
            });
        }
    }
    *slot = None;

    let executable = host_binary_path(&app)?;
    if !executable.is_file() {
        return Err(format!(
            "Host executable not found at {}. Build it with `cargo build --release --manifest-path host/Cargo.toml`.",
            executable.display()
        ));
    }
    let mut command = Command::new(&executable);
    command
        .arg("--capture")
        .arg("--managed")
        .arg("--max-width")
        .arg(max_width.to_string())
        .arg("--max-height")
        .arg(max_height.to_string())
        .arg("--fps")
        .arg(fps.to_string())
        .arg("--bitrate")
        .arg(bitrate.to_string())
        .arg("--tls-cert")
        .arg(&identity.certificate_path)
        .arg("--tls-key")
        .arg(&identity.private_key_path)
        .arg("--pairing-key")
        .arg(&identity.pairing_key_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if wifi_mode {
        command.arg("--wifi");
    }
    let mut process = command
        .spawn()
        .map_err(|error| format!("Could not start the host: {error}"))?;
    let stdin = match process.stdin.take() {
        Some(stdin) => stdin,
        None => {
            let _ = process.kill();
            let _ = process.wait();
            return Err("Could not open the host shutdown channel".into());
        }
    };
    let process_id = process.id();
    state.client_connected.store(false, Ordering::Release);
    if let Ok(mut lines) = state.recent_log.lock() {
        lines.clear();
    }
    if let Some(stdout) = process.stdout.take() {
        capture_host_output(
            stdout,
            Arc::clone(&state.client_connected),
            Arc::clone(&state.recent_log),
        );
    }
    if let Some(stderr) = process.stderr.take() {
        capture_host_output(
            stderr,
            Arc::clone(&state.client_connected),
            Arc::clone(&state.recent_log),
        );
    }
    *slot = Some(ManagedHost {
        process,
        stdin: Some(stdin),
        wifi_mode,
    });

    Ok(HostStatus {
        running: true,
        process_id: Some(process_id),
        wifi_mode,
        client_connected: false,
        recent_log: Vec::new(),
        message: if wifi_mode {
            "Mirroring started; paired tablets can connect securely over Wi-Fi".into()
        } else {
            "Mirroring started; use ADB reverse from the tablet".into()
        },
        tls_fingerprint: identity.fingerprint,
        pairing_code: identity.pairing_code,
    })
}

#[tauri::command]
fn stop_host(state: State<'_, HostState>) -> Result<HostStatus, String> {
    let mut slot = state
        .child
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Keep the child tracked if shutdown errors so the user can retry or inspect it.
    let stopped_gracefully = match slot.as_mut() {
        Some(managed) => Some(stop_managed_host(managed)?),
        None => None,
    };
    let shutdown_forced = if let Some(stopped_gracefully) = stopped_gracefully {
        slot.take();
        !stopped_gracefully
    } else {
        false
    };
    state.client_connected.store(false, Ordering::Release);
    let (tls_fingerprint, pairing_code) = state
        .identity
        .lock()
        .ok()
        .and_then(|identity| {
            identity
                .as_ref()
                .map(|identity| (identity.fingerprint.clone(), identity.pairing_code.clone()))
        })
        .unwrap_or_default();
    Ok(HostStatus {
        running: false,
        process_id: None,
        wifi_mode: false,
        client_connected: false,
        recent_log: recent_log_snapshot(&state),
        message: if shutdown_forced {
            "Host required forced termination after graceful shutdown did not complete".into()
        } else {
            "Host stopped and released its active connections".into()
        },
        tls_fingerprint,
        pairing_code,
    })
}

#[tauri::command]
fn host_status(app: AppHandle, state: State<'_, HostState>) -> Result<HostStatus, String> {
    let identity = ensure_identity(&app, &state)?;
    let mut slot = state
        .child
        .lock()
        .map_err(|_| "Host process state is unavailable".to_string())?;
    let mut status = if let Some(managed) = slot.as_mut() {
        match managed.process.try_wait() {
            Ok(None) => HostStatus {
                running: true,
                process_id: Some(managed.process.id()),
                wifi_mode: managed.wifi_mode,
                client_connected: false,
                recent_log: Vec::new(),
                message: "Mac capture process is running".into(),
                tls_fingerprint: identity.fingerprint.clone(),
                pairing_code: identity.pairing_code.clone(),
            },
            Ok(Some(status)) => {
                let message = match status.code() {
                    Some(code) => format!("Host process exited with code {code}"),
                    None => "Host process was terminated".into(),
                };
                *slot = None;
                state.client_connected.store(false, Ordering::Release);
                HostStatus {
                    running: false,
                    process_id: None,
                    wifi_mode: false,
                    client_connected: false,
                    recent_log: Vec::new(),
                    message,
                    tls_fingerprint: identity.fingerprint.clone(),
                    pairing_code: identity.pairing_code.clone(),
                }
            }
            Err(error) => return Err(format!("Could not inspect host process: {error}")),
        }
    } else {
        HostStatus {
            running: false,
            process_id: None,
            wifi_mode: false,
            client_connected: false,
            recent_log: Vec::new(),
            message: "Host is stopped".into(),
            tls_fingerprint: identity.fingerprint,
            pairing_code: identity.pairing_code,
        }
    };
    status.client_connected = state.client_connected.load(Ordering::Acquire);
    status.recent_log = recent_log_snapshot(&state);
    Ok(status)
}

#[tauri::command]
fn rotate_pairing_code(app: AppHandle, state: State<'_, HostState>) -> Result<HostStatus, String> {
    let identity = ensure_identity(&app, &state)?;
    let mut slot = state
        .child
        .lock()
        .map_err(|_| "Host process state is unavailable".to_string())?;
    if let Some(managed) = slot.as_mut() {
        if managed
            .process
            .try_wait()
            .map_err(|error| format!("Could not inspect host process: {error}"))?
            .is_none()
        {
            return Err("Stop mirroring before rotating the tablet pairing code".into());
        }
    }

    let pairing_code = second_screen_host::identity::rotate_pairing_key(&identity.pairing_key_path)
        .map_err(|error| format!("Could not rotate the pairing code: {error}"))?;
    let mut cached_identity = state
        .identity
        .lock()
        .map_err(|_| "Host identity state is unavailable".to_string())?;
    let cached = cached_identity
        .as_mut()
        .ok_or_else(|| "Host identity state is unavailable".to_string())?;
    cached.pairing_code = pairing_code.clone();
    drop(cached_identity);
    drop(slot);
    Ok(HostStatus {
        running: false,
        process_id: None,
        wifi_mode: false,
        client_connected: false,
        recent_log: recent_log_snapshot(&state),
        message: "Pairing code rotated. Pair the tablet again before reconnecting.".into(),
        tls_fingerprint: identity.fingerprint,
        pairing_code,
    })
}

fn recent_log_snapshot(state: &HostState) -> Vec<String> {
    state
        .recent_log
        .lock()
        .map(|lines| lines.iter().cloned().collect())
        .unwrap_or_default()
}

fn ensure_identity(app: &AppHandle, state: &HostState) -> Result<IdentityStatus, String> {
    let mut identity_slot = state
        .identity
        .lock()
        .map_err(|_| "Host identity state is unavailable".to_string())?;
    if let Some(identity) = identity_slot.as_ref() {
        return Ok(identity.clone());
    }
    let directory = app
        .path()
        .app_data_dir()
        .map_err(|error| format!("Could not locate private application data: {error}"))?
        .join("tls");
    let identity = second_screen_host::identity::load_or_create(&directory)
        .map_err(|error| format!("Could not create the host identity: {error}"))?;
    let status = IdentityStatus {
        certificate_path: identity.certificate_path,
        private_key_path: identity.private_key_path,
        pairing_key_path: identity.pairing_key_path,
        fingerprint: identity.fingerprint,
        pairing_code: identity.pairing_code,
    };
    *identity_slot = Some(status.clone());
    Ok(status)
}

fn capture_host_output<R: Read + Send + 'static>(
    stream: R,
    client_connected: Arc<AtomicBool>,
    recent_log: Arc<Mutex<VecDeque<String>>>,
) {
    thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            if line.starts_with("tablet_video_connected") {
                client_connected.store(true, Ordering::Release);
            } else if line.starts_with("tablet_video_disconnected") {
                client_connected.store(false, Ordering::Release);
            }
            if let Ok(mut lines) = recent_log.lock() {
                if lines.len() == 20 {
                    lines.pop_front();
                }
                lines.push_back(line.chars().take(400).collect());
            }
        }
    });
}

fn host_binary_path(app: &AppHandle) -> Result<PathBuf, String> {
    #[cfg(debug_assertions)]
    {
        if let Some(path) = std::env::var_os("SECONDSCREEN_HOST_BINARY") {
            return Ok(PathBuf::from(path));
        }
        let workspace_binary =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../host/target/debug/pattern-host");
        if workspace_binary.is_file() {
            return Ok(workspace_binary);
        }
    }
    app.path()
        .resolve(
            "Second Screen Host.app/Contents/MacOS/pattern-host",
            BaseDirectory::Resource,
        )
        .map_err(|error| format!("Could not locate bundled host executable: {error}"))
}

pub fn run() {
    tauri::Builder::default()
        .manage(HostState::default())
        .invoke_handler(tauri::generate_handler![
            start_host,
            stop_host,
            host_status,
            rotate_pairing_code
        ])
        .run(tauri::generate_context!())
        .expect("failed to run Second Screen desktop app");
}
