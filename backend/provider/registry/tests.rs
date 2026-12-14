use super::*;
use crate::storage::Secret;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use tower::ServiceExt;

/// Selectable credentials of an existing provider.
async fn pool(store: &SettingsStore, id: &str) -> Vec<credentials::Credential> {
    let provider = get(&store.database, id).await.unwrap().unwrap();
    credentials::list(store, &provider).await.unwrap()
}

/// Sends a JSON request to a registry test router.
async fn request(
    router: &Router,
    method: &str,
    path: &str,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
    )
}

/// Credential secrets and updates remain isolated between providers.
#[tokio::test]
async fn credentials_are_isolated_and_encrypted() {
    let database = Database::open(":memory:").await.unwrap();
    let store = SettingsStore::new(database, "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
        .await
        .unwrap();
    let router = router(store.clone());
    for id in ["first", "second"] {
        let body = json!({"id": id, "name": id, "kind": "openai", "base_url": format!("https://{id}.example/v1")});
        assert_eq!(
            request(&router, "POST", "/api/providers", &body.to_string())
                .await
                .0,
            StatusCode::CREATED
        );
    }
    let (status, credential) = request(
        &router,
        "POST",
        "/api/providers/first/credentials",
        r#"{"name":"primary","weight":3,"enabled":true,"api_key":"secret"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let id = credential["id"].as_str().unwrap();
    assert_eq!(credential["connected"], true);
    let secret_name = format!("credential.{id}.api_key");
    let row = Secret::filter_by_name(secret_name.as_str())
        .first()
        .exec(&mut (*store.database.db).clone())
        .await
        .unwrap()
        .unwrap();
    assert_ne!(row.value.as_slice(), b"secret");
    assert_eq!(
        store.secret_get(&secret_name).await.unwrap().as_deref(),
        Some("secret")
    );
    assert_eq!(
        request(
            &router,
            "DELETE",
            &format!("/api/providers/second/credentials/{id}"),
            ""
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            &router,
            "PUT",
            &format!("/api/providers/second/credentials/{id}"),
            r#"{"name":"stolen","weight":1,"enabled":true,"api_key":"replacement"}"#
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        store.secret_get(&secret_name).await.unwrap().as_deref(),
        Some("secret")
    );
    assert_eq!(pool(&store, "first").await.len(), 1);
    assert_eq!(
        request(
            &router,
            "PUT",
            &format!("/api/providers/first/credentials/{id}"),
            r#"{"name":"primary","weight":3,"enabled":false}"#
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(pool(&store, "first").await.is_empty());
    assert_eq!(
        request(
            &router,
            "PUT",
            &format!("/api/providers/first/credentials/{id}"),
            r#"{"name":"keyless","weight":2,"enabled":true,"api_key":""}"#
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        store.secret_get(&secret_name).await.unwrap().as_deref(),
        Some("")
    );
    assert_eq!(pool(&store, "first").await.len(), 1);
}

/// Both disabled and enabled credentials block deletion without losing secrets.
#[tokio::test]
async fn credentials_block_provider_deletion_until_removed() {
    let store = SettingsStore::new(
        Database::open(":memory:").await.unwrap(),
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    )
    .await
    .unwrap();
    let router = router(store.clone());
    assert_eq!(
        request(
            &router,
            "POST",
            "/api/providers",
            r#"{"id":"sample","name":"Sample","kind":"openai","base_url":"https://example.test"}"#
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let (status, credential) = request(
        &router,
        "POST",
        "/api/providers/sample/credentials",
        r#"{"name":"account","weight":1,"enabled":false,"api_key":"example"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let id = credential["id"].as_str().unwrap();
    let credential_path = format!("/api/providers/sample/credentials/{id}");
    for enabled in [false, true] {
        if enabled {
            assert_eq!(
                request(
                    &router,
                    "PUT",
                    &credential_path,
                    r#"{"name":"account","weight":1,"enabled":true}"#
                )
                .await
                .0,
                StatusCode::OK
            );
        }
        assert_eq!(
            request(&router, "DELETE", "/api/providers/sample", "")
                .await
                .0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            store
                .secret_get(&format!("credential.{id}.api_key"))
                .await
                .unwrap()
                .as_deref(),
            Some("example")
        );
    }
    assert_eq!(
        request(&router, "DELETE", &credential_path, "").await.0,
        StatusCode::NO_CONTENT
    );
    assert!(
        store
            .secret_get(&format!("credential.{id}.api_key"))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        request(&router, "DELETE", "/api/providers/sample", "")
            .await
            .0,
        StatusCode::NO_CONTENT
    );
}

/// Concurrent creation cannot leave a credential attached to a deleted provider.
#[tokio::test]
async fn credential_creation_and_provider_deletion_are_serialized() {
    let store = SettingsStore::new(
        Database::open(":memory:").await.unwrap(),
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    )
    .await
    .unwrap();
    let router = router(store.clone());
    assert_eq!(
        request(&router, "POST", "/api/providers", r#"{"kind":"codex"}"#)
            .await
            .0,
        StatusCode::CREATED
    );
    let (create, delete) = tokio::join!(
        request(
            &router,
            "POST",
            "/api/providers/codex/credentials",
            r#"{"name":"A","weight":1,"enabled":false}"#
        ),
        request(&router, "DELETE", "/api/providers/codex", "")
    );
    match (create.0, delete.0) {
        (StatusCode::CREATED, StatusCode::CONFLICT) => {
            assert!(get(&store.database, "codex").await.unwrap().is_some());
            assert_eq!(
                ProviderCredential::filter_by_provider_id("codex")
                    .exec(&mut (*store.database.db).clone())
                    .await
                    .unwrap()
                    .len(),
                1
            );
        }
        (StatusCode::NOT_FOUND, StatusCode::NO_CONTENT) => {
            assert!(get(&store.database, "codex").await.unwrap().is_none());
        }
        result => panic!("Unexpected create/delete result: {result:?}"),
    }
}

/// Provider uniqueness and credential input validation are enforced.
#[tokio::test]
async fn provider_uniqueness_and_credential_validation() {
    let store = SettingsStore::new(
        Database::open(":memory:").await.unwrap(),
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    )
    .await
    .unwrap();
    let router = router(store);
    assert_eq!(
        request(&router, "POST", "/api/providers", r#"{"kind":"codex"}"#)
            .await
            .0,
        StatusCode::CREATED
    );
    assert_eq!(
        request(&router, "POST", "/api/providers", r#"{"kind":"codex"}"#)
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(
            &router,
            "POST",
            "/api/providers/codex/credentials",
            r#"{"name":"A","weight":0,"enabled":true}"#
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            &router,
            "POST",
            "/api/providers/codex/credentials",
            r#"{"name":"A","weight":1,"enabled":true,"api_key":"key"}"#
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            &router,
            "POST",
            "/api/providers",
            r#"{"id":"c","name":"C","kind":"openai","base_url":"https://example.com/v1"}"#
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        request(
            &router,
            "POST",
            "/api/providers",
            r#"{"id":"d","name":"D","kind":"openai","base_url":"https://example.com/v1/"}"#
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}
/// Built-in provider identifiers and names cannot be overridden.
#[tokio::test]
async fn fixed_provider_identity_is_enforced() {
    let store = SettingsStore::new(
        Database::open(":memory:").await.unwrap(),
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    )
    .await
    .unwrap();
    let router = router(store);
    let (_, kinds) = request(&router, "GET", "/api/provider-kinds", "").await;
    assert!(
        kinds["kinds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|kind| kind["value"] == "codex"
                && kind["fixed_id"] == "codex"
                && kind["fixed_name"] == "OpenAI Codex")
    );
    for kind in kinds["kinds"].as_array().unwrap() {
        if kind["fixed_name"].is_string() {
            assert!(kind["label"].is_null());
        } else if kind["value"] == "openai" {
            assert_eq!(kind["label"], "OpenAI-compatible");
        }
    }
    assert_eq!(
        request(
            &router,
            "POST",
            "/api/providers",
            r#"{"id":"codex","name":"custom","kind":"openai","base_url":"https://example.com"}"#
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            &router,
            "POST",
            "/api/providers",
            r#"{"id":"wrong","name":"wrong","kind":"codex"}"#
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (status, provider) =
        request(&router, "POST", "/api/providers", r#"{"kind":"codex"}"#).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(provider["id"], "codex");
    assert_eq!(provider["name"], "OpenAI Codex");
    assert_eq!(
        request(
            &router,
            "PUT",
            "/api/providers/codex",
            r#"{"name":"renamed"}"#
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(&router, "PUT", "/api/providers/codex", "{}")
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn zen_rejects_configured_upstream_urls() {
    let store = SettingsStore::new(
        Database::open(":memory:").await.unwrap(),
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    )
    .await
    .unwrap();
    let router = router(store);
    assert_eq!(
        request(
            &router,
            "POST",
            "/api/providers",
            r#"{"kind":"zen","base_url":"https://example.com/v1"}"#
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(&router, "POST", "/api/providers", r#"{"kind":"zen"}"#)
            .await
            .0,
        StatusCode::CREATED
    );
    assert_eq!(
        request(
            &router,
            "PUT",
            "/api/providers/zen",
            r#"{"base_url":"https://example.com/v1"}"#
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
}

/// Recreating a provider respects existing virtual-key restrictions.
#[tokio::test]
async fn provider_recreation_respects_virtual_keys() {
    let store = SettingsStore::new(
        Database::open(":memory:").await.unwrap(),
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    )
    .await
    .unwrap();
    let router = router(store.clone());
    assert_eq!(
        request(&router, "POST", "/api/providers", r#"{"kind":"codex"}"#)
            .await
            .0,
        StatusCode::CREATED
    );
    assert_eq!(
        request(&router, "DELETE", "/api/providers/codex", "")
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let mut db = (*store.database.db).clone();
    toasty::create!(VirtualKey {
        id: "key".to_string(),
        name: "restricted".to_string(),
        key_hash: vec![1],
        providers: "[\"codex\"]".to_string(),
        models: "[]".to_string(),
        created_at: 0,
        expires_at: Some(1),
        revoked_at: None,
        tokens_used: 0
    })
    .exec(&mut db)
    .await
    .unwrap();
    assert_eq!(
        request(&router, "POST", "/api/providers", r#"{"kind":"codex"}"#)
            .await
            .0,
        StatusCode::CONFLICT
    );
    VirtualKey::upsert_by_id("key")
        .name("restricted")
        .key_hash(vec![1])
        .providers("[\"codex\"]")
        .models("[]")
        .created_at(0)
        .expires_at(Some(1))
        .revoked_at(Some(1))
        .tokens_used(0)
        .exec(&mut db)
        .await
        .unwrap();
    assert_eq!(
        request(&router, "POST", "/api/providers", r#"{"kind":"codex"}"#)
            .await
            .0,
        StatusCode::CREATED
    );
    assert_eq!(
        request(&router, "DELETE", "/api/providers/codex", "")
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    toasty::create!(VirtualKey {
        id: "all".to_string(),
        name: "all".to_string(),
        key_hash: vec![3],
        providers: "[]".to_string(),
        models: "[]".to_string(),
        created_at: 0,
        expires_at: None,
        revoked_at: None,
        tokens_used: 0
    })
    .exec(&mut db)
    .await
    .unwrap();
    assert_eq!(
        request(&router, "POST", "/api/providers", r#"{"kind":"codex"}"#)
            .await
            .0,
        StatusCode::CREATED
    );
    assert_custom_provider_recreation_conflicts(&router).await;
}

/// Custom provider recreation is blocked by an unrestricted virtual key.
async fn assert_custom_provider_recreation_conflicts(router: &Router) {
    assert_eq!(
        request(
            router,
            "POST",
            "/api/providers",
            r#"{"id":"custom","name":"Custom","kind":"openai","base_url":"https://example.com"}"#
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        request(router, "DELETE", "/api/providers/custom", "")
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(
            router,
            "POST",
            "/api/providers",
            r#"{"id":"custom","name":"Custom","kind":"openai","base_url":"https://example.com"}"#
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn keyless_provider_lifecycle_and_cascade_delete() {
    let store = SettingsStore::new(
        Database::open(":memory:").await.unwrap(),
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    )
    .await
    .unwrap();
    let router = router(store.clone());

    let (status, provider) = request(
        &router,
        "POST",
        "/api/providers",
        r#"{"id":"ollama","name":"Ollama","kind":"openai","base_url":"http://localhost:11434/v1","keyless":true}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(provider["keyless"], true);

    let (status, _) = request(
        &router,
        "POST",
        "/api/providers/ollama/credentials",
        r#"{"name":"default","weight":1,"enabled":true}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _) = request(&router, "DELETE", "/api/providers/ollama", "").await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    assert!(get(&store.database, "ollama").await.unwrap().is_none());
    assert!(
        ProviderCredential::filter_by_provider_id("ollama")
            .exec(&mut (*store.database.db).clone())
            .await
            .unwrap()
            .is_empty()
    );
}
