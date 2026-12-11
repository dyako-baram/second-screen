# Second Screen

Second Screen is an MIT-licensed project that turns an Android device into a wireless second screen for a computer. This repository contains the native Android client and the Tauri desktop app and Rust streaming host together. The current working host targets macOS and mirrors its display using hardware H.264 encoding; the Android client decodes with MediaCodec, reports timing metrics, and supports initial touch and S Pen input forwarding.

The project is in early development. macOS mirroring to the Samsung Galaxy Tab S8+ has been exercised locally, but the measurements below are development samples rather than a latency guarantee. Windows hosting and virtual-display extend mode are not implemented. macOS pen events currently use synthetic Quartz events, not a virtual HID tablet, and compatibility with individual drawing applications is not yet validated. macOS packages are not notarized for public distribution. See the [release checklist](docs/RELEASE.md) before distributing builds.

## Repository layout

- `android/` — native Kotlin tablet client and MediaCodec playback
- `desktop/` — Tauri settings app and desktop packaging configuration
- `host/` — Rust networking, protocol, timing, and host process
- `assets/` — app artwork and the encoded test-pattern stream
- `docs/` — protocol, privacy, release, license, and benchmark notes
- `scripts/` — local build, install, packaging, and measurement helpers

The project is distributed under the [MIT License](LICENSE).

Changes are checked by the [GitHub Actions CI workflow](.github/workflows/ci.yml). See [CONTRIBUTING.md](CONTRIBUTING.md) for local build and test commands and [SECURITY.md](SECURITY.md) for private vulnerability reports.

The Tauri app manages the Rust host as a child process and sends it a graceful stop command. The host closes active streams so input cleanup can release a held pointer or S Pen button; the desktop waits up to five seconds before a forced-stop fallback. The host's macOS capture bridge is Objective-C around public ScreenCaptureKit, VideoToolbox, and CoreGraphics APIs; Rust owns networking, TLS, protocol, timestamps, and packetization. This uses Xcode Command Line Tools and does not require full Xcode. Windows is a separate, not-yet-implemented host.

The Android client is native Kotlin and calls Android's `MediaCodec` API directly. C++ through the NDK would still have to call the same platform codec API, and profiling has not shown a pixel-processing hot path that benefits from native code, so the Android pipeline currently has no NDK layer.

## Requirements

- Rust stable
- JDK 17
- Android SDK with platform 36 and build tools 36 or newer
- Node.js and npm (compatible with Vite 7)
- ADB connected to the Galaxy Tab S8+
- macOS capture: Apple Xcode Command Line Tools and macOS 12.3 or newer
- FFmpeg only if regenerating the committed test stream

## Run the desktop app over Wi-Fi

The desktop app starts the live mirror host and exposes its running state, tablet connection state, capture rate, resolution cap, frame-rate target, and bitrate. The tablet and Mac must be on the same local network.

```sh
cd desktop
npm ci
npm run tauri dev
```

Build and install the Android client over the already-connected ADB session without setting up ADB reverse:

```sh
cd ..
./scripts/install-tablet.sh --no-reverse
```

In the desktop app, leave **Discover over Wi-Fi** enabled and click **Start mirroring**. The tablet discovers the host with mDNS and streams over the local network. The web page opened outside Tauri is only a visual preview; its host controls are disabled. The UI currently offers 60, 90, and 120 fps targets, but the stream is limited by the Mac display's actual update rate and by encoder/client performance. The Tab S8+ requests its highest reported Android display mode when the client opens; its refresh-rate readback appears in the tablet overlay.

To create a local macOS bundle, build the host and then the Tauri app from the repository root:

```sh
MACOSX_DEPLOYMENT_TARGET=12.3 cargo build --release --manifest-path host/Cargo.toml
./scripts/package-macos-host.sh
cd desktop
npm run build:macos
```

The macOS script re-signs the completed bundle with an ad-hoc development signature after resources are embedded, verifies its seal, and creates a local-only DMG from that signed app. This gives TCC a valid code identity for the Screen Recording grant, but the identity changes when the app is rebuilt. The app is not notarized. Public distribution needs a stable Developer ID signature and notarization; see [the release checklist](docs/RELEASE.md).

## Run the test pattern

In one terminal, start the host:

```sh
cargo run --manifest-path host/Cargo.toml -- --identity-dir "$HOME/Library/Application Support/SecondScreenDev"
```

In another terminal, build, reverse both local ports, install, and launch the Android client:

