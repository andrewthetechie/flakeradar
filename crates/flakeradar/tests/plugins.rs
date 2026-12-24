//! The published Tracker plugin contract and its HTTP boundary.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a contract or fixture that cannot be read or parsed is the test failing"
)]

use serde_json::{Value, json};

const CONTRACT: &str = include_str!("../../../docs/tracker-plugin-v1.openapi.json");

fn contract() -> Value {
    serde_json::from_str(CONTRACT).expect("the plugin contract is JSON")
}

fn resolve<'a>(document: &'a Value, reference: &str) -> &'a Value {
    let mut current = document;
    for part in reference
        .strip_prefix("#/")
        .expect("a local reference")
        .split('/')
    {
        current = current
            .get(part.replace("~1", "/").replace("~0", "~"))
            .expect("the reference resolves");
    }
    current
}

fn collect_refs<'a>(value: &'a Value, refs: &mut Vec<&'a str>) {
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                if key == "$ref"
                    && let Some(reference) = child.as_str()
                {
                    refs.push(reference);
                }
                collect_refs(child, refs);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_refs(item, refs);
            }
        }
        _ => {}
    }
}

#[test]
fn every_local_reference_resolves() {
    let document = contract();
    let mut refs = Vec::new();
    collect_refs(&document, &mut refs);
    assert!(!refs.is_empty(), "the contract uses references");
    for reference in refs {
        assert!(reference.starts_with("#/"), "{reference} is local");
        let _ = resolve(&document, reference);
    }
}

#[test]
fn the_contract_declares_every_operation_and_its_parameters() {
    let document = contract();
    assert_eq!(document["openapi"], json!("3.1.0"));
    assert_eq!(
        document["components"]["securitySchemes"]["bearerAuth"]["scheme"],
        json!("bearer")
    );
    assert_eq!(document["security"], json!([{"bearerAuth": []}]));
    let paths = document["paths"].as_object().expect("paths is an object");
    let mut names: Vec<&str> = paths.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "/v1/describe",
            "/v1/issues",
            "/v1/issues/close",
            "/v1/issues/comment",
            "/v1/issues/find",
            "/v1/issues/reopen",
            "/v1/issues/states"
        ]
    );
    let operations = [
        ("/v1/describe", "get", "describe", json!([])),
        (
            "/v1/issues",
            "post",
            "createIssue",
            json!(["IdempotencyKey"]),
        ),
        (
            "/v1/issues/comment",
            "post",
            "commentIssue",
            json!(["IdempotencyKey"]),
        ),
        ("/v1/issues/close", "post", "closeIssue", json!([])),
        ("/v1/issues/reopen", "post", "reopenIssue", json!([])),
        ("/v1/issues/find", "post", "findIssue", json!([])),
        ("/v1/issues/states", "post", "readIssueStates", json!([])),
    ];
    for (path, method, operation_id, parameters) in operations {
        let operation = &document["paths"][path][method];
        assert_eq!(operation["operationId"], json!(operation_id));
        let declared: Vec<&str> = operation["parameters"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|parameter| parameter["$ref"].as_str())
            .filter_map(|reference| reference.rsplit('/').next())
            .collect();
        assert_eq!(json!(declared), parameters, "{path} parameters");
        assert!(
            operation["responses"]["401"].is_object(),
            "{path} declares authentication"
        );
        assert!(
            operation["responses"]["429"].is_object(),
            "{path} declares rate limiting"
        );
    }
    for path in ["/v1/issues", "/v1/issues/comment"] {
        assert_eq!(
            document["paths"][path]["post"]["responses"]["409"]["$ref"],
            json!("#/components/responses/Conflict")
        );
    }
    assert_eq!(
        document["components"]["responses"]["RateLimited"]["headers"]["Retry-After"]["$ref"],
        json!("#/components/headers/RetryAfter")
    );
    assert_eq!(
        document["components"]["responses"]["Conflict"]["headers"]["Retry-After"]["$ref"],
        json!("#/components/headers/RetryAfter")
    );
}

#[test]
fn the_contract_declares_gone_and_the_bearer_challenge() {
    let document = contract();
    for path in [
        "/v1/issues/comment",
        "/v1/issues/close",
        "/v1/issues/reopen",
        "/v1/issues/find",
        "/v1/issues/states",
    ] {
        assert_eq!(
            document["paths"][path]["post"]["responses"]["410"]["$ref"],
            json!("#/components/responses/Gone"),
            "{path} declares a missing issue"
        );
    }
    assert_eq!(
        document["components"]["responses"]["Gone"]["content"]["application/problem+json"]["schema"]
            ["$ref"],
        json!("#/components/schemas/Problem")
    );
    assert_eq!(
        document["components"]["responses"]["Unauthorized"]["headers"]["WWW-Authenticate"]["$ref"],
        json!("#/components/headers/WWWAuthenticate")
    );
    assert_eq!(
        document["components"]["headers"]["WWWAuthenticate"]["schema"]["type"],
        json!("string")
    );
}

#[test]
fn the_contract_states_the_schema_and_limits() {
    let document = contract();
    let schemas = &document["components"]["schemas"];
    assert_eq!(
        schemas["Describe"]["properties"]["max_state_batch"]["minimum"],
        json!(1)
    );
    assert_eq!(
        schemas["Describe"]["properties"]["max_state_batch"]["maximum"],
        json!(1000)
    );
    assert_eq!(
        schemas["Describe"]["properties"]["max_body_chars"]["maximum"],
        json!(65536)
    );
    for field in ["id", "key", "url", "state", "close_reason"] {
        assert!(
            schemas["Issue"]["required"]
                .as_array()
                .is_some_and(|required| required.iter().any(|item| item == field)),
            "Issue requires {field}"
        );
    }
    assert_eq!(
        schemas["StateResult"]["properties"]["outcome"]["enum"],
        json!(["found", "not_found", "moved"])
    );
    assert_eq!(
        schemas["Problem"]["properties"]["status"]["minimum"],
        json!(400)
    );
    assert_eq!(
        document["components"]["parameters"]["IdempotencyKey"]["name"],
        json!("Idempotency-Key")
    );
    assert_eq!(
        document["components"]["parameters"]["IdempotencyKey"]["required"],
        json!(true)
    );
    assert!(
        document["info"]["description"]
            .as_str()
            .is_some_and(|text| text.contains("each issue body and each comment")),
        "the contract says FlakeRadar shortens comments too"
    );
    assert!(
        schemas["CommentRequest"]["properties"]["body"]["description"]
            .as_str()
            .is_some_and(|text| text.contains("max_body_chars")),
        "the comment body says it is already shortened"
    );
}
