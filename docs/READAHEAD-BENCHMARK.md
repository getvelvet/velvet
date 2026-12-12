# LAN read-ahead benchmark

## Single-response buffering

Brain defaults to `off`. To try smoothing short CDN dips on a direct LAN TV, set the following in `velvet.toml` and restart Brain.

```toml
[playback.readahead]
mode = "buffer"
```

Set `mode = "off"` to revert. The environment wins over the file, so unset `VELVET_LAN_READAHEAD` or set it to `off` when reverting. `VELVET_LAN_IGNITION=off` disables the entire LAN route. Check the effective mode, source and limits with `velvet-brain doctor --json`. Only the separate `auto` and `on` modes allow parallel Range workers.

Ignition still forwards the first bytes as they land. On the ordinary continuation or a direct seek, Brain can keep reading the **same response** when the LAN writer backs up. It makes no smoothing requests. Ignition, MKV Cues, client probes and real seeks can still generate their usual requests. A new main request retires its predecessor. HEAD, suffix ranges, bounded reads up to 2 MiB and known Cues bypass the reserve.

- Brain aims for 10 seconds of additional contiguous media. It estimates the file average from a validated `206` total and the matching TV's timeline duration, or uses a known bitrate. It ignores LAN refill speed. With no credible rate it targets 16 MiB.
- Fresh reports of a mid-play wait while loading with at most 1.5 seconds playable raise the target to 15 seconds for 30 seconds. A pause stops speculative reads. A missing or stale heartbeat loses its influence after 4 seconds while playing or 12 seconds while paused. A smaller target drains naturally.
- The existing limits default to 64 MiB per stream, 192 MiB total and two admitted streams. Both readers use the same accounting. The sequential reserve charges 64 KiB blocks through delivery and respects the parallel reader's protected memory. Pressure limits the achievable target. Demand can always use the ordinary relay. TV memory targets are unchanged.
- Without LAN drain, new speculative reads stop after 5 seconds. At 60 seconds Brain releases the idle reserve and upstream response. A player resuming after eviction may need a fresh range. The capability stays valid.

### Reading the signals

The existing Android `device_state` heartbeat optionally includes `telemetry.buffer`. Match the registered TV and `now_playing.playback_id`. `buffered_ms` is the time left in this item from the current position. Null means unknown. `started`, `loading`, `rebuffering`, cumulative `rebuffer_count` and `rebuffer_ms` separate mid-play waits from startup, pauses and seeks. `seek_recovery_ms` measures the current or last seek until READY, with `seek_recovery` true while it is in progress. An empty, loading TV with rising waits suggests starvation. Rising `dropped_frames` or a decoder `last_error` with plenty buffered suggests a rendering or codec problem.

The protected `GET /api/v1/streams/lan/telemetry` reports aggregate `reserve_target_bytes`, `buffered_bytes_ahead`, `reserved_bytes`, `peak_reserved_bytes` and `discarded_bytes`. The target can exceed available RAM. Reserved bytes include blocks still held by the HTTP sender. Discarded bytes count queued data and partial frames abandoned before handoff to that sender. Normal transport buffers and the existing ignition cache are separate from read-ahead accounting.

## Reproducing the measurements

Run the deterministic release benchmark from the repository root. The full run includes both readers.

```sh
cargo build --release --locked -p velvet-brain --example readahead_bench
target/release/examples/readahead_bench
target/release/examples/readahead_bench --buffer-only
target/release/examples/readahead_bench --scored-only
```

### Finite TV results

`--buffer-only` runs the production sequential relay on a paused Tokio clock, checks every delivered byte and compares the default with `buffer`. Each TV consumes 25 Mbps with a 40 MiB cap (13.42 seconds), 42 ms initial threshold, 350 ms seek threshold and 3 seconds to recover from underflow. The simulated origin supplies 50 Mbps for 26 seconds before the dips. It earns no transfer credit while blocked. The cluster runs at 1, 5 and 9 Mbps for 8, 7 and 5 seconds respectively, separated by one second at 40 Mbps.

Wait includes recovery. Minimum playable time is on the TV after the first dip begins. Peak RAM is the aggregate read-ahead reservation in `buffer` mode. The default reserves zero. Waste is origin data that never reached the simulated TV before the trace ended or a seek cancelled the old response. The two viewers compete for Brain RAM and each sees the same per-response bandwidth trace.

| Trace | Wait off → buffer (s) | Minimum off → buffer (s) | Peak MiB | Waste off → buffer (MiB) | Requests / peak in flight |
| --- | ---: | ---: | ---: | ---: | ---: |
| One 8 s dip to 1 Mbps | 0 → 0 | 5.83 → 13.39 | 30.06 | 0 → 7.20 | 1 / 1 |
| Cluster | 3.78 → 0 | 0 → 8.20 | 30.06 | 0 → 2.36 | 1 / 1 |
| Cluster, no heartbeat | 3.78 → 0 | 0 → 3.58 | 16.25 | 0 → 0 | 1 / 1 |
| Cluster, reports only at 8–16 s | 3.78 → 0 | 0 → 3.58 | 19.69 | 0 → 0 | 1 / 1 |
| Dip 2 s after a seek | 7.14 → 7.14 | 0.01 → 0.01 | 30.06 | 0.24 → 30.00 | 2 / 1 |
| 50 s at 9 Mbps | 19.57 → 8.63 | 0 → 0 | 30.06 | 0 → 0 | 1 / 1 |
| Cluster, two viewers sharing 32 MiB | 3.78 → 0 each | 0 → 2.14 each | 24.00 | 0 → 0 | 2 / 2 |
| Cancel at 26 s | 0 → 0 | — | 30.06 | 0.24 → 30.00 | 1 / 1 |

Both modes produced the same request counts, 35 ms first byte and 60 ms initial playout in the model. These timings start at the continuation request and exclude TV decoding. The separate `readahead::tests::buffer_lan` loopback tests hold back the rest of ignition until the first bytes arrive and check the complete response across one ignition request and one continuation.

A full TV absorbed a single dip on its own. The reserve helped when dips clustered. It had no time to refill after the seek (2.15 seconds on the TV). On the sustained slow link, the target rose from 29.80 to 44.70 MiB but the origin could never fill it. Stalls fell from three to two.

Real-TV validation is pending. Before considering a default change, compare start, seek, pause/resume, mid-play waits, dropped frames and memory on low-RAM Fire TV and Chromecast hardware with the same media and network traces.

## Parallel-range harness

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
