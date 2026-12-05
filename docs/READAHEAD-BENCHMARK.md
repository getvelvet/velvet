# LAN read-ahead benchmark

Run the release example from the repository root.

```sh
cargo build --release --locked -p velvet-brain --example readahead_bench
target/release/examples/readahead_bench
target/release/examples/readahead_bench --scored-only
```

The simulator drives the production scheduler and ring on Tokio's paused
single-thread clock. It supplies deterministic Range responses over 40 Mbps
simulated sockets, with per-request latency, a shared token bucket, and
integer `Retry-After` responses. The held-out trace adds fixed-seed jitter, a
seek, and a 28 Mbps recovery path. Reads check every delivered byte against
its absolute offset. Each trace verifies the memory and socket caps, immediate
reservation release when its bodies drop, and worker cancellation within one
virtual second.

Stalls are episodes with at least 100 ms of accumulated playout delay.
Frontier wait comes from the proxy's own wait telemetry. Waste is the positive
difference between origin and delivered bytes, including abandoned generations
and hedge overlap. The composite for each scored trace is

```text
1000 * stalls + frontier_wait_ms / 10
+ 50 * discarded_bytes / max(1, delivered_bytes)
+ 0.5 * peak_ram_mib + 200 * rate_limits_429
```

The score averages the five composites. The summary also reports total stalls, frontier wait, and 429 responses,
byte-weighted waste, the largest ring reservation peak, and mean trace
throughput during active reads. Startup delay counts toward active read time.

The frozen baseline is commit `601cc67`. Use `--baseline` with its release
binary to measure the old bounded EOF behavior. The player reconnects after
the misclassified probe, which accounts for two reanchors. The final harness
requires zero reanchors for the four metadata probes and five successful
reanchors for the seek trace at one admitted stream.

## Experiments

| Candidate | Scored composite | Result |
| --- | ---: | --- |
| Original scheduler | 845.143586 | Frozen baseline |
| EOF classification, active waiting, discarded-byte accounting, slot-local retries | 834.531135 | Kept |
| Fetch-start and runway-aware hedging, original 2500 ms base | 784.631135 | Mechanism kept |
| 400 ms base hedge delay | 579.097385 | Kept |
| 250 ms post-seek speculative settling | 568.719490 | Kept |
| Per-provider worker shares and shared RAM limits | 353.090740 | Kept |
| Rate-limited Auto scaling and a two-second runway target | 297.141529 | Scaling kept |
| First knob sweep | 295.808196 | Kept the 0.25 low watermark |
| One-second runway target | 240.743188 | Kept |
| Second knob sweep | 238.643188 | Kept a 50 ms control tick and 0.15 EWMA alpha |
| Adversarial review hardening (`hedge_delay_ms=1200`, TTFB-floored urgent hedging, unconditional plain-503 collapse, pause-time share release, 5-retry frontier budget, 1.25 s Auto runway cushion, furthest-ahead displacement) | 243.676866 | Kept (eliminates cold-seek hedge & plain-503 risks; improves holdout) |

Each of the two one-factor sweeps evaluated 49 scored configurations, including
its control. It covered chunk sizes of 256, 512, 1024, and 2048 KiB, low and high
watermarks from 0.25–0.65 and 0.60–0.90, scale-down hold from 1500–8000 ms,
EWMA alpha from 0.15–0.55, tick from 50–300 ms, base hedge delay from
150–3000 ms, cooldown multiplier from 1.5–5.0, Auto bitrate threshold from
15–45 Mbps, stream cap from 24–96 MiB, and pause threshold from 2–10 seconds.

The 256 and 512 KiB chunks opened the dual-TV session rate-limit circuit before
playback could finish. The 2048 KiB chunk raised the scored composite to
653.033341 with the one-second window. A bitrate-prior gate on early fan-out
raised the two-second controller's score to 297.141529. The shorter Auto
window took away the dual-TV origin's 429. While 1.0 s scored slightly lower on
the clean 25 ms TTFB simulator (`238.64`), adversarial review noted that sitting
at the bottom edge of the sweep leaves only ~1 s of jitter cushion at 85 Mbps
and that a fixed 400 ms base hedge delay with unguarded pre-header urgent
hedging risks premature duplicate requests on slower real-world debrid origins
(200–800 ms cold TTFB). Raising `AUTO_WINDOW_S` to `1.25 s`, restoring a safe
`1200 ms` base hedge delay, gating urgent hedging on post-header stalls or
`4× observed TTFB` after first byte, unconditionally collapsing fan-out on
plain `503` responses, releasing provider/RAM fair-share on pause/eviction, and
extending frontier retries to 5 trades ~5 points of synthetic score (`243.68`)
for real-world anti-ban safety and a slightly better held-out score (`1434.34`).

The final straggler trace has one 103 ms underrun during the first MiB at
60 Mbps. The first socket delivers at 40 Mbps. A diagnostic run located that
underrun before the injected stall at 4 MiB. The scored runs measure behavior
under the scripted origin and demand; the held-out trace drops 7.1% (vs 71.2%
on the scored suite) largely because its forced 2 s `Retry-After` imposes an
unavoidable ~1220-point stall+wait floor regardless of scheduler policy.

## Release results

Repeated release runs produced identical stdout within each revision. Each
metric had the same minimum, median, and maximum. The scored composite fell
71.2% (`845.14` → `243.68`), and the held-out trace fell 7.1% (`1543.27` →
`1434.34`). The held-out trace ran only for baseline and final validation.

| Metric | Baseline | Final |
| --- | ---: | ---: |
| `vbr_spike_85mbps_composite` | 98.441667 | 16.108333 |
| `straggler_socket_3s_composite` | 2382.937500 | 1042.508333 |
| `rapid_seek_storm_5x_composite` | 221.689474 | 119.347368 |
| `mkv_cues_probe_midplay_composite` | 206.668041 | 16.951546 |
| `dual_tv_ram_cap_composite` | 1315.981250 | 23.468750 |
| `composite` | 845.143586 | 243.676866 |
| `stalls` | 3.000000 | 1.000000 |
| `frontier_wait_ms` | 3769.000000 | 630.000000 |
| `waste_pct` | 145.421975 | 21.138535 |
| `peak_ram_mib` | 62.000000 | 14.000000 |
| `sustained_mbps` | 32.741027 | 37.058850 |
| `rate_limits_429` | 1.000000 | 0.000000 |
| `holdout_composite` | 1543.266667 | 1434.344792 |
