# Stream protocol v6

All integer fields are unsigned, big-endian, and fixed width unless stated otherwise. Every packet starts with a 32-byte header:

| Offset | Size | Field |
| --- | ---: | --- |
| 0 | 4 | ASCII magic `SDSP` |
| 4 | 2 | protocol version, exactly `6` |
| 6 | 2 | packet type |
| 8 | 4 | payload length, maximum 8 MiB |
| 12 | 8 | packet sequence |
| 20 | 8 | monotonic timestamp in nanoseconds |
| 28 | 4 | stream generation, currently `1` |

The header is followed immediately by the payload. A TCP socket carries one packet stream; TLS records do not define packet boundaries. Video uses a dedicated socket on port 24800, clock/control uses 24801, and input uses 24802. All three sockets require TLS 1.2 or TLS 1.3 and the same per-host pairing proof.

## Packet types

| Type | Name | Direction | Payload |
| ---: | --- | --- | --- |
| 1 | `SESSION_CONFIG` | host → tablet | Four `u32` values: width, height, capture target fps, timestamp basis (`0` packet-send time, `1` capture callback time). |
| 2 | `CODEC_CONFIG` | host → tablet | H.264 Annex-B codec data containing SPS/PPS. |
| 3 | `VIDEO_FRAME` | host → tablet | H.264 Annex-B access unit. Sequence gaps indicate a frame was not delivered; the macOS host advances the sequence for VideoToolbox-dropped frames so the tablet overlay can count them. |
| 4 | `PING` | tablet → host | Empty payload; header timestamp is tablet monotonic send time. |
| 5 | `PONG` | host → tablet | Header sequence echoes the `PING`; payload is three `u64` values: the exact echoed tablet timestamp, host receive time, host send time. A client treats an unexpected sequence or timestamp as a broken control stream. |
| 6 | `INPUT_EVENT` | tablet → host | Versioned 32-byte input record described below. |
| 7 | `AUTH_CHALLENGE` | host → tablet | 32 fresh random bytes. |
| 8 | `AUTH_PROOF` | tablet → host | 32-byte HMAC-SHA256 over the challenge. |
| 9 | `AUTH_RESULT` | host → tablet | One byte: `1` accepted, `0` pairing proof rejected, `2` another authenticated peer owns the host session or this peer already owns this channel. |
| 10 | `REQUEST_KEYFRAME` | tablet → host, clock socket | Empty payload. The host requests an IDR frame from VideoToolbox or advances the test stream to its next IDR. No response packet is sent. |

The HMAC key is the 12-digit pairing code. Both peers compute HMAC-SHA256 over the exact ASCII domain string `SecondScreen authenticated stream v1`, followed by the 32-byte challenge. The host issues a separate challenge on each TLS socket. The tablet first pins the self-signed certificate's SHA-256 fingerprint after the user compares it with the Mac display. The host allows at most four unauthenticated handshakes globally and three from one source IP, and closes each after a three-second absolute deadline. Three per-peer slots allow the tablet's video, clock, and input channels to authenticate concurrently. After a valid proof, the first source IP owns the active session; that peer may claim one video, one clock, and one input channel. Other source IPs receive busy until all channels from the active peer disconnect.

An input payload contains: `u8` record version (`1`), `u8` tool (`0` finger/mouse, `1` stylus, `2` eraser), `u8` phase (`0` hover, `1` down, `2` move, `3` up, `4` cancel, `5` hover exit), one reserved zero byte, `u32` buttons, five IEEE-754 `f32` values (normalized x, normalized y, pressure, tilt x, tilt y), then `u32` pointer ID. All multibyte values use network byte order. Coordinates and pressure are in `0..=1`; tilt values are in `-1..=1`. Button bits are: bit 0 pen-tip/contact, bit 1 primary barrel, bit 2 secondary barrel, and bit 3 eraser state. Bit 0 must be set for phase 1, reflects current tip state for phase 2, and must be cleared for phases 0, 3, 4, and 5. On macOS the initial mapping sends the primary barrel as a right mouse button and the secondary as a middle mouse button; it remains synthetic Quartz input, not a virtual HID tablet.

## Discovery

The host advertises `_secondscreen._tcp.local.` using mDNS. TXT properties include protocol version `6`, clock port `24801`, and input port `24802`. Discovery is not an authorization mechanism; each TCP connection must complete TLS and pairing authentication.

Protocol changes that alter packet fields, message behavior, or authentication require a version increment and coordinated host/client release. Type 10 adds the keyframe request over the existing clock/control socket and is part of v4; v5 adds a busy authentication result and bounded authentication slots; v6 adds shared peer ownership across the three channels.
