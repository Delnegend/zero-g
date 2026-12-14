use super::*;
use crate::provider::registry;
use crate::{database::Database, server::settings};
use axum::body::Body;
use axum::{
    body::to_bytes,
    http::{Request, header},
    routing::post,
};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

/// Read a JSON response body.
async fn json_body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap()
}

/// Start a local OpenAI-compatible server that exposes its received request.
async fn upstream(requests: Arc<AtomicUsize>) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/v1/models", get(|| async {
            Json(json!({"data":[{"id":"same","object":"model","supports_tools":true,"provider_metadata":{"nested":42}},{"id":"org/nested","object":"model","supports_tools":false,"input_modalities":["text","image"]},{"id":"denied","object":"model"}]}))
        }))
        .route("/v1/chat/completions", post(|Json(body): Json<Value>| async move {
            if body["stream"] == true {
                ([(header::CONTENT_TYPE, "text/event-stream")], format!("data: {body}\n\ndata: [DONE]\n\n")).into_response()
            } else {
                ([(header::CONTENT_TYPE, "application/json"), ("x-upstream".parse().unwrap(), "present")], body.to_string()).into_response()
            }
        }))
        .route("/v1/responses", post(|Json(body): Json<Value>| async move { Json(body) }))
        .layer(axum::extract::DefaultBodyLimit::max(INFERENCE_BODY_LIMIT))
        .layer(axum::middleware::from_fn(move |request: Request<Body>, next: axum::middleware::Next| {
            let requests = requests.clone();
            async move {
                requests.fetch_add(1, Ordering::SeqCst);
                next.run(request).await
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}

/// Build a gateway with two healthy providers and one unconfigured provider.
async fn fixture() -> (
    Router,
    String,
    String,
    tokio::task::JoinHandle<()>,
    tokio::task::JoinHandle<()>,
    Arc<AtomicUsize>,
) {
    let requests = Arc::new(AtomicUsize::new(0));
    let (first, first_task) = upstream(requests.clone()).await;
    let (second, second_task) = upstream(requests.clone()).await;
    let database = Database::open(":memory:").await.unwrap();
    let store = settings::SettingsStore::new(
        database.clone(),
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    )
    .await
    .unwrap();
    let state = AppState {
        providers: crate::provider::Providers::new(),
        settings: store.clone(),
        database,
        dashboard_auth: crate::server::dashboard_auth_config::test_auth().await,
    };
    for (id, base) in [("first", first), ("second", second)] {
        let response = registry::router(store.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/providers")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"id":id,"name":id,"kind":"openai","base_url":base}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let response = crate::provider::credentials::router(store.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/providers/{id}/credentials"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({"name":"key","weight":1,"enabled":true,"api_key":"secret"})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
    }
    let offline = registry::router(store.clone()).oneshot(Request::builder().method("POST")
        .uri("/api/providers").header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"id":"offline","name":"offline","kind":"openai","base_url":"http://127.0.0.1:1/v1"}).to_string())).unwrap()).await.unwrap();
    assert_eq!(offline.status(), StatusCode::CREATED);
    let keys = Router::new()
        .route("/keys", post(settings::create_key))
        .with_state(store);
    let make_key = |providers: Value, models: Value| {
        let keys = keys.clone();
        async move {
            let response = keys
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/keys")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({"name":"test","providers":providers,"models":models})
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::CREATED);
            json_body(response).await["key"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    let all = make_key(json!([]), json!([])).await;
    let restricted = make_key(json!(["first"]), json!(["org/nested"])).await;
    let app = crate::server::create_router(state);
    (app, all, restricted, first_task, second_task, requests)
}

/// Check discovery and routing for both inference APIs.
async fn check_discovery_and_routing(app: &Router, all: &str, restricted: &str) {
    let send = |method: &str, path: &str, key: &str, body: Value| {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {key}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        app.clone().oneshot(request)
    };
    let models = json_body(send("GET", "/v1/models", all, Value::Null).await.unwrap()).await;
    assert_eq!(models["errors"][0]["provider"], "offline");
    assert_eq!(models["errors"][0]["message"], "Model discovery failed");
    let ids: Vec<_> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"first/same") && ids.contains(&"second/same"));
    assert!(ids.contains(&"first/org/nested"));
    let first = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["id"] == "first/same")
        .unwrap();
    assert_eq!(first["provider_metadata"]["nested"], 42);
    assert_eq!(first["supports_tools"], true);
    let name = |id: &str| {
        models["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|model| model["id"] == id)
            .unwrap()["display_name"]
            .clone()
    };
    // The same upstream model from two providers gets distinct names.
    assert_eq!(name("first/same"), "same (first)");
    assert_eq!(name("second/same"), "same (second)");
    let models = json_body(
        send("GET", "/v1/models", restricted, Value::Null)
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(models["data"].as_array().unwrap().len(), 1);
    assert_eq!(models["data"][0]["id"], "first/org/nested");
    assert_eq!(models["data"][0]["supports_tools"], false);
    assert_eq!(
        models["data"][0]["input_modalities"],
        json!(["text", "image"])
    );
    assert!(models["data"][0].get("output_modalities").is_none());
    for path in ["/v1/chat/completions", "/v1/responses"] {
        let response = send(
            "POST",
            path,
            restricted,
            json!({"model":"first/org/nested","custom":{"nested":1}}),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = json_body(response).await;
        assert_eq!(body["model"], "org/nested");
        assert_eq!(body["custom"]["nested"], 1);
    }
}

/// Check streaming and denied or removed routes.
async fn check_stream_and_denials(app: &Router, all: &str, restricted: &str) {
    let send = |method: &str, path: &str, key: &str, body: Value| {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {key}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        app.clone().oneshot(request)
    };
    let stream = send(
        "POST",
        "/v1/chat/completions",
        all,
        json!({"model":"second/same","stream":true}),
    )
    .await
    .unwrap();
    assert_eq!(stream.headers()[header::CONTENT_TYPE], "text/event-stream");
    let body = to_bytes(stream.into_body(), usize::MAX).await.unwrap();
    assert!(
        std::str::from_utf8(&body)
            .unwrap()
            .contains("\"model\":\"same\"")
    );
    assert_eq!(
        send(
            "POST",
            "/v1/chat/completions",
            restricted,
            json!({"model":"second/org/nested"})
        )
        .await
        .unwrap()
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(
            "POST",
            "/v1/chat/completions",
            restricted,
            json!({"model":"first/denied"})
        )
        .await
        .unwrap()
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(
            "POST",
            "/v1/chat/completions",
            all,
            json!({"model":"missing/same"})
        )
        .await
        .unwrap()
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send("POST", "/v1/chat/completions", all, json!({"model":"same"}))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_ne!(
        send(
            "POST",
            "/openai/first/v1/chat/completions",
            all,
            json!({"model":"same"})
        )
        .await
        .unwrap()
        .status(),
        StatusCode::OK
    );
}

/// Large inline media reaches both handlers, while the byte limit is enforced.
#[tokio::test]
async fn unified_inference_body_limit() {
    let (app, key, _, first_task, second_task, requests) = fixture().await;
    for path in ["/v1/chat/completions", "/v1/responses"] {
        let media = "A".repeat(2 * 1024 * 1024 + 1024);
        let body = if path.ends_with("completions") {
            json!({"model":"first/same","messages":[{"role":"user","content":[
                {"type":"video_url","video_url":{"url":format!("data:video/mp4;base64,{media}")}}
            ]}]})
            .to_string()
        } else {
            json!({"model":"first/same","input":[{"role":"user","content":[
                {"type":"input_file","filename":"document.pdf","file_data":format!("data:application/pdf;base64,{media}")}
            ]}]}).to_string()
        };
        assert!(body.len() > 2 * 1024 * 1024);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(path)
                    .header(header::AUTHORIZATION, format!("Bearer {key}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let received = json_body(response).await;
        assert_eq!(received["model"], "same");
        assert!(received.to_string().contains(&media));
    }

    let prefix = r#"{"model":"first/same","input":""#;
    let suffix = r#""}"#;
    let at_limit = format!(
        "{prefix}{}{suffix}",
        "A".repeat(INFERENCE_BODY_LIMIT - prefix.len() - suffix.len())
    );
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(at_limit))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    drop(response);

    let before = requests.load(Ordering::SeqCst);
    for path in ["/v1/chat/completions", "/v1/responses"] {
        let prefix = r#"{"model":"first/same","input":""#;
        let suffix = r#""}"#;
        let body = format!(
            "{prefix}{}{suffix}",
            "A".repeat(INFERENCE_BODY_LIMIT + 1 - prefix.len() - suffix.len())
        );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(path)
                    .header(header::AUTHORIZATION, format!("Bearer {key}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE, "{path}");
    }
    assert_eq!(requests.load(Ordering::SeqCst), before);
    first_task.abort();
    second_task.abort();
}

/// Exercise routing, filtering, streaming, and removed paths.
#[tokio::test]
async fn unified_api_routes_and_enforces_permissions() {
    let (app, all, restricted, first_task, second_task, _) = fixture().await;
    check_discovery_and_routing(&app, &all, &restricted).await;
    check_stream_and_denials(&app, &all, &restricted).await;
    first_task.abort();
    second_task.abort();
}

/// Decisions preserve provider responses and enforce provider and model permissions.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn unified_decisions_dispatch() {
    let database = Database::open(":memory:").await.unwrap();
    let store = settings::SettingsStore::new(
        database.clone(),
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    )
    .await
    .unwrap();
    let state = AppState {
        providers: crate::provider::Providers::new(),
        settings: store.clone(),
        database,
        dashboard_auth: crate::server::dashboard_auth_config::test_auth().await,
    };
    for body in [
        json!({"kind":"openrouter"}),
        json!({"id":"other","name":"other","kind":"openai","base_url":"http://127.0.0.1:1/v1"}),
    ] {
        let response = registry::router(store.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/providers")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
    }
    let keys = Router::new()
        .route("/keys", post(settings::create_key))
        .with_state(store);
    let make_key = |providers: Value| {
        let keys = keys.clone();
        async move {
            let response = keys.oneshot(Request::builder().method("POST").uri("/keys")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"name":"decisions","providers":providers,"models":["cloudflare/clef"]}).to_string())).unwrap()
            ).await.unwrap();
            assert_eq!(response.status(), StatusCode::CREATED);
            json_body(response).await["key"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    let key = make_key(json!(["openrouter"])).await;
    let unrestricted_provider = make_key(json!([])).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let internal: Router = Router::new().route(
        "/openrouter/openrouter/v1/decisions",
        post(move |Json(body): Json<Value>| {
            let seen = seen.clone();
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                let status = if body["fail"] == true {
                    StatusCode::TOO_MANY_REQUESTS
                } else {
                    StatusCode::OK
                };
                (status, [("x-decision", "preserved")], Json(body))
            }
        }),
    );
    let app = Router::new()
        .route("/v1/decisions", post(inference_decisions))
        .layer(axum::Extension(internal))
        .with_state(state);
    let send = |key: &str, body: Value| {
        app.clone().oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/decisions")
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
    };
    let payload = json!({
        "model":"openrouter/cloudflare/clef",
        "state":[{"type":"image","url":"data:image/png;base64,AAAA"},{"nested":[1, {"x":true}]}],
        "questions":[{"name":"choice","options":["a","b"]}],
        "custom":{"preserve":true}
    });
    for fail in [false, true] {
        let mut request = payload.clone();
        request["fail"] = json!(fail);
        let response = send(&key, request.clone()).await.unwrap();
        assert_eq!(
            response.status(),
            if fail {
                StatusCode::TOO_MANY_REQUESTS
            } else {
                StatusCode::OK
            }
        );
        assert_eq!(response.headers()["x-decision"], "preserved");
        request["model"] = json!("cloudflare/clef");
        assert_eq!(json_body(response).await, request);
    }
    for model in ["other/cloudflare/clef", "openrouter/denied"] {
        assert_eq!(
            send(&key, json!({"model":model})).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    let response = send(
        &unrestricted_provider,
        json!({"model":"other/cloudflare/clef"}),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

/// Reject invalid virtual keys before contacting any provider.
#[tokio::test]
async fn unified_api_authenticates_before_discovery_or_inference() {
    let (app, valid_key, _, first_task, second_task, requests) = fixture().await;
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .header(header::AUTHORIZATION, format!("Bearer {valid_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(requests.load(Ordering::SeqCst) > 0);
    requests.store(0, Ordering::SeqCst);

    for (method, path) in [
        ("GET", "/v1/models"),
        ("POST", "/v1/chat/completions"),
        ("POST", "/v1/responses"),
        ("POST", "/v1/decisions"),
    ] {
        for authorization in [
            None,
            Some("Basic malformed"),
            Some("Bearer unknown-virtual-key"),
        ] {
            let mut request = Request::builder()
                .method(method)
                .uri(path)
                .header(header::CONTENT_TYPE, "application/json");
            if let Some(authorization) = authorization {
                request = request.header(header::AUTHORIZATION, authorization);
            }
            let response = app
                .clone()
                .oneshot(
                    request
                        .body(Body::from(
                            json!({"model":"first/same","messages":[],"input":"hello"}).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {path} {authorization:?}"
            );
            assert_eq!(
                json_body(response).await["error"]["code"],
                "invalid_api_key"
            );
            assert_eq!(
                requests.load(Ordering::SeqCst),
                0,
                "{method} {path} {authorization:?}"
            );
        }
    }
    first_task.abort();
    second_task.abort();
}

/// Anthropic clients listing models get Anthropic-shaped, Claude-only answers.
#[tokio::test]
async fn anthropic_model_listing_is_claude_only_and_anthropic_shaped() {
    let (app, all, restricted, first_task, second_task, _) = fixture().await;
    let list = |key: &str| {
        app.clone().oneshot(
            Request::builder()
                .uri("/v1/models")
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
                .body(Body::empty())
                .unwrap(),
        )
    };
    // No Claude provider is configured in this fixture.
    let response = list(&all).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(json_body(response).await["type"], "error");
    // A key limited to another provider may not list Claude models.
    let response = list(&restricted).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        json_body(response).await["error"]["type"],
        "permission_error"
    );
    let response = list("zg-invalid").await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    first_task.abort();
    second_task.abort();
}

/// Anthropic clients authenticate with `x-api-key` and receive Anthropic-shaped errors.
#[tokio::test]
async fn anthropic_messages_accept_x_api_key_and_answer_in_anthropic_shape() {
    let (app, all, restricted, first_task, second_task, requests) = fixture().await;
    let send = |path: &'static str, key: Option<&str>| {
        let mut request = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(key) = key {
            request = request.header("x-api-key", key);
        }
        app.clone().oneshot(
            request
                .body(Body::from(
                    json!({"model": "claude-sonnet-4-6", "messages": []}).to_string(),
                ))
                .unwrap(),
        )
    };
    for path in ["/v1/messages", "/v1/messages/count_tokens"] {
        for (key, status, kind) in [
            (None, StatusCode::UNAUTHORIZED, "authentication_error"),
            (
                Some("unknown"),
                StatusCode::UNAUTHORIZED,
                "authentication_error",
            ),
            // Restricted to another provider.
            (
                Some(restricted.as_str()),
                StatusCode::FORBIDDEN,
                "permission_error",
            ),
            // Accepted key, but no Claude provider is configured in this fixture.
            (Some(all.as_str()), StatusCode::NOT_FOUND, "not_found_error"),
        ] {
            let response = send(path, key).await.unwrap();
            assert_eq!(response.status(), status, "{path} {key:?}");
            let body = json_body(response).await;
            assert_eq!(body["type"], "error");
            assert_eq!(body["error"]["type"], kind);
        }
    }
    // The same key works for OpenAI-format routes through `x-api-key`.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("x-api-key", &all)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"model": "first/same", "messages": []}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    first_task.abort();
    second_task.abort();
}

/// Token-limited keys inject streaming usage upstream, strip it from the wire reply,
/// enforce 429 once exceeded, and recover after an admin reset.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn token_limit_captures_streaming_usage_enforces_429_and_recovers_on_reset() {
    let seen_bodies = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
    let reject_stream_options = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen_clone = seen_bodies.clone();
    let reject_clone = reject_stream_options.clone();
    let upstream = Router::new()
        .route(
            "/v1/models",
            get(|| async { Json(json!({"object":"list","data":[{"id":"m1"}]})) }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let seen = seen_clone.clone();
                let reject = reject_clone.clone();
                async move {
                    seen.lock().await.push(body.clone());
                    if reject.load(Ordering::SeqCst) && body.get("stream_options").is_some() {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error":{"message":"unknown stream_options"}})),
                        )
                            .into_response();
                    }
                    let include = body
                        .pointer("/stream_options/include_usage")
                        .and_then(Value::as_bool)
                        == Some(true);
                    let mut sse = String::from(
                        "data: {\"id\":\"1\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}],\"usage\":null}\n\n",
                    );
                    if include {
                        sse.push_str(
                            "data: {\"id\":\"1\",\"choices\":[],\"usage\":{\"prompt_tokens\":70,\"completion_tokens\":30}}\n\n",
                        );
                    }
                    sse.push_str("data: [DONE]\n\n");
                    ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let database = Database::open(":memory:").await.unwrap();
    let store = settings::SettingsStore::new(
        database.clone(),
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    )
    .await
    .unwrap();
    let register = registry::router(store.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"id":"up","name":"Up","kind":"openai","base_url":base,"keyless":true})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(register.status(), StatusCode::CREATED);

    let state = AppState {
        providers: crate::provider::Providers::new(),
        settings: store.clone(),
        database: database.clone(),
        dashboard_auth: crate::server::dashboard_auth_config::test_auth().await,
    };
    let app = crate::server::create_router(state);

    let created = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/keys")
                .header(header::HOST, "127.0.0.1:8080")
                .header(header::AUTHORIZATION, "Basic dGVzdDp0ZXN0")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"name":"capped","token_limit":100,"token_limit_window":"daily"})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = json_body(created).await;
    let key_id = created["id"].as_str().unwrap().to_owned();
    let token = created["key"].as_str().unwrap().to_owned();

    // Streamed chat without `stream_options` still captures usage and strips it from the reply.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"model":"up/m1","stream":true,"messages":[]}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let wire = String::from_utf8(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(wire.contains("\"content\":\"hi\""));
    assert!(!wire.contains("\"usage\""));
    assert!(wire.ends_with("data: [DONE]\n\n"));
    assert_eq!(
        seen_bodies.lock().await[0]["stream_options"]["include_usage"],
        true
    );

    // Wait for async capture task to commit the 100 tokens.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let row = crate::storage::VirtualKey::filter_by_id(key_id.as_str())
                .first()
                .exec(&mut (*database.db).clone())
                .await
                .unwrap()
                .unwrap();
            if row.tokens_used == 100 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("token usage must be persisted after stream completion");

    // Next OpenAI inference POST is rejected with 429 rate_limit_error.
    let blocked = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"model":"up/m1","messages":[]}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    let blocked_body = json_body(blocked).await;
    assert_eq!(blocked_body["error"]["type"], "rate_limit_error");
    assert_eq!(blocked_body["error"]["code"], "token_limit_exceeded");

    // Anthropic /v1/messages returns an Anthropic-shaped 429.
    let anthropic_blocked = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/messages")
                .header("x-api-key", &token)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"model":"claude-sonnet"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(anthropic_blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    let anthropic_body = json_body(anthropic_blocked).await;
    assert_eq!(anthropic_body["type"], "error");
    assert_eq!(anthropic_body["error"]["type"], "rate_limit_error");

    // Utility endpoints (/v1/models and /v1/messages/count_tokens) remain unblocked.
    let models = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v1/models")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(models.status(), StatusCode::OK);
    let count = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/messages/count_tokens")
                .header("x-api-key", &token)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"model":"claude-sonnet"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(count.status(), StatusCode::NOT_FOUND);

    // Reset endpoint requires dashboard admin auth.
    let unauth_reset = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/keys/{key_id}/reset-usage"))
                .header(header::HOST, "127.0.0.1:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth_reset.status(), StatusCode::UNAUTHORIZED);

    // Admin reset unblocks the key, and a strict upstream rejecting stream_options falls back cleanly.
    let admin_reset = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/keys/{key_id}/reset-usage"))
                .header(header::HOST, "127.0.0.1:8080")
                .header(header::AUTHORIZATION, "Basic dGVzdDp0ZXN0")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(admin_reset.status(), StatusCode::NO_CONTENT);

    reject_stream_options.store(true, Ordering::SeqCst);
    let fallback = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"model":"up/m1","stream":true,"messages":[]}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(fallback.status(), StatusCode::OK);
    let recorded = seen_bodies.lock().await;
    assert_eq!(recorded.len(), 3);
    assert!(recorded[1].get("stream_options").is_some());
    assert!(recorded[2].get("stream_options").is_none());
    drop(recorded);

    server.abort();
}
