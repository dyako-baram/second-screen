use super::{
    CODEC_CONFIG, CaptureSettings, SESSION_CONFIG, SecureStream, TIMESTAMP_BASIS_CAPTURE_CALLBACK,
    VIDEO_FRAME, now_ns, write_secure_packet,
};
use std::ffi::{CStr, c_char, c_void};
use std::io;
use std::net::Shutdown;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const ERROR_BUFFER_SIZE: usize = 1024;
const VIDEO_WRITER_QUEUE_CAPACITY: usize = 3;

type EncodedFrameCallback = unsafe extern "C" fn(
    context: *mut c_void,
    capture_time_ns: u64,
    encode_status: i32,
    data: *const u8,
    data_length: usize,
    nal_length_size: u8,
    is_keyframe: bool,
    sps: *const u8,
    sps_length: usize,
    pps: *const u8,
    pps_length: usize,
);
type HostClockCallback = unsafe extern "C" fn(context: *mut c_void) -> u64;

unsafe extern "C" {
    fn ss_capture_prepare(
        max_width: u32,
        max_height: u32,
        fps: u32,
        bitrate: u32,
        callback: EncodedFrameCallback,
        clock_callback: HostClockCallback,
        context: *mut c_void,
        width_out: *mut u32,
        height_out: *mut u32,
        error_out: *mut c_char,
        error_capacity: usize,
    ) -> *mut c_void;
    fn ss_capture_start(handle: *mut c_void, error_out: *mut c_char, error_capacity: usize)
    -> bool;
    fn ss_capture_stop(handle: *mut c_void);
    fn ss_capture_request_keyframe(handle: *mut c_void);
    fn ss_post_pointer(
        phase: u8,
        tool: u8,
        buttons: u32,
        x: f32,
        y: f32,
        pressure: f32,
        tilt_x: f32,
        tilt_y: f32,
        pointer_id: u32,
    ) -> bool;
    fn ss_post_button(
        button: u8,
        pressed: u8,
        tool: u8,
        buttons: u32,
        x: f32,
        y: f32,
        pressure: f32,
        tilt_x: f32,
        tilt_y: f32,
    ) -> bool;
}

