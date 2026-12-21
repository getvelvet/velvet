# `velvet-proto`

Canonical HTTP and WebSocket wire types, device capability profiles, and network helpers for [Velvet](https://getvelvet.tv).

## Where to start

- **Wire contract & `:7420` HTTP/WS API:** [`docs/ARCHITECTURE.md`](../../docs/ARCHITECTURE.md)
- **Golden JSON fixtures:** [`testdata/contract/`](../../testdata/contract/) (`home.json`, `feed.json`, `series.json`, `streams.json`, `pairing.json`, `remote_events.json`, `telemetry.json`)
- **Provider plugin ABI (MIT):** [`wit/velvet-provider-v2.wit`](../../wit/velvet-provider-v2.wit)

## License

`velvet-proto` is **MIT-licensed** ([LICENSE](LICENSE)) so third-party TV clients, remotes, plugins, and integrations can implement the Velvet wire contract without inheriting the main repository's `AGPL-3.0-only` license.
