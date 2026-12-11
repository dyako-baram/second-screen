#!/usr/bin/env python3
"""Smoke-test capture and H.264 encoding in the packaged macOS host."""

from __future__ import annotations

import argparse
import hashlib
import hmac
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_APP = (
    ROOT
    / "desktop/src-tauri/target/release/bundle/macos/Second Screen.app"
)
DEFAULT_IDENTITY = (
    Path.home()
    / "Library/Application Support/dev.secondscreen.desktop/tls"
)
AUTH_DOMAIN = b"SecondScreen authenticated stream v1"
PORTS = (24800, 24801, 24802)
MAGIC = b"SDSP"
VERSION = 6
HEADER_SIZE = 32
MAX_PACKET_SIZE = 8 * 1024 * 1024


def read_exact(stream: ssl.SSLSocket, size: int) -> bytes:
    result = bytearray()
    while len(result) < size:
        chunk = stream.recv(size - len(result))
        if not chunk:
            raise EOFError("host closed before completing a packet")
        result.extend(chunk)
    return bytes(result)


def read_packet(stream: ssl.SSLSocket) -> tuple[int, int, bytes]:
    header = read_exact(stream, HEADER_SIZE)
    magic, version, kind, size, _sequence, timestamp_ns, generation = struct.unpack(
        ">4sHHIQQI", header
    )
    if magic != MAGIC or version != VERSION or generation != 1:
        raise RuntimeError("host sent an invalid protocol header")
    if size > MAX_PACKET_SIZE:
        raise RuntimeError("host sent an oversized packet")
    return kind, timestamp_ns, read_exact(stream, size)


def write_packet(stream: ssl.SSLSocket, kind: int, payload: bytes = b"") -> None:
    header = struct.pack(
        ">4sHHIQQI", MAGIC, VERSION, kind, len(payload), 0, time.monotonic_ns(), 1
    )
    stream.sendall(header + payload)


def nal_types(data: bytes) -> set[int]:
    result: set[int] = set()
    index = 0
    while index + 3 < len(data):
        nal_start = None
        if data[index : index + 4] == b"\x00\x00\x00\x01":
            nal_start = index + 4
        elif data[index : index + 3] == b"\x00\x00\x01":
            nal_start = index + 3
        if nal_start is not None and nal_start < len(data):
            result.add(data[nal_start] & 0x1F)
            index = nal_start
        else:
            index += 1
    return result


def assert_ports_free() -> None:
    for port in PORTS:
        probe = socket.socket()
        try:
            probe.bind(("127.0.0.1", port))
        except OSError as error:
            raise RuntimeError(
                f"port {port} is busy; stop the desktop host before this check"
            ) from error
        finally:
            probe.close()