// Keep these private bridge signatures aligned with the scalar CoreGraphics FFI.
#[allow(clippy::too_many_arguments)]
pub(super) fn post_pointer(
    phase: u8,
    tool: u8,
    buttons: u32,
    x: f32,
    y: f32,
    pressure: f32,
    tilt_x: f32,
    tilt_y: f32,
    pointer_id: u32,
) -> bool {
    // SAFETY: This forwards validated scalar input to the native CoreGraphics bridge.
    unsafe {
        ss_post_pointer(
            phase, tool, buttons, x, y, pressure, tilt_x, tilt_y, pointer_id,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn post_button(
    button: u8,
    pressed: bool,
    tool: u8,
    buttons: u32,
    x: f32,
    y: f32,
    pressure: f32,
    tilt_x: f32,
    tilt_y: f32,
) -> bool {
    // SAFETY: The host validates packet ranges and restricts button IDs before this call.
    unsafe {
        ss_post_button(
            button,
            u8::from(pressed),
            tool,
            buttons,
            x,
            y,
            pressure,
            tilt_x,
            tilt_y,
        )
    }
}

struct OutboundPacket {
    kind: u16,
    sequence: u64,
    timestamp_ns: u64,
    payload: Vec<u8>,
}

pub(super) fn serve_video(
    mut stream: SecureStream,
    started_at: Arc<Instant>,
    settings: CaptureSettings,
    keyframe_requested: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
) -> io::Result<()> {
    let (video_sender, video_receiver) = sync_channel(VIDEO_WRITER_QUEUE_CAPACITY);
    let running = Arc::new(AtomicBool::new(true));
    let failure = Arc::new(Mutex::new(None));
    let state = Arc::new(CaptureState {
        sender: video_sender,
        started_at: Arc::clone(&started_at),
        sequence: AtomicU64::new(0),
        last_report_ns: AtomicU64::new(0),
        dropped_frames: AtomicU64::new(0),
        codec_config_sent: AtomicBool::new(false),
        waiting_for_keyframe: AtomicBool::new(false),
        keyframe_requested: Arc::clone(&keyframe_requested),
        running: Arc::clone(&running),
        shutdown: Arc::clone(&shutdown),
        failure: Arc::clone(&failure),
        fps: settings.fps,
        width: 0,
        height: 0,
    });
    let mut error_buffer = [0_i8; ERROR_BUFFER_SIZE];
    let mut width = 0_u32;
    let mut height = 0_u32;
    let context = Arc::as_ptr(&state).cast_mut().cast::<c_void>();
    // SAFETY: The callback only uses `context` while `state` is alive. `serve_video`
    // stops and drains the native encoder before dropping the last strong reference.
    let handle = unsafe {
        ss_capture_prepare(
            settings.max_width,
            settings.max_height,
            settings.fps,
            settings.bitrate,
            encoded_frame_callback,
            host_clock_callback,
            context,
            &mut width,
            &mut height,
            error_buffer.as_mut_ptr(),
            error_buffer.len(),
        )
    };
    if handle.is_null() {
        return Err(native_error(&error_buffer, "ScreenCaptureKit setup failed"));
    }
    let mut state = state;
    Arc::get_mut(&mut state)
        .expect("capture state has no Rust Arc clones")
        .width = width;
    Arc::get_mut(&mut state)
        .expect("capture state has no Rust Arc clones")
        .height = height;

    let mut session = Vec::with_capacity(12);
    session.extend_from_slice(&width.to_be_bytes());
    session.extend_from_slice(&height.to_be_bytes());
    session.extend_from_slice(&settings.fps.to_be_bytes());
    session.extend_from_slice(&TIMESTAMP_BASIS_CAPTURE_CALLBACK.to_be_bytes());
    stream
        .sock
        .set_write_timeout(Some(Duration::from_millis(250)))?;
    write_secure_packet(
        &mut stream,
        SESSION_CONFIG,
        0,
        now_ns(&started_at),
        &session,
    )?;
    let shutdown_socket = stream.sock.try_clone()?;
    let writer_running = Arc::clone(&running);
    let writer_failure = Arc::clone(&failure);
    let writer_thread = match thread::Builder::new()
        .name("video-socket-writer".into())
        .spawn(move || {
            let mut stream = stream;
            while let Ok(packet) = video_receiver.recv() {
                if let Err(error) = write_secure_packet(
                    &mut stream,
                    packet.kind,
                    packet.sequence,
                    packet.timestamp_ns,
                    &packet.payload,
                ) {
                    let message = format!("video socket writer failed: {error}");
                    eprintln!("{message}");
                    if let Ok(mut slot) = writer_failure.lock() {
                        *slot = Some(message);
                    }
                    writer_running.store(false, Ordering::Release);
                    return;
                }
            }
        }) {
        Ok(thread) => thread,
        Err(error) => {
            // SAFETY: The prepared handle must be stopped even if its network worker
            // could not be created. The capture stream has not started yet.
            unsafe { ss_capture_stop(handle) };
            return Err(error);
        }
    };

    // SAFETY: `handle` came from `ss_capture_prepare` and stays owned until stop.
    if !unsafe { ss_capture_start(handle, error_buffer.as_mut_ptr(), error_buffer.len()) } {
        // SAFETY: `handle` is a live handle and must be released even after a start error.
        unsafe { ss_capture_stop(handle) };
        state.running.store(false, Ordering::Release);
        drop(state);
        let _ = shutdown_socket.shutdown(Shutdown::Both);
        let _ = writer_thread.join();
        return Err(native_error(&error_buffer, "ScreenCaptureKit start failed"));
    }
    eprintln!(
        "Capturing the primary macOS display at up to {} fps ({width}x{height}); VideoToolbox hardware H.264 required, {:.1} Mbps target",
        settings.fps,
        f64::from(settings.bitrate) / 1_000_000.0
    );

    while state.running.load(Ordering::Acquire) && !shutdown.load(Ordering::Acquire) {
        if keyframe_requested.swap(false, Ordering::AcqRel) {
            // SAFETY: `handle` remains live until the capture loop exits and the
            // encoder is drained by `ss_capture_stop` below.
            unsafe { ss_capture_request_keyframe(handle) };
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    state.running.store(false, Ordering::Release);
    // SAFETY: Stops ScreenCaptureKit, drains VideoToolbox callbacks, then releases the handle.
    unsafe { ss_capture_stop(handle) };
    drop(state);
    let _ = shutdown_socket.shutdown(Shutdown::Both);
    let _ = writer_thread.join();

    match failure.lock().ok().and_then(|failure| failure.clone()) {
        Some(message) => Err(io::Error::new(io::ErrorKind::BrokenPipe, message)),
        None => Ok(()),
    }
}

struct CaptureState {
    sender: SyncSender<OutboundPacket>,
    started_at: Arc<Instant>,
    sequence: AtomicU64,
    last_report_ns: AtomicU64,
    dropped_frames: AtomicU64,
    codec_config_sent: AtomicBool,
    waiting_for_keyframe: AtomicBool,
    keyframe_requested: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    failure: Arc<Mutex<Option<String>>>,
    fps: u32,
    width: u32,
    height: u32,
}

impl CaptureState {
    fn fail(&self, error: impl ToString) {
        let message = error.to_string();
        eprintln!("macOS capture stream stopped: {message}");
        if let Ok(mut failure) = self.failure.lock() {
            *failure = Some(message);
        }
        self.running.store(false, Ordering::Release);
    }

    fn report_dropped_frame(&self) {
        self.sequence.fetch_add(1, Ordering::Relaxed);
        self.note_drop();
    }

    fn note_drop(&self) {
        let dropped = self.dropped_frames.fetch_add(1, Ordering::Relaxed) + 1;
        if dropped == 1 || dropped.is_multiple_of(60) {
            eprintln!("macOS dropped capture/network frames={dropped}");
        }
    }

    fn request_keyframe_after_loss(&self, keyframe_was_dropped: bool) {
        let was_waiting = self.waiting_for_keyframe.swap(true, Ordering::AcqRel);
        if !was_waiting || keyframe_was_dropped {
            self.keyframe_requested.store(true, Ordering::Release);
        }
    }

    fn send_frame(
        &self,
        capture_time_ns: u64,
        data: &[u8],
        nal_length_size: usize,
        keyframe: bool,
        sps: &[u8],
        pps: &[u8],
    ) -> Result<(), String> {
        if !self.running.load(Ordering::Acquire) || self.shutdown.load(Ordering::Acquire) {
            return Ok(());
        }
        let (annex_b, contains_idr) = avcc_to_annex_b(data, nal_length_size)?;
        let is_keyframe = keyframe || contains_idr;
        if !self.codec_config_sent.load(Ordering::Acquire) {
            if !is_keyframe {
                self.keyframe_requested.store(true, Ordering::Release);
                return Ok(());
            }
            if sps.is_empty() || pps.is_empty() {
                return Err("VideoToolbox keyframe did not include H.264 SPS and PPS".to_string());
            }
            let mut config = Vec::with_capacity(sps.len() + pps.len() + 8);
            config.extend_from_slice(&[0, 0, 0, 1]);
            config.extend_from_slice(sps);
            config.extend_from_slice(&[0, 0, 0, 1]);
            config.extend_from_slice(pps);
            let config_packet = OutboundPacket {
                kind: CODEC_CONFIG,
                sequence: 0,
                timestamp_ns: now_ns(&self.started_at),
                payload: config,
            };
            match self.sender.try_send(config_packet) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    self.sequence.fetch_add(1, Ordering::Relaxed);
                    self.note_drop();
                    self.request_keyframe_after_loss(true);
                    return Ok(());
                }
                Err(TrySendError::Disconnected(_)) => {
                    return Err("video socket writer stopped before codec configuration".into());
                }
            }
            self.codec_config_sent.store(true, Ordering::Release);
        }

        if self.waiting_for_keyframe.load(Ordering::Acquire) && !is_keyframe {
            self.sequence.fetch_add(1, Ordering::Relaxed);
            self.note_drop();
            return Ok(());
        }

        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        let sent_at_ns = now_ns(&self.started_at);
        let capture_to_encode_callback_ms =
            sent_at_ns.saturating_sub(capture_time_ns) as f64 / 1_000_000.0;
        let queued_at = Instant::now();
        let encoded_size = annex_b.len();
        let packet = OutboundPacket {
            kind: VIDEO_FRAME,
            sequence,
            timestamp_ns: capture_time_ns,
            payload: annex_b,
        };
        match self.sender.try_send(packet) {
            Ok(()) => {
                if is_keyframe {
                    self.waiting_for_keyframe.store(false, Ordering::Release);
                }
            }
            Err(TrySendError::Full(_)) => {
                self.note_drop();
                self.request_keyframe_after_loss(is_keyframe);
                return Ok(());
            }
            Err(TrySendError::Disconnected(_)) => {
                return Err("video socket writer stopped".into());
            }
        }
        let queue_ms = queued_at.elapsed().as_secs_f64() * 1_000.0;
        if sequence > 0 && sequence.is_multiple_of(u64::from(self.fps)) {
            let previous_report_ns = self.last_report_ns.swap(sent_at_ns, Ordering::AcqRel);
            let measured_fps = if previous_report_ns == 0 || sent_at_ns <= previous_report_ns {
                0.0
            } else {
                f64::from(self.fps) * 1_000_000_000.0 / (sent_at_ns - previous_report_ns) as f64
            };
            eprintln!(
                "macOS mirror seq={sequence} measured_fps={measured_fps:.1} encoded={encoded_size} B keyframe={} capture_to_encode_callback={capture_to_encode_callback_ms:.2} ms enqueue={queue_ms:.2} ms ({}x{})",
                is_keyframe, self.width, self.height
            );
        }
        Ok(())
    }
}

unsafe extern "C" fn encoded_frame_callback(
    context: *mut c_void,
    capture_time_ns: u64,
    encode_status: i32,
    data: *const u8,
    data_length: usize,
    nal_length_size: u8,
    is_keyframe: bool,
    sps: *const u8,
    sps_length: usize,
    pps: *const u8,
    pps_length: usize,
) {
    if context.is_null() {
        return;
    }
    // SAFETY: The native bridge passes this pointer and borrowed buffers only while
    // the capture handle is alive; the owning Arc remains in `serve_video`.
    let state = unsafe { &*context.cast::<CaptureState>() };
    if encode_status != 0 {
        if state.running.load(Ordering::Acquire) && !state.shutdown.load(Ordering::Acquire) {
            state.fail(format!(
                "macOS capture/encode callback failed ({encode_status})"
            ));
        }
        return;
    }
    if data.is_null() || data_length == 0 {
        if state.running.load(Ordering::Acquire) && !state.shutdown.load(Ordering::Acquire) {
            state.report_dropped_frame();
        }
        return;
    }
    let data = unsafe { std::slice::from_raw_parts(data, data_length) };
    let sps = if sps.is_null() || sps_length == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(sps, sps_length) }
    };
    let pps = if pps.is_null() || pps_length == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(pps, pps_length) }
    };
    let result = catch_unwind(AssertUnwindSafe(|| {
        state.send_frame(
            capture_time_ns,
            data,
            usize::from(nal_length_size),
            is_keyframe,
            sps,
            pps,
        )
    }));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => state.fail(error),
        Err(_) => state.fail("Rust panic in VideoToolbox output callback"),
    }
}

