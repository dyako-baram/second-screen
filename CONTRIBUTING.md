# Contributing

Second Screen is developed as one repository containing the Android client, Tauri desktop app, and Rust host. The supported host in the current release line is macOS; Windows hosting and virtual-display extend mode are not implemented.

## Development checks

Run the checks relevant to a change before opening a pull request:

```sh
cd desktop
npm ci
npm audit --audit-level=high
npm run build
cd ..
cargo test --locked --manifest-path host/Cargo.toml
cargo test --locked --manifest-path desktop/src-tauri/Cargo.toml
./gradlew --no-daemon :android:app:testDebugUnitTest :android:app:assembleDebug
```

The host capture integration requires macOS, Screen Recording permission for the host helper, and a paired tablet. The Android unit tests do not replace testing on a physical device. See [the release checklist](docs/RELEASE.md) for the hardware, signing, privacy, latency, and input checks that remain manual.

## Changes and reports

- Keep frame pixels, pairing codes, certificates, private keys, and local network addresses out of commits and issue reports.
- Keep protocol changes synchronized between the Rust host and Kotlin client, and update `docs/PROTOCOL.md` when packet behavior changes.
- Do not describe Quartz tablet events as virtual HID pen input; see the documented [input limitations](README.md#tablet-input).
- Use the private process in [SECURITY.md](SECURITY.md) for vulnerabilities.
