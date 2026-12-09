# Krishiv CLI

The command-line client of [Krishiv](https://krishiv.ai), a Spark-compatible batch and streaming engine, and
of the Krishiv platform that runs it for a team.

This repository holds:

| Crate | What it is |
|---|---|
| [`krishiv-client`](crates/krishiv-client) | The client library: device login, a token store and typed requests to the platform API. |

## Install

The commands come with the `krishiv` binary of the engine; there is nothing extra to install. Follow the
[engine's install guide](https://github.com/KrishivAI/krishiv-engine#install), then:

```text
krishiv login --url https://platform.example.com   # opens the device login: confirm the code in a browser
krishiv whoami
krishiv sql -c 'select 1' --compute dev
krishiv logout
```

`krishiv platform init`, `status`, `start` and `stop` set up and run a platform on one machine.

## Building

```text
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo deny check
```

The toolchain is pinned in `rust-toolchain.toml`; the crates build with Rust 1.97 or newer.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). Report security problems as described in [SECURITY.md](SECURITY.md).

## License

Apache License, Version 2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