```sh
./scripts/install-tablet.sh
```

The host prints a SHA-256 fingerprint and pairing code to the terminal. Compare the tablet prompt's fingerprint with the terminal value before entering the 12-digit code. The app requests the highest Android display mode reported by the tablet and reads back the active refresh rate. Its overlay shows rendered fps, active refresh rate, estimated host-send-to-Surface-render delay after clock synchronization, receive-to-render delay split into input wait, decode, and Surface presentation, clock-probe RTT, and decoder name. The delay estimate is for the test stream's host send time. It is not a captured-desktop-to-photon measurement. The frame-render callback is a useful proxy, not a photodiode measurement of panel scanout.

When Android backgrounds the display client, it disconnects the video, clock, and input sockets and releases its mDNS multicast lock and stream low-latency Wi-Fi lock. Returning to the app starts discovery, reacquires the lock, and reconnects to the host. On Android 10 and later, a foreground stream requests `WifiManager.WIFI_MODE_FULL_LOW_LATENCY`; Android documents possible battery, throughput, scanning, and roaming tradeoffs, and this request does not guarantee lower end-to-end delay ([WifiManager](https://developer.android.com/reference/android/net/wifi/WifiManager#WIFI_MODE_FULL_LOW_LATENCY), [WifiLock](https://developer.android.com/reference/android/net/wifi/WifiManager.WifiLock)).

The app also logs a compact sample every two seconds. Read it without transferring screenshots over the ADB link:

```sh
adb logcat -s SecondScreenMetrics:I
```

For a release latency run, save timestamped samples for one continuous session, stop logging after ten minutes, then summarize the percentiles:

```sh
adb logcat -v epoch -s SecondScreenMetrics:I > tablet-metrics.log
python3 scripts/analyze-latency.py tablet-metrics.log --require-ten-minutes
```

The analyzer reports the observed sample span and p50/p95/max for timing, FPS, bitrate, RTT, and source-frame drop percentage. It counts samples without a clock estimate and samples where clock-corrected delay was negative; uncertain values are excluded from delay percentiles instead of being clamped to zero. It does not measure glass-to-glass or pen-to-ink latency, and sequence-gap counts do not detect silent Android decoder drops.

The host caps its TCP send buffer at 64 KiB and logs long frame writes. This makes backlog visible and limits one source of hidden latency, though ADB's own transport buffers are outside the app's control.

By default, the host listens on loopback ports 24800–24802. To enable direct local-network streaming and mDNS discovery, pass `--wifi`; the host then binds to all interfaces and advertises video, clock, and input ports. The Android app discovers the host automatically. The Mac and tablet must be on the same Wi-Fi network, and the macOS firewall may ask to allow incoming connections:

```sh
cargo run --manifest-path host/Cargo.toml -- --capture --wifi --identity-dir "$HOME/Library/Application Support/SecondScreenDev"
```

Without `--wifi`, use ADB reverse. The Android installer maps ports 24800–24802 by default; `--no-reverse` skips those mappings for direct Wi-Fi use.

To use a different bind address in pattern mode, pass the stream path and address:

```sh
cargo run --manifest-path host/Cargo.toml -- assets/test-pattern.h264 127.0.0.1 --identity-dir "$HOME/Library/Application Support/SecondScreenDev"
```

## Run the macOS mirror

To run the host from a terminal without the settings app:

```sh
cargo run --manifest-path host/Cargo.toml -- --capture --identity-dir "$HOME/Library/Application Support/SecondScreenDev"
```

In another terminal, install/relaunch the Android client over the current ADB connection:

```sh
./scripts/install-tablet.sh --no-reverse
```

The Mac host mirrors the primary display, scales it to fit within 960×624 by default, requests ScreenCaptureKit's bi-planar 4:2:0 output, and requires VideoToolbox hardware H.264. It sets real-time encoding, disables frame reordering, limits compressor delay when supported, targets 2.5 Mbps, and requests a keyframe every second. The desktop UI can request 60, 90, or 120 fps, but the actual source display and encoder determine the delivered rate; the MacBook Air's built-in panel is a 60 Hz source. The 960×624 default prioritizes smoothness on the tested Tab S8+; raise the resolution cap to trade frame rate for detail.

The package contains a separately identified **Second Screen Host.app** helper for the Rust capture process. Allow both **Second Screen.app** and **Second Screen Host.app** under **System Settings → Privacy & Security → Screen & System Audio Recording**, then restart the app. On macOS 15 and later, allow **Second Screen Host** under **System Settings → Privacy & Security → Local Network** when prompted; the app declares its `_secondscreen._tcp` Bonjour service and why it needs local network access. The local development bundle is ad-hoc signed and not notarized, so macOS may show stale permission after a rebuild. Public distribution still needs stable Developer ID signing and notarization; see [the release checklist](docs/RELEASE.md). The implementation uses public ScreenCaptureKit APIs and does not call private display APIs. See [Apple's ScreenCaptureKit capture guide](https://developer.apple.com/documentation/ScreenCaptureKit/capturing-screen-content-in-macos) and [VideoToolbox compression API](https://developer.apple.com/documentation/videotoolbox/vtcompression-session-api-collection).

The current Mac encoder rejects VideoToolbox constant-bitrate mode (`-12900`), so the host uses the configured average-bitrate target. Actual output rate must be measured during low- and high-motion scenes; this fallback is not a hard bitrate cap. ScreenCaptureKit and encoder errors now end the stream so the tablet can reconnect, and VideoToolbox frame drops are counted in the host log.

## Pairing and network security

Every video, clock, and input socket requires TLS 1.2 or 1.3. The Mac creates a persistent ECDSA host certificate and a random 12-digit pairing code in the Tauri application-data directory. Its TLS private key and pairing key are stored in owner-only files. The Android client accepts a self-signed host certificate only after the user compares its SHA-256 fingerprint with the value shown by the Mac app. It then proves knowledge of the pairing code with an HMAC challenge on every socket. Android encrypts the saved code with AES-GCM and an Android Keystore key; failed pairing attempts are limited to one per second across the host. mDNS is discovery only and does not authorize a connection.

On first connection, compare the complete fingerprint shown on the tablet with the Mac value before entering the code. Rotating the code while the host is stopped revokes the tablet's existing authorization; the tablet will ask for the new code on its next connection. The Android app disables cleartext traffic and excludes pairing data from Android backup. The host binds to loopback unless **Discover over Wi-Fi** is enabled.

This release supports one paired tablet at a time. Pairing is trust-on-first-use: a user who approves the wrong fingerprint can trust a malicious host. Keep the pairing code private and pair on a network you control. Multi-tablet credentials and QR onboarding are later work.

### Extend mode status

Extend mode stays disabled. macOS does not provide this app a public API for creating a software virtual display. The available open-source implementations found during research use private `CGVirtualDisplay` APIs, which can break across macOS releases and are unsuitable for the public MIT build. Apple's DriverKit route would require an Apple-granted entitlement and a separately signed system extension; that is not a drop-in app-only option. The first release target remains mirroring. See the [virtualdisplay project's API and compatibility notes](https://github.com/go-macos/virtualdisplay#-this-is-private-coregraphics-api) and [Apple DriverKit documentation](https://developer.apple.com/documentation/driverkit).

## Measurements

Frame packets carry a monotonic host timestamp and the session configuration identifies what that timestamp means. The test-pattern sender uses packet-send time; live macOS mirroring uses the ScreenCaptureKit sample callback time, taken immediately before VideoToolbox encoding. The Android overlay labels the resulting measurement `send→render` or `capture→render` and ends it at the Android Surface render callback after clock synchronization. Capture-to-render includes host encoding, transport, Android decode, and Surface presentation, but excludes time before the ScreenCaptureKit callback and physical panel scanout. `capture→rx`, `capture→render`, and the `rx→render` input/decode/surface breakdown now use the same rendered frame; the three client stages sum to `rx→render` within integer-millisecond rounding.

The overlay's dropped-frame count and percentage use gaps in the video sequence. The macOS host advances that sequence when VideoToolbox reports a dropped capture frame, so those encoder drops are visible on the tablet. The count does not include frames a MediaCodec decoder might fail to render without a source-sequence gap.

On the earlier wireless ADB live-mirror session, the tablet reported a 120 Hz active display mode while the host and client each measured a median 57 fps. Across 110 overlay samples, `capture→render` measured 40 ms median, 166 ms p95, and 242 ms maximum. These are callback-to-callback measurements, not glass-to-glass latency. This baseline predates TLS and Tauri host controls and is not a measurement of a wired link.

On the MacBook Air M4 direct Wi-Fi Tauri run on 2026-11-22, the host captured at 57–58 fps from the 60 Hz panel while the Tab S8+ stayed at 120 Hz and rendered 50–60 fps. The sampled `capture→render` values ranged from 32 to 126 ms, with most stabilized snapshots around 33–44 ms; clock-probe RTT settled near 5 ms. Sampled logs reported zero dropped frames. Occasional spikes remain, so this is an initial live-mirror baseline rather than a latency guarantee.

After fixing per-frame metric correlation and the Android discovery-thread UI crash, the 2026-11-23 direct Wi-Fi run rendered 54–67 fps at 120 Hz over ten two-second overlay samples. `capture→render` ranged from 39 to 74 ms, RTT stayed near 6 ms, and sampled dropped-frame counts remained zero. Host diagnostics showed some video socket writes taking 57–96 ms; transport backpressure is a candidate contributor to the remaining jitter, but needs a longer run to confirm. Those values predate TLS and pairing. A new long-run latency and pen-to-ink benchmark remains a release gate; the existing samples are too few to support a p95 claim.

## Regenerate the AVC pattern

The checked-in elementary stream is 1280×720 with 120 access units, repeated at 60 fps by the host. Its 2 Mbps target keeps the wireless ADB development path from being dominated by test content. Regenerate it with FFmpeg and libx264:

```sh
mkdir -p assets
ffmpeg -hide_banner -loglevel error \
  -f lavfi -i 'testsrc2=size=1280x720:rate=60' -frames:v 120 -an \
  -c:v libx264 -preset ultrafast -tune zerolatency \
  -b:v 2M -maxrate 2M -bufsize 100k \
  -x264-params 'aud=1:repeat-headers=1:keyint=60:min-keyint=60:scenecut=0:bframes=0' \
  -f h264 -y assets/test-pattern.h264
```

The checked-in sample stream remains software-encoded offline and is useful for isolating Android decode and rendering. Live mirroring exercises ScreenCaptureKit and VideoToolbox on macOS.

## Tablet input

The tablet sends binary pointer events on port 24802. Single-finger contact maps to a host mouse pointer; S Pen contact carries pressure, tilt, stylus buttons, and eraser tool type as Quartz tablet-point fields. The initial fixed button mapping sends the primary S Pen barrel button as right-click and the secondary as middle-click. Two-finger pinch and rotation transform the displayed image locally. **Lock** asks Android to hold the activity orientation on phones; on Android 16 large screens, it keeps the video orientation fixed while the app interface continues rotating with the device. **Reset view** restores the fitted image.

macOS event posting requires Accessibility permission for the bundled **Second Screen Host.app** helper. The host uses public Quartz mouse events with tablet-point metadata and tablet-proximity events that identify the pen or eraser end. This is synthetic Quartz input, not a virtual HID tablet, and individual applications may ignore or reinterpret pressure, tilt, eraser type, and buttons; Krita, Photoshop, and Blender behavior has not been validated. Apple documents the tablet fields in [CGEventField](https://developer.apple.com/documentation/coregraphics/cgeventfield), the proximity event in [CGEventType](https://developer.apple.com/documentation/coregraphics/cgeventtype/tabletproximity), and pen/eraser types in [NSEvent.PointingDeviceType](https://developer.apple.com/documentation/appkit/nsevent/pointingdevicetype-swift.enum).

The macOS SDK also exposes the public `IOHIDUserDeviceCreateWithProperties` API, but its `IOHIDUserDevice.h` contract requires Apple's `com.apple.developer.hid.virtual.device` entitlement to create a virtual HID device. This project does not have that entitlement. A real system-wide tablet path therefore remains blocked on Apple's approval and a digitizer-device prototype; the current Quartz path must not be described as real HID pen input.

## Protocol v6

Each TLS-encrypted stream uses a 32-byte big-endian header with magic `SDSP`, version, type, payload length, sequence number, sender monotonic timestamp, and stream generation. Protocol v6 requires a per-connection HMAC challenge before video, clock data, or input is served; v1 through v5 are rejected. Session configuration declares whether frame timestamps refer to packet send or the ScreenCaptureKit capture callback. The video connection carries session configuration, codec configuration, and complete H.264 access units. The clock connection carries clock probes and keyframe requests. The input connection carries pointer packets with normalized coordinates, tool, phase, button mask, pressure, and tilt. Payload sizes are bounded on both ends. Version 5 adds the authenticated busy response and bounded pending-auth admission. Version 6 allows one authenticated source IP to own the video, clock, and input channels together, preventing different peers from splitting one tablet session. The keyframe request was introduced in v4.

