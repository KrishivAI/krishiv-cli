# Pinned platform API

`openapi.json` is a verbatim copy of the Krishiv platform's API document (Apache-2.0), pinned at platform commit
`ed75d2349` (git blob `60cdcc6f7c8e15c61513891606fc334a62031ef2`). `tests/openapi_contract.rs` checks every route
and field the client uses against it. To move the pin: copy the new document here, update this file, and run
`cargo test -p krishiv-client --test openapi_contract`.
