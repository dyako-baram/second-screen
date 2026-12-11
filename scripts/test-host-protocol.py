#!/usr/bin/env python3
"""Loopback integration check for the Mac host's TLS and pairing protocol."""

from __future__ import annotations

import hashlib
import hmac
import select
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
HOST = ROOT / "host" / "target" / "release" / "pattern-host"
MAGIC = b"SDSP"
VERSION = 6
HEADER_SIZE = 32
MAX_PACKET_SIZE = 8 * 1024 * 1024
AUTH_DOMAIN = b"SecondScreen authenticated stream v1"
AUTH_CHALLENGE = 7
AUTH_PROOF = 8
AUTH_RESULT = 9
VIDEO_PORT = 24800
CLOCK_PORT = 24801
INPUT_PORT = 24802


def packet(sock: ssl.SSLSocket) -> tuple[int, bytes]:
    header = read_exact(sock, HEADER_SIZE)
    magic, version, kind, size, _sequence, _timestamp, generation = struct.unpack(
        ">4sHHIQQI", header
    )
    if magic != MAGIC or version != VERSION or generation != 1:
        raise AssertionError("host sent an invalid protocol header")
    if size > MAX_PACKET_SIZE:
        raise AssertionError("host sent an oversized packet")
    return kind, read_exact(sock, size)


def read_exact(sock: ssl.SSLSocket, size: int) -> bytes:
    result = bytearray()
    while len(result) < size:
        chunk = sock.recv(size - len(result))
        if not chunk:
            raise EOFError("host closed before completing a packet")
        result.extend(chunk)
    return bytes(result)


def send_packet(sock: ssl.SSLSocket, kind: int, payload: bytes = b"") -> None:
    header = struct.pack(
        ">4sHHIQQI", MAGIC, VERSION, kind, len(payload), 0, time.monotonic_ns(), 1
    )
    sock.sendall(header + payload)


def connect(port: int, source_ip: str = "127.0.0.1") -> ssl.SSLSocket:
    raw = socket.create_connection(
        ("127.0.0.1", port), timeout=3, source_address=(source_ip, 0)
    )
    raw.settimeout(5)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    # This test uses a throwaway host identity over loopback; production clients
    # verify the self-signed certificate fingerprint before sending protocol data.
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    return context.wrap_socket(raw, server_hostname="secondscreen.local")


def source_ip_available(source_ip: str) -> bool:
    probe = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        probe.bind((source_ip, 0))
        return True
    except OSError:
        return False
    finally:
        probe.close()


def authenticate(sock: ssl.SSLSocket, pairing_code: str, expected: int) -> None:
    kind, challenge = packet(sock)
    if kind != AUTH_CHALLENGE or len(challenge) != 32:
        raise AssertionError("host sent an invalid authentication challenge")
    proof = hmac.digest(
        pairing_code.encode("ascii"), AUTH_DOMAIN + challenge, hashlib.sha256
    )
    send_packet(sock, AUTH_PROOF, proof)
    kind, result = packet(sock)
    if kind != AUTH_RESULT or result != bytes([expected]):
        raise AssertionError("host returned the wrong authentication result")


def assert_ports_free() -> None:
    for port in (VIDEO_PORT, CLOCK_PORT, INPUT_PORT):
        probe = socket.socket()
        try:
            probe.bind(("127.0.0.1", port))
        except OSError as error:
            raise RuntimeError(
                f"port {port} is busy; stop the desktop host before this test"
            ) from error
        finally:
            probe.close()


def start_host(identity_dir: Path) -> tuple[subprocess.Popen[str], str]:
    process = subprocess.Popen(
        [str(HOST), "--identity-dir", str(identity_dir), "127.0.0.1"],
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        bufsize=1,
    )
    pairing_code: str | None = None
    ready = False
    deadline = time.monotonic() + 10
    assert process.stdout is not None
    while time.monotonic() < deadline:
        readable, _, _ = select.select([process.stdout], [], [], deadline - time.monotonic())
        if not readable:
            break
        line = process.stdout.readline()
        if not line and process.poll() is not None:
            break
        if "Tablet pairing code: " in line:
            pairing_code = line.split("Tablet pairing code: ", 1)[1].strip()
        if "Listening for video on" in line:
            ready = True
            break
    if not ready or pairing_code is None or len(pairing_code) != 12:
        process.terminate()
        process.wait(timeout=3)
        raise RuntimeError("host did not report a ready listener and generated identity")
    return process, pairing_code


