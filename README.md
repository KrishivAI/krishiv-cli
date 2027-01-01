# Krishiv CLI

The command-line client of [Krishiv](https://krishiv.ai), a Spark-compatible batch and streaming engine, and
of the Krishiv platform that runs it for a team.

This repository holds:

| Crate | What it is |
|---|---|
| [`krishiv-client`](crates/krishiv-client) | The client library: device login, a token store and typed requests to the platform API. |
| [`krishiv-convert`](crates/krishiv-convert) | Compatibility with Databricks pipeline source files: rewrites them for open Spark's declarative pipelines, with a report. Holds the command `krishiv convert`. |

## Use

`krishiv-client` is a library: the `krishiv` binary of the engine is to take these commands from it. Until it
does, try them with the crate's example binary (`cargo run --example krishiv -- <command>`):

```text
krishiv login https://platform.example.com   # device login: approve the code in the platform's console
krishiv whoami
krishiv logout                               # revokes the token on the platform, then forgets it here

krishiv agent create nightly --purpose "nightly reports"   # an identity an AI tool signs in as
krishiv agent admit nightly -w prod          # let it into a workspace; grant it something in the console
krishiv agent credential new nightly         # the client secret is shown this one time
krishiv agent suspend nightly --reason "..." # also: list, show, review, resume, remove
krishiv mcp config --client claude -w prod --mcp-host mcp.example.com   # the setup to paste into an MCP client
krishiv approvals -w prod                    # changes agents proposed (--state all: decided ones too); also: show, accept, reject

krishiv compute create etl -w prod --size M --idle-timeout 15m   # `compute sizes` lists the sizes
krishiv compute start etl -w prod            # waits until it runs; also: stop, restart, resize, edit, delete, list, show
krishiv connection create shop -w prod --host db.example.com --database shop --user app \
  --new-secret main.ops.shop_password        # asks for the password and stores it as this secret
krishiv connection test shop -w prod         # each check and its result; also: list
krishiv connection rotate shop -w prod       # asks for the user's new password; saved only when a test with it passed
krishiv audit search -w prod --action compute. --since 7d   # newest first; also: show, actions
```

`approvals accept` shows the change and asks first. It needs `--yes` when there is no terminal to ask at.
`compute start`, `stop`, `restart` and `resize` wait up to 10 minutes (`--timeout 30m`, or `--no-wait`). `compute
delete` asks first; without a terminal it needs `--yes`. `connection create --new-secret` and `connection rotate` ask
for the password at the terminal; `--password-stdin` reads it from standard input, and hides it when that is the
terminal. `connection test` and `rotate` wait up to 2 minutes (`--timeout 5m`) and exit 0 only when the test passed;
with `--json` the operation, which names the check that failed, is on stdout in both cases. Other connections that use
the same secret get the new password too, and `rotate` names those that you manage. On Windows only `--password-stdin`
works. `audit search` covers the last 24 hours unless `--since` says otherwise, and reaches back less than 31 days.
`agent review` lists an agent's workspaces and credentials, not its roles and grants; it fails when it could not
check a workspace. `mcp config` needs `--mcp-host` unless the platform is on this machine.

Exit codes: 0 done, 1 failed, 2 usage, 3 not run (a rate limit or quota), 4 not signed in or denied, 5 not
found, 6 conflict. With `--json`, an error is one JSON object on stderr. Known limit: no HTTP(S) proxy support yet.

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
