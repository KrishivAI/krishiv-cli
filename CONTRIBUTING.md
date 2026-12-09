# Contributing

Thank you for helping. Changes come as pull requests against `main`.

- **Sign off every commit** with `git commit -s`: it certifies the
  [Developer Certificate of Origin](https://developercertificate.org/). CI checks it.
- Before opening a pull request, run `cargo fmt --all`, `cargo clippy --workspace --all-targets --all-features
  -- -D warnings`, `cargo test --workspace` and `cargo deny check`.
- Source files start with `// SPDX-License-Identifier: Apache-2.0`.
- Library code returns errors instead of panicking: no `unwrap`, `expect` or `panic!` outside tests.
- TLS is rustls only; OpenSSL and native-tls are not accepted.
- New dependencies are pinned to an exact version and must pass `cargo deny check`.