def expect_auth_deadline(sock: ssl.SSLSocket, started_at: float) -> float:
    sock.settimeout(5)
    try:
        while sock.recv(1):
            pass
    except (ConnectionResetError, ssl.SSLError):
        pass
    elapsed = time.monotonic() - started_at
    if not 2.5 <= elapsed <= 4.5:
        raise AssertionError(f"stalled authentication ended after {elapsed:.2f}s")
    return elapsed


def main() -> int:
    if sys.platform != "darwin":
        raise RuntimeError("the host protocol integration test currently requires macOS")
    if not HOST.is_file():
        raise RuntimeError(f"missing {HOST}; build host/Cargo.toml in release mode first")
    assert_ports_free()

    with tempfile.TemporaryDirectory(prefix="secondscreen-protocol-test-") as directory:
        process, pairing_code = start_host(Path(directory))
        sockets: list[ssl.SSLSocket] = []
        try:
            video = connect(VIDEO_PORT)
            sockets.append(video)
            authenticate(video, pairing_code, 1)

            clock = connect(CLOCK_PORT)
            sockets.append(clock)
            authenticate(clock, pairing_code, 1)
            competing_clock = connect(CLOCK_PORT)
            sockets.append(competing_clock)
            authenticate(competing_clock, pairing_code, 2)
            competing_clock.close()

            cross_peer_tested = source_ip_available("127.0.0.2")
            if cross_peer_tested:
                second_peer_input = connect(INPUT_PORT, "127.0.0.2")
                sockets.append(second_peer_input)
                authenticate(second_peer_input, pairing_code, 2)
                second_peer_input.close()

            wrong_code = "000000000000" if pairing_code != "000000000000" else "111111111111"
            input_socket = connect(INPUT_PORT)
            sockets.append(input_socket)
            authenticate(input_socket, wrong_code, 0)
            input_socket.close()

            clock.close()
            time.sleep(0.2)
            clock_reconnected = connect(CLOCK_PORT)
            sockets.append(clock_reconnected)
            authenticate(clock_reconnected, pairing_code, 1)
            clock_reconnected.close()

            video.close()
            time.sleep(0.2)
            video_reconnected = connect(VIDEO_PORT)
            sockets.append(video_reconnected)
            authenticate(video_reconnected, pairing_code, 1)
            video_reconnected.close()
            time.sleep(0.2)

            started_at = time.monotonic()
            # A real tablet opens all three channels concurrently. All are
            # allowed from one peer; a fourth pending channel must be rejected.
            stalled = [
                connect(VIDEO_PORT),
                connect(CLOCK_PORT),
                connect(INPUT_PORT),
            ]
            sockets.extend(stalled)
            for client in stalled:
                kind, challenge = packet(client)
                if kind != AUTH_CHALLENGE or len(challenge) != 32:
                    raise AssertionError("stalled client did not receive a challenge")

            time.sleep(0.1)
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
            context.check_hostname = False
            context.verify_mode = ssl.CERT_NONE
            try:
                extra_raw = socket.create_connection(("127.0.0.1", VIDEO_PORT), timeout=3)
                extra_raw.settimeout(3)
                extra = context.wrap_socket(extra_raw, server_hostname="secondscreen.local")
            except (ConnectionResetError, ssl.SSLError, OSError):
                pass
            else:
                extra.close()
                raise AssertionError("fourth pending handshake from one peer exceeded its cap")

            elapsed = expect_auth_deadline(stalled[0], started_at)
            for client in stalled[1:]:
                client.settimeout(1)
                try:
                    client.recv(1)
                except (ConnectionResetError, ssl.SSLError):
                    pass
                client.close()

            print(
                "PASS: TLS v6 authentication, same-peer multi-channel access, "
                f"cross-peer session rejection {'checked' if cross_peer_tested else 'skipped (source alias unavailable)'}, "
                "wrong-proof rejection, reconnect, "
                f"per-peer pending-auth cap, and "
                f"{elapsed:.2f}s stalled-auth deadline"
            )
            return 0
        finally:
            for sock in sockets:
                try:
                    sock.close()
                except OSError:
                    pass
            process.terminate()
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=3)


if __name__ == "__main__":
    raise SystemExit(main())