unsafe extern "C" fn host_clock_callback(context: *mut c_void) -> u64 {
    if context.is_null() {
        return 0;
    }
    // SAFETY: The native bridge only calls this while the `CaptureState` Arc is alive.
    let state = unsafe { &*context.cast::<CaptureState>() };
    now_ns(&state.started_at)
}

fn native_error(buffer: &[i8], fallback: &str) -> io::Error {
    let message = unsafe { CStr::from_ptr(buffer.as_ptr()) }
        .to_str()
        .ok()
        .filter(|message| !message.is_empty())
        .unwrap_or(fallback);
    io::Error::other(message.to_string())
}

fn avcc_to_annex_b(data: &[u8], length_size: usize) -> Result<(Vec<u8>, bool), String> {
    if !(1..=4).contains(&length_size) {
        return Err(format!("unsupported H.264 NAL length size {length_size}"));
    }
    let mut output = Vec::with_capacity(data.len() + 32);
    let mut cursor = 0;
    let mut is_keyframe = false;
    while cursor < data.len() {
        let prefix_end = cursor
            .checked_add(length_size)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| "truncated H.264 AVCC length prefix".to_string())?;
        let nal_length = data[cursor..prefix_end]
            .iter()
            .fold(0_usize, |value, byte| (value << 8) | usize::from(*byte));
        if nal_length == 0 {
            return Err("H.264 access unit contains an empty NAL".to_string());
        }
        let nal_end = prefix_end
            .checked_add(nal_length)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| "truncated H.264 NAL unit".to_string())?;
        let nal = &data[prefix_end..nal_end];
        is_keyframe |= nal.first().is_some_and(|header| header & 0x1f == 5);
        output.extend_from_slice(&[0, 0, 0, 1]);
        output.extend_from_slice(nal);
        cursor = nal_end;
    }
    Ok((output, is_keyframe))
}
