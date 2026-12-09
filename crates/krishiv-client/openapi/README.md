# Pinned platform API (the client's subset)

`openapi.json` holds the part of the Krishiv platform's API document that this client uses: the operations it
calls and the schemas they reference, with descriptions, summaries and annotations removed. `trim.py` writes it
from the platform's full document:

```text
python3 trim.py <platform openapi.json> openapi.json "post /api/v1/auth/device" "post /api/v1/auth/token" \
  "get /api/v1/me" "delete /api/v1/me/tokens/current"
```

`tests/openapi_contract.rs` checks every route and field the client uses against it, and that the file holds
nothing else. To move the pin, or to add a route the client starts to call: run `trim.py` with the operations
listed in the test's `CALLS`, then `cargo test -p krishiv-client --test openapi_contract`.
