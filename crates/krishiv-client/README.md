# krishiv-client

The client library for the Krishiv platform API: device login, a token store and typed requests. The `krishiv`
command is built on it. See the [repository README](https://github.com/KrishivAI/krishiv-cli) for details.

`krishiv api <METHOD> <PATH>` sends one signed call to the platform, for scripts and support: `--field` or
`--from-file` for input, `--all` for every page of a list, `--dry-run` to see the request.

`krishiv sql --compute <NAME>` runs a statement on one of the platform's computes. `krishiv platform` sets up a
self-hosted installation (`setup`) and runs its host command (`init`, `status`, `start`, `stop`).

Licensed under the Apache License, Version 2.0.
