// SPDX-License-Identifier: Apache-2.0
//! What the command tests share.

use serde_json::{Value, json};

use crate::fake::Reply;
use crate::token_store::{StoreEnv, StoredToken};

pub(crate) fn signed_in(dir: &std::path::Path, host: &str) -> StoreEnv {
    let env = StoreEnv {
        credentials: Some(dir.join("credentials.json")),
        ..StoreEnv::default()
    };
    env.save(
        "default",
        StoredToken {
            host: host.to_owned(),
            token: "kcli_t".to_owned(),
            expires_at: None,
        },
    )
    .unwrap();
    env
}

pub(crate) fn list(items: &[Value]) -> Reply {
    Reply::json(200, &json!({"items": items}))
}

pub(crate) fn ok(body: &Value) -> Reply {
    Reply::json(200, body)
}
