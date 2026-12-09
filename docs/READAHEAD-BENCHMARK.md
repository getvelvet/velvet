# LAN read-ahead benchmark

Run the deterministic release benchmark from the repository root:

```sh
cargo build --release --locked -p velvet-brain --example readahead_bench
target/release/examples/readahead_bench
target/release/examples/readahead_bench --scored-only
```

## How the harness works

The simulator drives the production scheduler and ring on Tokio's paused single-thread clock. It supplies deterministic Range responses over 40 Mbps simulated sockets with per-request latency, a shared token bucket, and integer `Retry-After` responses. A held-out trace adds fixed-seed jitter, a seek, and a 28 Mbps recovery path.

Every trace checks delivered bytes against their absolute offset, verifies memory and socket caps, checks immediate reservation release when bodies drop, and asserts worker cancellation within one virtual second. The harness requires zero re-anchors across metadata probes and five clean re-anchors on the seek trace.

Stalls are episodes with at least 100 ms of accumulated playout delay; frontier wait comes from proxy telemetry; waste is the positive difference between origin and delivered bytes (including abandoned generations and hedge overlap). Each scored trace computes:

```text
1000 * stalls + frontier_wait_ms / 10
+ 50 * discarded_bytes / max(1, delivered_bytes)
+ 0.5 * peak_ram_mib + 200 * rate_limits_429
```

The headline score averages the five scored traces alongside total stalls, frontier wait, HTTP 429 count, byte-weighted waste, peak ring reservation, and mean active throughput.

## Scheduler guardrails

The production defaults balance stall avoidance against anti-ban safety on real debrid origins:

- **Runway & control:** `1.25 s` Auto runway window, `0.25` low watermark, `50 ms` control tick, `0.15` EWMA alpha.
- **Hedging & backoff:** `1200 ms` base hedge delay, urgent hedging gated on post-header stalls or `4×` observed TTFB after first byte, unconditional fan-out collapse on plain `503` responses, and 5 frontier retries.
- **Fairness:** per-provider worker and shared RAM limits with immediate share release on pause or eviction, and furthest-ahead displacement when capping memory.

## Reference release results

| Metric | Result |
| --- | ---: |
| `vbr_spike_85mbps_composite` | 16.11 |
| `straggler_socket_3s_composite` | 1042.51 |
| `rapid_seek_storm_5x_composite` | 119.35 |
| `mkv_cues_probe_midplay_composite` | 16.95 |
| `dual_tv_ram_cap_composite` | 23.47 |
| `composite` (5-trace average) | **243.68** |
| `stalls` | 1 |
| `frontier_wait_ms` | 630 ms |
| `waste_pct` | 21.14% |
| `peak_ram_mib` | 14.0 MiB |
| `sustained_mbps` | 37.06 Mbps |
| `rate_limits_429` | 0 |
| `holdout_composite` | 1434.34 |
