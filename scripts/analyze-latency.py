#!/usr/bin/env python3
"""Summarize Second Screen Android overlay samples from epoch-format Logcat."""

import argparse
import math
import re
import statistics
import sys
from collections import defaultdict
from pathlib import Path
from typing import Dict, List, Optional, Tuple


LOG_LINE = re.compile(
    r"^\s*(?P<epoch>\d+(?:\.\d+)?)\s+\d+\s+\d+\s+"
    r"(?:[VDIWEF]\s+SecondScreenMetrics|[VDIWEF]/SecondScreenMetrics):\s*"
    r"(?P<message>.*)$"
)
OVERLAY = re.compile(
    r"(?P<fps>\d+) rendered fps \((?P<receive_fps>\d+) rx\)"
    r"\s+·\s+(?P<refresh>\d+) Hz"
    r"\s+·\s+(?P<bitrate>\d+(?:\.\d+)?) Mbps"
    r"\s+·\s+dropped (?P<dropped>\d+)(?: \((?P<drop_percent>\d+\.\d+)%\))?"
    r"\s+·\s+(?P<basis>capture|send)→render (?P<host_render>syncing|clock uncertain|\d+ms)"
    r"\s+·\s+(?P=basis)→rx (?P<host_receive>syncing|clock uncertain|\d+ms)"
    r"\s+·\s+rx→render (?P<rx_render>—|\d+ms)"
    r".*?\s+RTT (?P<rtt>—|\d+ms)"
)


def parse_metric(value: str) -> Optional[float]:
    if value in {"syncing", "clock uncertain", "—"}:
        return None
    return float(value[:-2])


def percentile(values: List[float], percentage: float) -> float:
    ordered = sorted(values)
    index = max(0, math.ceil(percentage * len(ordered)) - 1)
    return ordered[index]


def summarize(values: List[float]) -> str:
    if not values:
        return "n=0"
    return (
        f"n={len(values)} p50={statistics.median(values):.1f} "
        f"p95={percentile(values, 0.95):.1f} max={max(values):.1f}"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path, help="Logcat file captured with -v epoch")
    parser.add_argument(
        "--require-ten-minutes",
        action="store_true",
        help="return failure when the samples span less than 600 seconds",
    )
    args = parser.parse_args()

    metrics: Dict[str, List[float]] = defaultdict(list)
    timestamps: List[float] = []
    drops: List[int] = []
    drop_percentages: List[float] = []
    source_counts: List[Tuple[float, int, int]] = []
    sample_count = 0
    clock_syncing_samples = 0
    clock_uncertain_samples = 0

    try:
        lines = args.log.open(encoding="utf-8", errors="replace")
    except OSError as error:
        print(f"cannot open {args.log}: {error}", file=sys.stderr)
        return 2

    with lines:
        for line in lines:
            log_match = LOG_LINE.match(line.rstrip("\n"))
            if not log_match:
                continue
            overlay = OVERLAY.search(log_match.group("message"))
            if not overlay:
                continue
            sample_count += 1
            timestamps.append(float(log_match.group("epoch")))
            fields = overlay.groupdict()
            if fields["host_render"] == "syncing" or fields["host_receive"] == "syncing":
                clock_syncing_samples += 1
            if fields["host_render"] == "clock uncertain" or fields["host_receive"] == "clock uncertain":
                clock_uncertain_samples += 1
            metrics["rendered_fps"].append(float(fields["fps"]))
            metrics["receive_fps"].append(float(fields["receive_fps"]))
            metrics["refresh_hz"].append(float(fields["refresh"]))
            metrics["bitrate_mbps"].append(float(fields["bitrate"]))
            drops.append(int(fields["dropped"]))
            if fields["drop_percent"] is not None:
                drop_percentages.append(float(fields["drop_percent"]))
            counters = re.search(
                r"counters received=(?P<received>\d+) gaps=(?P<gaps>\d+)",
                log_match.group("message"),
            )
            if counters:
                source_counts.append(
                    (
                        float(log_match.group("epoch")),
                        int(counters.group("received")),
                        int(counters.group("gaps")),
                    )
                )
            for name, key in (
                (f"{fields['basis']}_to_render_ms", "host_render"),
                (f"{fields['basis']}_to_receive_ms", "host_receive"),
                ("receive_to_render_ms", "rx_render"),
                ("clock_rtt_ms", "rtt"),
            ):
                value = parse_metric(fields[key])
                if value is not None:
                    metrics[name].append(value)

    if sample_count == 0:
        print("no SecondScreenMetrics overlay samples found", file=sys.stderr)
        return 1

    duration = timestamps[-1] - timestamps[0] if len(timestamps) > 1 else 0.0
    print(
        f"samples={sample_count} span_s={duration:.1f} "
        f"clock_syncing_samples={clock_syncing_samples} "
        f"clock_uncertain_samples={clock_uncertain_samples} "
        f"last_cumulative_source_drops={drops[-1]}"
    )
    duration_failed = args.require_ten_minutes and duration < 600.0
    if drop_percentages:
        print(f"last_cumulative_source_drop_percent={drop_percentages[-1]:.3f}")
    if len(source_counts) >= 2:
        start_received, start_gaps = source_counts[0][1:]
        end_received, end_gaps = source_counts[-1][1:]
        received_delta = end_received - start_received
        gap_delta = end_gaps - start_gaps
        if received_delta >= 0 and gap_delta >= 0:
            total_delta = received_delta + gap_delta
            if total_delta > 0:
                interval_drop_percent = gap_delta * 100.0 / total_delta
                print(
                    "measurement_source_gaps: "
                    f"received={received_delta} gaps={gap_delta} "
                    f"percent={interval_drop_percent:.3f}"
                )
        else:
            print("measurement_source_gaps: counters reset during the log interval")
    elif drop_percentages:
        print("measurement_source_gaps: exact interval count unavailable in legacy logs")
    for name in (
        "rendered_fps",
        "receive_fps",
        "refresh_hz",
        "bitrate_mbps",
        "capture_to_render_ms",
        "send_to_render_ms",
        "capture_to_receive_ms",
        "send_to_receive_ms",
        "receive_to_render_ms",
        "clock_rtt_ms",
    ):
        if name in metrics:
            print(f"{name}: {summarize(metrics[name])}")
    if duration_failed:
        print("FAIL: metric samples span less than ten minutes", file=sys.stderr)
        return 3
    print("Note: sequence-gap drops do not detect frames lost silently in MediaCodec or Surface presentation.")
    print("Compare these summaries with the release gates; this tool does not certify a release run.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
