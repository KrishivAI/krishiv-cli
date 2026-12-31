// SPDX-License-Identifier: Apache-2.0
//! The client against its pinned copy of the platform's `openapi.json` (`openapi/openapi.json`): every route it
//! calls exists with the method it uses, every field it sends is in the request schema, and every field it reads
//! is in the answer's schema. A new pin that renames or drops one of them fails here before a user sees it.

#![expect(
    clippy::panic,
    reason = "a test helper fails the test with the document's problem"
)]

use serde_json::Value;

/// The pinned document.
const DOC: &str = include_str!("../openapi/openapi.json");

/// One call of the client: route, method, request schema and the fields it sends, answer schema and the fields
/// it reads.
struct Call {
    path: &'static str,
    method: &'static str,
    request: Option<(&'static str, &'static [&'static str])>,
    answer: Option<(&'static str, &'static [&'static str])>,
    /// The answer is one page of a list (`{"items": [<answer>], "next_page_token"}`) and the call sends the
    /// `page_size` and `page_token` query parameters.
    page: bool,
    /// The other query parameters the call sends.
    query: &'static [&'static str],
}

const CALLS: &[Call] = &[
    Call {
        path: "/api/v1/auth/device",
        method: "post",
        request: Some(("DeviceStart", &["client_name"])),
        answer: Some((
            "DeviceCode",
            &[
                "device_code",
                "user_code",
                "verification_uri",
                "verification_uri_complete",
                "expires_in",
                "interval",
            ],
        )),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/auth/token",
        method: "post",
        request: Some(("TokenRequest", &["grant_type", "device_code"])),
        answer: Some(("IssuedToken", &["access_token", "token_type", "expires_in"])),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/me",
        method: "get",
        request: None,
        answer: Some(("Me", &["id", "name", "email", "organization_admin"])),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/me/tokens/current",
        method: "delete",
        request: None,
        answer: None,
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/org/workspaces",
        method: "get",
        request: None,
        answer: Some(("Workspace", &["id", "name"])),
        page: true,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/statements",
        method: "post",
        request: Some(("RunRequest", &["text", "compute", "wait_timeout"])),
        answer: Some(("StatementBody", &["id", "state", "error"])),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/statements/{statement}",
        method: "get",
        request: None,
        answer: Some(("StatementBody", &["id", "state", "error"])),
        page: false,
        query: &["wait_timeout"],
    },
    Call {
        path: "/api/v1/w/{ws}/statements/{statement}/result",
        method: "get",
        request: None,
        answer: Some(("ResultPage", &["columns", "rows", "next_page_token"])),
        page: false,
        query: &["page_token"],
    },
    Call {
        path: "/api/v1/w/{ws}/statements/{statement}:cancel",
        method: "post",
        request: None,
        answer: Some(("StatementBody", &["id", "state"])),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/org/agents",
        method: "get",
        request: None,
        answer: Some((
            "Agent",
            &[
                "id",
                "name",
                "state",
                "owner",
                "purpose",
                "software",
                "suspension_reason",
                "created_at",
            ],
        )),
        page: true,
        query: &[],
    },
    Call {
        path: "/api/v1/org/agents",
        method: "post",
        request: Some(("CreateAgent", &["name", "owner", "purpose", "software"])),
        answer: Some((
            "Agent",
            &[
                "id",
                "name",
                "state",
                "owner",
                "purpose",
                "software",
                "suspension_reason",
                "created_at",
            ],
        )),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/org/agents/{agent}",
        method: "get",
        request: None,
        answer: Some((
            "Agent",
            &[
                "id",
                "name",
                "state",
                "owner",
                "purpose",
                "software",
                "suspension_reason",
                "created_at",
            ],
        )),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/org/agents/{agent}:suspend",
        method: "post",
        request: Some(("SuspendAgent", &["reason"])),
        answer: Some((
            "Agent",
            &[
                "id",
                "name",
                "state",
                "owner",
                "purpose",
                "software",
                "suspension_reason",
                "created_at",
            ],
        )),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/org/agents/{agent}:resume",
        method: "post",
        request: None,
        answer: Some((
            "Agent",
            &[
                "id",
                "name",
                "state",
                "owner",
                "purpose",
                "software",
                "suspension_reason",
                "created_at",
            ],
        )),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/org/agents/{agent}/credentials",
        method: "get",
        request: None,
        answer: Some((
            "AgentCredential",
            &[
                "id",
                "client_id",
                "created_at",
                "expires_at",
                "last_used_at",
            ],
        )),
        page: true,
        query: &[],
    },
    Call {
        path: "/api/v1/org/agents/{agent}/credentials",
        method: "post",
        request: Some(("CreateCredential", &["expires_at"])),
        answer: Some((
            "NewCredential",
            &["client_id", "client_secret", "expires_at", "id"],
        )),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/org/agents/{agent}/credentials/{credential}",
        method: "delete",
        request: None,
        answer: None,
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/agents",
        method: "get",
        request: None,
        answer: Some((
            "Agent",
            &[
                "id",
                "name",
                "state",
                "owner",
                "purpose",
                "software",
                "suspension_reason",
                "created_at",
            ],
        )),
        page: true,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/agents",
        method: "post",
        request: Some(("AdmitAgent", &["agent"])),
        answer: Some((
            "Agent",
            &[
                "id",
                "name",
                "state",
                "owner",
                "purpose",
                "software",
                "suspension_reason",
                "created_at",
            ],
        )),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/agents/{agent}",
        method: "delete",
        request: None,
        answer: None,
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/proposals",
        method: "get",
        request: None,
        answer: Some((
            "Proposal",
            &[
                "id",
                "state",
                "summary",
                "verb",
                "proposer",
                "target",
                "object_type",
                "object_id",
                "expires_at",
                "error_class",
            ],
        )),
        page: true,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/proposals/{proposal}",
        method: "get",
        request: None,
        answer: Some((
            "ProposalDetail",
            &["id", "state", "summary", "proposer", "payload"],
        )),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/proposals/{proposal}:accept",
        method: "post",
        request: None,
        answer: Some((
            "Proposal",
            &[
                "id",
                "state",
                "summary",
                "verb",
                "proposer",
                "target",
                "object_type",
                "object_id",
                "expires_at",
                "error_class",
            ],
        )),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/proposals/{proposal}:reject",
        method: "post",
        request: None,
        answer: Some((
            "Proposal",
            &[
                "id",
                "state",
                "summary",
                "verb",
                "proposer",
                "target",
                "object_type",
                "object_id",
                "expires_at",
                "error_class",
            ],
        )),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/computes",
        method: "get",
        request: None,
        answer: Some((
            "Compute",
            &[
                "name",
                "state",
                "size",
                "kind",
                "profile",
                "idle_timeout",
                "owner_principal",
            ],
        )),
        page: true,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/computes",
        method: "post",
        request: Some((
            "ComputeCreate",
            &[
                "name",
                "size",
                "kind",
                "profile",
                "idle_timeout",
                "engine_setting",
            ],
        )),
        answer: Some(("Compute", &["name", "size", "state"])),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/computes/{compute}",
        method: "get",
        request: None,
        answer: Some((
            "Compute",
            &[
                "id",
                "name",
                "kind",
                "size",
                "profile",
                "state",
                "engine_setting",
                "engine_version",
                "spark_version",
                "idle_timeout",
                "owner_principal",
                "endpoints",
                "last_failure",
                "start_refusal",
                "health_reason",
                "created_at",
            ],
        )),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/computes/{compute}",
        method: "patch",
        request: Some((
            "ComputePatch",
            &["profile", "idle_timeout", "engine_setting"],
        )),
        answer: Some((
            "Compute",
            &[
                "id",
                "name",
                "kind",
                "size",
                "profile",
                "state",
                "engine_setting",
                "engine_version",
                "spark_version",
                "idle_timeout",
                "owner_principal",
                "endpoints",
                "last_failure",
                "start_refusal",
                "health_reason",
                "created_at",
            ],
        )),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/computes/{compute}",
        method: "delete",
        request: None,
        answer: None,
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/computes/{compute}:start",
        method: "post",
        request: None,
        answer: Some(("Operation", &["id", "state", "error"])),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/computes/{compute}:stop",
        method: "post",
        request: None,
        answer: Some(("Operation", &["id", "state", "error"])),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/computes/{compute}:restart",
        method: "post",
        request: None,
        answer: Some(("Operation", &["id", "state", "error"])),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/computes/{compute}:resize",
        method: "post",
        request: Some(("ComputeResize", &["size"])),
        answer: Some(("Operation", &["id", "state", "error"])),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/compute-sizes",
        method: "get",
        request: None,
        answer: Some(("ComputeSizeList", &["items"])),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/operations/{op}",
        method: "get",
        request: None,
        answer: Some(("Operation", &["id", "state", "error"])),
        page: false,
        query: &["wait_seconds"],
    },
    Call {
        path: "/api/v1/w/{ws}/connections",
        method: "get",
        request: None,
        answer: Some(("Connection", &["id", "name", "kind", "options", "version"])),
        page: true,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/connections",
        method: "post",
        request: Some((
            "CreateConnection",
            &["name", "kind", "options", "secret_refs"],
        )),
        answer: Some(("Connection", &["name", "options"])),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/connections/{con}",
        method: "get",
        request: None,
        answer: Some(("Connection", &["id", "name", "options", "version"])),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/connections/{con}:test",
        method: "post",
        request: Some(("TestConnection", &[])),
        answer: Some(("Operation", &["id", "state", "error", "progress"])),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/connections/{con}:rotate",
        method: "post",
        request: Some(("RotateConnection", &["value"])),
        answer: Some((
            "RotationStarted",
            &[
                "id",
                "state",
                "error",
                "progress",
                "shared_with",
                "shared_with_others",
            ],
        )),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/catalogs",
        method: "get",
        request: None,
        answer: Some(("CatalogItem", &["id", "name"])),
        page: true,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/catalogs/{cat}/schemas",
        method: "get",
        request: None,
        answer: Some(("SchemaItem", &["id", "name"])),
        page: true,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/secrets",
        method: "post",
        request: Some(("SecretCreate", &["schema_id", "name", "value"])),
        answer: Some(("SecretItem", &["full_name"])),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/w/{ws}/audit",
        method: "get",
        request: None,
        answer: Some((
            "AuditEntry",
            &[
                "id",
                "at",
                "action",
                "outcome",
                "principal",
                "actor",
                "object",
            ],
        )),
        page: true,
        query: &["principal", "actor", "action", "outcome", "from", "to"],
    },
    Call {
        path: "/api/v1/w/{ws}/audit/{record}",
        method: "get",
        request: None,
        answer: Some((
            "AuditEntry",
            &[
                "id",
                "at",
                "source",
                "action",
                "outcome",
                "reason_class",
                "principal",
                "actor",
                "object",
                "changes",
                "client",
                "client_ip",
                "compute_id",
                "query_id",
                "support_id",
                "privilege",
                "repeat_count",
                "details",
            ],
        )),
        page: false,
        query: &[],
    },
    Call {
        path: "/api/v1/audit/actions",
        method: "get",
        request: None,
        answer: Some(("AuditActions", &["actions"])),
        page: false,
        query: &[],
    },
];

/// The fields of an error answer the client reads (`{"error": {...}}`).
const ERROR_FIELDS: &[&str] = &["code", "class", "sqlstate", "message", "hint", "support_id"];

fn doc() -> Value {
    serde_json::from_str(DOC).unwrap_or_else(|e| panic!("openapi.json does not parse: {e}"))
}

fn schema_ref(schema: &Value) -> Option<&str> {
    schema.get("$ref")?.as_str()?.rsplit('/').next()
}

/// The properties of a schema, with those of every `allOf` part.
fn properties(doc: &Value, name: &str) -> serde_json::Map<String, Value> {
    fn collect(doc: &Value, schema: &Value, into: &mut serde_json::Map<String, Value>) {
        if let Some(name) = schema_ref(schema) {
            collect(doc, &doc["components"]["schemas"][name], into);
        }
        for part in schema["allOf"].as_array().into_iter().flatten() {
            collect(doc, part, into);
        }
        if let Some(own) = schema["properties"].as_object() {
            into.extend(own.clone());
        }
    }
    let mut found = serde_json::Map::new();
    collect(doc, &doc["components"]["schemas"][name], &mut found);
    assert!(!found.is_empty(), "schema {name} has no properties");
    found
}

fn has_query(op: &Value, name: &str) -> bool {
    op["parameters"]
        .as_array()
        .is_some_and(|ps| ps.iter().any(|p| p["name"] == name && p["in"] == "query"))
}

#[test]
fn every_call_matches_the_pinned_document() {
    let doc = doc();
    for call in CALLS {
        let op = &doc["paths"][call.path][call.method];
        assert!(
            op.is_object(),
            "{} {} is not in openapi.json",
            call.method,
            call.path
        );
        if let Some((name, sent)) = call.request {
            let schema = &op["requestBody"]["content"]["application/json"]["schema"];
            assert_eq!(
                schema_ref(schema),
                Some(name),
                "request schema of {}",
                call.path
            );
            let props = properties(&doc, name);
            for field in sent {
                assert!(props.contains_key(*field), "{name} has no field {field}");
            }
        }
        for query in call.query {
            assert!(
                has_query(op, query),
                "{} has no query parameter {query}",
                call.path
            );
        }
        if let Some((name, read)) = call.answer {
            let status = ["200", "201", "202"]
                .into_iter()
                .find(|status| op["responses"][status].is_object())
                .unwrap_or_else(|| panic!("{} answers no 200, 201 or 202", call.path));
            let mut schema = &op["responses"][status]["content"]["application/json"]["schema"];
            if call.page {
                if let Some(page) = schema_ref(schema) {
                    schema = &doc["components"]["schemas"][page];
                }
                assert!(
                    schema["properties"]["next_page_token"].is_object(),
                    "{} answers a page",
                    call.path
                );
                for query in ["page_size", "page_token"] {
                    assert!(
                        has_query(op, query),
                        "{} has no query parameter {query}",
                        call.path
                    );
                }
                schema = &schema["properties"]["items"]["items"];
            }
            assert_eq!(
                schema_ref(schema),
                Some(name),
                "answer schema of {}",
                call.path
            );
            let props = properties(&doc, name);
            for field in read {
                assert!(props.contains_key(*field), "{name} has no field {field}");
            }
        } else {
            assert!(
                op["responses"]["204"].is_object(),
                "{} answers 204",
                call.path
            );
        }
        let default = &op["responses"]["default"]["content"]["application/json"]["schema"];
        assert_eq!(
            schema_ref(default),
            Some("ErrorEnvelope"),
            "error answer of {}",
            call.path
        );
    }
}

#[test]
fn the_error_fields_the_client_reads_are_in_the_error_body() {
    let doc = doc();
    let envelope = properties(&doc, "ErrorEnvelope");
    assert_eq!(
        envelope.get("error").and_then(schema_ref),
        Some("ErrorBody")
    );
    let body = properties(&doc, "ErrorBody");
    for field in ERROR_FIELDS {
        assert!(body.contains_key(*field), "ErrorBody has no field {field}");
    }
}

#[test]
fn the_token_request_names_the_device_grant() {
    let doc = doc();
    let grant = &properties(&doc, "TokenRequest")["grant_type"];
    assert_eq!(schema_ref(grant), Some("GrantType"));
    let values = doc["components"]["schemas"]["GrantType"]["enum"]
        .as_array()
        .unwrap_or_else(|| panic!("GrantType is not an enum"));
    assert!(
        values.iter().any(|v| v == "device_code"),
        "GrantType has no device_code: {values:?}"
    );
}

#[test]
fn a_statement_reports_its_failure_and_state_as_read() {
    let doc = doc();
    let failure = properties(&doc, "StatementFailure");
    for field in ["class", "sqlstate", "message"] {
        assert!(
            failure.contains_key(field),
            "StatementFailure has no field {field}"
        );
    }
    // The enum is open: the known values, or any other string.
    let states = doc["components"]["schemas"]["WireState"]["anyOf"][0]["enum"]
        .as_array()
        .unwrap_or_else(|| panic!("WireState lists no known values"));
    for state in ["pending", "running", "succeeded", "failed", "cancelled"] {
        assert!(
            states.iter().any(|v| v == state),
            "WireState has no {state}"
        );
    }
    let column = properties(&doc, "ResultColumn");
    assert!(column.contains_key("name"), "ResultColumn has no name");
}

/// A key of `node`, at any depth, that is prose or an annotation; the keys of a `properties` map are
/// property names and are not looked at, only their schemas.
fn prose_key(node: &Value) -> Option<String> {
    match node {
        Value::Object(map) => map.iter().find_map(|(k, v)| {
            if matches!(
                k.as_str(),
                "description" | "summary" | "example" | "examples" | "title"
            ) || k.starts_with("x-")
            {
                Some(k.clone())
            } else if k == "properties" {
                v.as_object()
                    .and_then(|props| props.values().find_map(prose_key))
            } else {
                prose_key(v)
            }
        }),
        Value::Array(items) => items.iter().find_map(prose_key),
        _ => None,
    }
}

#[test]
fn the_pin_holds_only_what_the_client_calls_and_no_prose() {
    let doc = doc();
    let paths = doc["paths"]
        .as_object()
        .unwrap_or_else(|| panic!("openapi.json has no paths"));
    for (path, ops) in paths {
        let ops = ops
            .as_object()
            .unwrap_or_else(|| panic!("{path} is not an object"));
        for method in ops.keys() {
            assert!(
                CALLS
                    .iter()
                    .any(|c| c.path == path.as_str() && c.method == method.as_str()),
                "{method} {path} is pinned but the client does not call it; trim it (openapi/trim.py)"
            );
        }
    }
    assert_eq!(
        prose_key(&doc["paths"]).or_else(|| prose_key(&doc["components"])),
        None,
        "the pin keeps no descriptions or annotations; write it with openapi/trim.py"
    );
}