def main() -> int:
    if sys.platform != "darwin":
        raise RuntimeError("the packaged capture check requires macOS")

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app-bundle", type=Path, default=DEFAULT_APP)
    parser.add_argument("--identity-dir", type=Path, default=DEFAULT_IDENTITY)
    parser.add_argument("--frames", type=int, default=60)
    parser.add_argument("--timeout", type=float, default=12)
    args = parser.parse_args()
    if args.frames < 2 or args.timeout <= 0:
        raise ValueError("frames must be >= 2 and timeout must be positive")

    helper = (
        args.app_bundle
        / "Contents/Resources/Second Screen Host.app/Contents/MacOS/pattern-host"
    )
    identity = args.identity_dir
    certificate_path = identity / "host-certificate.der"
    pairing_key_path = identity / "pairing-key.bin"
    for required in (helper, certificate_path, pairing_key_path):
        if not required.is_file():
            raise FileNotFoundError(required)
    assert_ports_free()

    pairing_key = pairing_key_path.read_bytes()
    if len(pairing_key) != 12 or not pairing_key.isdigit():
        raise RuntimeError("host identity has an invalid pairing key")
    certificate_der = certificate_path.read_bytes()

    command = [
        str(helper),
        "--capture",
        "--managed",
        "--identity-dir",
        str(identity),
        "--max-width",
        "1280",
        "--max-height",
        "832",
        "--fps",
        "60",
        "--bitrate",
        "2500000",
        "127.0.0.1",
    ]
    with tempfile.TemporaryFile() as diagnostics:
        process = subprocess.Popen(
            command,
            stdin=subprocess.PIPE,
            stdout=subprocess.DEVNULL,
            stderr=diagnostics,
        )
        stream: ssl.SSLSocket | None = None
        try:
            context = ssl.create_default_context(ssl.Purpose.SERVER_AUTH)
            # The host certificate is deliberately a pinned, non-CA leaf. OpenSSL
            # rejects it as a trust root, so verify the TLS handshake first and
            # compare the exact certificate before sending any protocol data.
            context.check_hostname = False
            context.verify_mode = ssl.CERT_NONE
            raw = None
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    raise RuntimeError("packaged host exited before accepting a client")
                try:
                    raw = socket.create_connection(("127.0.0.1", 24800), timeout=0.4)
                    break
                except OSError:
                    time.sleep(0.1)
            if raw is None:
                raise RuntimeError("packaged host did not open its loopback listener")
            raw.settimeout(5)
            stream = context.wrap_socket(raw, server_hostname="secondscreen.local")
            if stream.getpeercert(binary_form=True) != certificate_der:
                raise RuntimeError("packaged host certificate does not match its identity")

            kind, _timestamp_ns, challenge = read_packet(stream)
            if kind != 7 or len(challenge) != 32:
                raise RuntimeError("host sent an invalid pairing challenge")
            proof = hmac.digest(
                pairing_key, AUTH_DOMAIN + challenge, hashlib.sha256
            )
            write_packet(stream, 8, proof)
            kind, _timestamp_ns, result = read_packet(stream)
            if kind != 9 or result != b"\x01":
                raise RuntimeError("packaged host rejected its paired loopback client")

            kind, _timestamp_ns, session = read_packet(stream)
            if kind != 1 or len(session) != 16:
                raise RuntimeError("capture session configuration is missing")
            width, height, fps, timestamp_basis = struct.unpack(">IIII", session)
            if not 0 < width <= 1280 or not 0 < height <= 832 or fps != 60:
                raise RuntimeError("host returned capture settings outside the requested limits")

            stream.settimeout(args.timeout)
            codec_config = b""
            frames: list[tuple[int, int]] = []
            deadline = time.monotonic() + args.timeout
            while time.monotonic() < deadline and len(frames) < args.frames:
                kind, timestamp_ns, payload = read_packet(stream)
                if kind == 2:
                    codec_config = payload
                elif kind == 3:
                    if not codec_config:
                        raise RuntimeError("video arrived before H.264 codec configuration")
                    if not frames and 5 not in nal_types(payload):
                        raise RuntimeError("first encoded frame was not an IDR keyframe")
                    frames.append((time.monotonic_ns(), timestamp_ns))
                else:
                    raise RuntimeError(f"unexpected capture packet type {kind}")

            if 7 not in nal_types(codec_config) or 8 not in nal_types(codec_config):
                raise RuntimeError("H.264 codec configuration did not contain SPS and PPS")
            if len(frames) < args.frames:
                raise RuntimeError(
                    f"received {len(frames)} of {args.frames} requested encoded frames"
                )
            span_seconds = (frames[-1][0] - frames[0][0]) / 1_000_000_000
            received_fps = (len(frames) - 1) / span_seconds if span_seconds > 0 else 0
            fingerprint = hashlib.sha256(certificate_der).hexdigest()[:12]
            print(
                f"PASS: packaged ScreenCaptureKit/VideoToolbox loopback; "
                f"{width}x{height} at {received_fps:.1f} received fps; "
                f"{len(frames)} frames, SPS/PPS, IDR, TLS pin, pairing, "
                f"timestamp basis {timestamp_basis}; host identity {fingerprint}; "
                "video was not saved"
            )
            return 0
        finally:
            if stream is not None:
                try:
                    stream.close()
                except OSError:
                    pass
            if process.poll() is None:
                if process.stdin is not None:
                    try:
                        process.stdin.write(b"STOP\n")
                        process.stdin.flush()
                    except BrokenPipeError:
                        pass
                try:
                    process.wait(timeout=6)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=2)
            if process.returncode not in (0, None):
                diagnostics.seek(0)
                error = diagnostics.read().decode("utf-8", "replace")[-1500:]
                raise RuntimeError(
                    f"packaged capture helper exited {process.returncode}: {error}"
                )


if __name__ == "__main__":
    raise SystemExit(main())
