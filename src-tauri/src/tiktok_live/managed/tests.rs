use super::*;
use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex as StdMutex};

#[derive(Default)]
pub(super) struct MemoryStore(StdMutex<Option<String>>);
impl Store for MemoryStore {
    fn read(&self) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn write(&self, value: String) -> Result<(), String> {
        *self.0.lock().unwrap() = Some(value);
        Ok(())
    }
}
#[derive(Default)]
struct Provider {
    calls: StdMutex<Vec<String>>,
    fail_start: std::sync::atomic::AtomicBool,
    invalid_ingest: std::sync::atomic::AtomicBool,
    plain_ingest: std::sync::atomic::AtomicBool,
    fail_end: std::sync::atomic::AtomicBool,
    end_auth: std::sync::atomic::AtomicBool,
    end_busy: std::sync::atomic::AtomicBool,
    ineligible: std::sync::atomic::AtomicBool,
    start_status: std::sync::atomic::AtomicU16,
    /// Replaces the whole `/tiktok/info` reply when set.
    info_reply: StdMutex<Option<Value>>,
}
async fn info(State(p): State<Arc<Provider>>, headers: axum::http::HeaderMap) -> Json<Value> {
    assert_eq!(headers["authorization"], "Bearer secret-token");
    assert!(headers["user-agent"].to_str().unwrap().starts_with("Mora/"));
    if let Some(reply) = p.info_reply.lock().unwrap().clone() {
        return Json(reply);
    }
    Json(
        json!({"user":{"username":"fixture_user"},"can_be_live":!p.ineligible.load(std::sync::atomic::Ordering::Relaxed)}),
    )
}
async fn start(
    State(p): State<Arc<Provider>>,
    headers: axum::http::HeaderMap,
    body: String,
) -> (axum::http::StatusCode, Json<Value>) {
    assert!(body.contains("name=\"title\"\r\n\r\nTonight"));
    assert!(body.contains("name=\"device_platform\"\r\n\r\nwin32"));
    assert!(body.contains("name=\"category\"\r\n\r\n\r\n"));
    assert!(body.contains("name=\"audience_type\"\r\n\r\n0"));
    assert_eq!(headers["authorization"], "Bearer secret-token");
    p.calls.lock().unwrap().push("start".into());
    let status = p.start_status.load(std::sync::atomic::Ordering::Relaxed);
    if status != 0 {
        return (
            axum::http::StatusCode::from_u16(status).unwrap(),
            Json(json!({"error":"secret-token"})),
        );
    }
    if p.fail_start.load(std::sync::atomic::Ordering::Relaxed) {
        return (
            axum::http::StatusCode::BAD_GATEWAY,
            Json(json!({"error":"secret-token"})),
        );
    }
    let rtmp = if p.invalid_ingest.load(std::sync::atomic::Ordering::Relaxed) {
        "nonsense"
    } else if p.plain_ingest.load(std::sync::atomic::Ordering::Relaxed) {
        "rtmp://live.example.test/app"
    } else {
        "rtmps://live.example.test/app"
    };
    (
        axum::http::StatusCode::OK,
        Json(json!({"id":"123", "rtmp":rtmp, "key":"secret-key"})),
    )
}
async fn end(State(p): State<Arc<Provider>>) -> (axum::http::StatusCode, Json<Value>) {
    p.calls.lock().unwrap().push("end".into());
    (
        if p.end_auth.load(std::sync::atomic::Ordering::Relaxed) {
            axum::http::StatusCode::UNAUTHORIZED
        } else if p.end_busy.load(std::sync::atomic::Ordering::Relaxed) {
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        } else {
            axum::http::StatusCode::OK
        },
        Json(json!({"success":!p.fail_end.load(std::sync::atomic::Ordering::Relaxed)})),
    )
}
async fn fixture() -> (
    Arc<Service>,
    Arc<Provider>,
    Arc<MemoryStore>,
    tokio::task::JoinHandle<()>,
) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let p = Arc::new(Provider::default());
    let store = Arc::new(MemoryStore::default());
    let app = Router::new()
        .route("/tiktok/info", get(info))
        .route("/tiktok/stream/start", post(start))
        .route("/tiktok/stream/{id}/end", post(end))
        .with_state(p.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let service = Service::with_store(&base, store.clone()).await.unwrap();
    (service, p, store, task)
}
fn settings() -> Settings {
    Settings {
        title: "Tonight".into(),
        category: "".into(),
        game: "Other".into(),
        adults_only: false,
    }
}

#[tokio::test]
async fn browse_games_uses_a_nonempty_provider_category_and_preserves_searches() {
    async fn category_info(
        axum::extract::Query(query): axum::extract::Query<
            std::collections::HashMap<String, String>,
        >,
        headers: axum::http::HeaderMap,
    ) -> Json<Value> {
        assert_eq!(headers["authorization"], "Bearer secret-token");
        if let Some(category) = query.get("category").filter(|s| !s.is_empty()) {
            assert!(["Other", "VALORANT"].contains(&category.as_str()));
            Json(json!({"categories":[
                {"full_name":"VALORANT","game_mask_id":"game-é beta"},
                {"full_name":"Invalid line","game_mask_id":"two\nlines"},
                {"full_name":"Too long","game_mask_id":"a".repeat(81)}
            ]}))
        } else {
            // The real provider returns account information for an empty category.
            Json(json!({"user":{"username":"fixture_user"},"can_be_live":false}))
        }
    }
    let (s, _, store, original_task) = fixture().await;
    s.connect("secret-token".into()).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/tiktok/info", get(category_info)),
        )
        .await
        .unwrap();
    });
    let service = Service::with_store(&base, store).await.unwrap();
    for query in ["", "VALORANT"] {
        let games = service.categories(query).await.unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].full_name, "VALORANT");
        assert_eq!(games[0].game_mask_id, "game-é beta");
        Settings {
            game: games[0].full_name.clone(),
            category: games[0].game_mask_id.clone(),
            ..settings()
        }
        .validate()
        .expect("a game returned by Find must be usable when saving the output");
    }
    for category in ["two\nlines".to_owned(), "a".repeat(81)] {
        assert!(Settings {
            category,
            ..settings()
        }
        .validate()
        .is_err());
    }
    assert!(service.binding().await.is_none());
    task.abort();
    original_task.abort();
}

#[tokio::test]
async fn creates_once_reuses_connection_and_ends_only_after_tail() {
    let (s, p, store, task) = fixture().await;
    s.connect("secret-token".into()).await.unwrap();
    s.observe(None, false, false).await;
    assert!(p.calls.lock().unwrap().is_empty());
    s.observe(Some(("dest", settings())), true, false).await;
    assert!(p.calls.lock().unwrap().is_empty()); // delayed opening
    s.observe(Some(("dest", settings())), true, true).await;
    assert_eq!(
        s.binding().await.unwrap().1,
        "rtmps://live.example.test/app/secret-key"
    );
    let active_record = store.read().unwrap().unwrap();
    assert!(active_record.contains("123"));
    assert!(active_record.contains("secret-token"));
    assert!(!active_record.contains("secret-key"));
    for _ in 0..3 {
        s.observe(Some(("dest", settings())), true, true).await;
    }
    assert_eq!(*p.calls.lock().unwrap(), vec!["start"]); // socket retries / republish / delay edits
    assert!(s.disconnect().await.is_err());
    s.observe(Some(("dest", settings())), true, false).await; // delayed tail still active
    assert_eq!(*p.calls.lock().unwrap(), vec!["start"]);
    s.observe(Some(("dest", settings())), false, false).await;
    assert_eq!(*p.calls.lock().unwrap(), vec!["start", "end"]);
    assert!(s.binding().await.is_none());
    assert!(!store.read().unwrap().unwrap().contains("secret-key"));
    s.observe(Some(("dest", settings())), true, true).await;
    assert_eq!(*p.calls.lock().unwrap(), vec!["start", "end", "start"]);
    let dto = serde_json::to_string(&s.snapshot().await).unwrap();
    assert!(dto.contains("fixture_user"));
    assert!(!dto.contains("secret-token"));
    assert!(!dto.contains("secret-key"));
    task.abort();
}

#[tokio::test]
async fn ambiguous_start_is_not_retried_even_after_restart() {
    let (s, p, store, task) = fixture().await;
    s.connect("secret-token".into()).await.unwrap();
    p.fail_start
        .store(true, std::sync::atomic::Ordering::Relaxed);
    s.observe(Some(("dest", settings())), true, true).await;
    s.observe(Some(("dest", settings())), true, true).await;
    s.observe(None, false, false).await;
    let recovered = Service::with_store(&s.client.base, store).await.unwrap();
    recovered
        .observe(Some(("dest", settings())), true, true)
        .await;
    assert_eq!(*p.calls.lock().unwrap(), vec!["start"]);
    let snap = recovered.snapshot().await;
    assert!(snap.needs_recovery);
    assert!(snap.error.unwrap().contains("LIVE Monitor"));
    assert!(recovered.binding().await.is_none());
    task.abort();
}

#[tokio::test]
async fn definite_start_refusal_keeps_its_cause_and_retries_once_after_reconnect() {
    for (status, cause) in [(401, "Reconnect Streamlabs"), (403, "LIVE access")] {
        let (s, p, store, task) = fixture().await;
        s.connect("secret-token".into()).await.unwrap();
        p.start_status
            .store(status, std::sync::atomic::Ordering::Relaxed);
        for _ in 0..4 {
            s.observe(Some(("dest", settings())), true, true).await;
        }
        assert_eq!(
            *p.calls.lock().unwrap(),
            vec!["start"],
            "{status}: no retry loop"
        );
        let snap = s.snapshot().await;
        assert!(
            !snap.needs_recovery,
            "{status}: a refused Start created no room"
        );
        assert!(
            snap.error.unwrap().contains(cause),
            "{status}: cause replaced"
        );
        let saved: Value = serde_json::from_str(&store.read().unwrap().unwrap()).unwrap();
        assert!(
            saved["pending"].is_null(),
            "{status}: recovery marker left behind"
        );

        p.start_status
            .store(0, std::sync::atomic::Ordering::Relaxed);
        s.connect("secret-token".into()).await.unwrap();
        s.observe(Some(("dest", settings())), true, true).await;
        assert_eq!(*p.calls.lock().unwrap(), vec!["start", "start"], "{status}");
        assert!(
            s.binding().await.is_some(),
            "{status}: reconnect did not retry"
        );
        task.abort();
    }
}

#[test]
fn settings_validate_real_content() {
    assert!(settings().validate().is_ok());
    let mut s = settings();
    s.title.clear();
    assert!(s.validate().is_err());
    s.title = "a\nsecret".into();
    assert!(s.validate().is_err());
}

#[tokio::test]
async fn invalid_ingest_still_retains_room_id_for_cleanup() {
    let (s, p, _, task) = fixture().await;
    s.connect("secret-token".into()).await.unwrap();
    p.invalid_ingest
        .store(true, std::sync::atomic::Ordering::Relaxed);
    s.observe(Some(("dest", settings())), true, true).await;
    assert!(s.binding().await.is_none());
    s.observe(None, false, false).await;
    assert_eq!(*p.calls.lock().unwrap(), vec!["start", "end"]);
    task.abort();
}

#[tokio::test]
async fn a_room_that_cannot_be_used_keeps_its_reason_and_every_watcher_sees_it() {
    let (s, p, _, task) = fixture().await;
    s.connect("secret-token".into()).await.unwrap();
    let mut state = crate::tests::app_state_gated();
    state.tiktok = Some(s.clone());
    *state.destinations.lock().await = vec![crate::Destination {
        id: "dest".into(),
        name: "TikTok".into(),
        orientation: "vertical".into(),
        tiktok: Some(settings()),
        url: String::new(),
        enabled: true,
    }];
    p.invalid_ingest
        .store(true, std::sync::atomic::Ordering::Relaxed);
    for _ in 0..3 {
        s.observe(Some(("dest", settings())), true, true).await;
        let snap = s.snapshot().await;
        assert!(snap.error.unwrap().contains("invalid stream address"));
        let seen = crate::observed_outputs(&state, Vec::new()).await;
        assert_eq!((seen.len(), seen[0].state), (1, "error"));
    }
    assert_eq!(*p.calls.lock().unwrap(), vec!["start", "end"]);
    // The next broadcast has not tried yet, so nothing is wrong with it.
    s.observe(None, false, false).await;
    assert!(crate::observed_outputs(&state, Vec::new()).await.is_empty());
    task.abort();
}

#[tokio::test]
async fn failed_end_retains_identity_and_backoff_without_duplicate_start() {
    let (s, p, store, task) = fixture().await;
    s.connect("secret-token".into()).await.unwrap();
    s.observe(Some(("dest", settings())), true, true).await;
    p.fail_end.store(true, std::sync::atomic::Ordering::Relaxed);
    s.observe(None, false, false).await;
    assert!(store.read().unwrap().unwrap().contains("123"));
    assert!(s.disconnect().await.is_err());
    s.observe(None, false, false).await;
    s.observe(Some(("dest", settings())), true, true).await;
    assert_eq!(*p.calls.lock().unwrap(), vec!["start", "end"]);
    let recovered = Service::with_store(&s.client.base, store).await.unwrap();
    p.fail_end
        .store(false, std::sync::atomic::Ordering::Relaxed);
    recovered.observe(None, false, false).await;
    assert_eq!(*p.calls.lock().unwrap(), vec!["start", "end", "end"]);
    assert!(!recovered.snapshot().await.needs_recovery);
    task.abort();
}

#[tokio::test]
async fn a_new_broadcast_gets_its_own_attempt_when_the_last_room_ends_late() {
    let (s, p, _, task) = fixture().await;
    s.connect("secret-token".into()).await.unwrap();
    s.observe(Some(("dest", settings())), true, true).await;
    p.end_busy.store(true, std::sync::atomic::Ordering::Relaxed);
    s.observe(None, false, false).await;
    p.end_busy
        .store(false, std::sync::atomic::Ordering::Relaxed);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(16)).await;
    tokio::time::resume();
    // The next broadcast is already on air when the last room's End goes through.
    s.observe(Some(("dest", settings())), true, true).await;
    s.observe(Some(("dest", settings())), true, true).await;
    assert_eq!(
        *p.calls.lock().unwrap(),
        vec!["start", "end", "end", "start"]
    );
    task.abort();
}

#[tokio::test]
async fn cancelling_a_sign_in_on_air_keeps_why_tiktok_is_off() {
    let (s, p, _, task) = fixture().await;
    s.connect("secret-token".into()).await.unwrap();
    p.invalid_ingest
        .store(true, std::sync::atomic::Ordering::Relaxed);
    s.observe(Some(("dest", settings())), true, true).await;
    s.observe(Some(("dest", settings())), true, true).await;
    let before = s.snapshot().await;
    assert_eq!(before.phase, "error");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    s.await_callback(listener, port, "verifier".into()).await;
    assert_eq!(s.snapshot().await.phase, "connecting");
    tokio::task::yield_now().await;
    s.cancel_login().await.unwrap();
    while s.snapshot().await.phase == "connecting" {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let after = s.snapshot().await;
    assert_eq!((after.phase, after.error), (before.phase, before.error));
    task.abort();
}

#[tokio::test]
async fn auth_errors_and_redirects_never_echo_secrets_or_follow_locations() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/auth",
            get(|| async { (axum::http::StatusCode::UNAUTHORIZED, "secret-token") }),
        )
        .route(
            "/redirect",
            get(|| async { axum::response::Redirect::temporary("/must-not-follow?secret-token") }),
        );
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let c = Client::new(&base).unwrap();
    for path in ["/auth", "/redirect"] {
        let e = c
            .json::<Value>(c.request(reqwest::Method::GET, path, "secret-token"))
            .await
            .unwrap_err()
            .to_string();
        assert!(!e.contains("secret-token"));
        assert!(!e.contains(&base));
        if path == "/auth" {
            assert!(e.contains("Reconnect"));
        } else {
            assert!(e.contains("could not complete"));
        }
    }
    task.abort();
}

#[tokio::test]
async fn revoked_eligibility_prevents_room_creation_and_keeps_account() {
    let (s, p, _, task) = fixture().await;
    s.connect("secret-token".into()).await.unwrap();
    p.ineligible
        .store(true, std::sync::atomic::Ordering::Relaxed);
    s.observe(Some(("dest", settings())), true, true).await;
    assert!(p.calls.lock().unwrap().is_empty());
    let snap = s.snapshot().await;
    assert!(snap.error.unwrap().contains("LIVE access"));
    assert!(!snap.needs_recovery);
    assert_eq!(snap.username.as_deref(), Some("fixture_user"));
    task.abort();
}

#[tokio::test]
async fn eligibility_recheck_updates_recovery_without_starting_a_broadcast() {
    let (s, p, _, task) = fixture().await;
    s.connect("secret-token".into()).await.unwrap();
    p.ineligible
        .store(true, std::sync::atomic::Ordering::Relaxed);
    s.check_access().await.unwrap();
    let denied = s.snapshot().await;
    assert_eq!(denied.can_be_live, Some(false));
    assert!(denied.error.unwrap().contains("LIVE access"));
    assert_eq!(denied.username.as_deref(), Some("fixture_user"));
    p.ineligible
        .store(false, std::sync::atomic::Ordering::Relaxed);
    s.check_access().await.unwrap();
    let approved = s.snapshot().await;
    assert_eq!(approved.can_be_live, Some(true));
    assert!(approved.error.is_none());
    assert!(
        p.calls.lock().unwrap().is_empty(),
        "read-only recheck never starts or ends a room"
    );
    s.observe(Some(("dest", settings())), true, true).await;
    assert!(s.binding().await.is_some());
    assert!(s.check_access().await.is_err());
    assert!(s.binding().await.is_some());
    assert_eq!(
        *p.calls.lock().unwrap(),
        vec!["start"],
        "recheck never ends an active room"
    );
    task.abort();
}

#[tokio::test]
async fn end_auth_error_waits_for_reconnection_instead_of_polling_a_revoked_token() {
    let (s, p, _, task) = fixture().await;
    s.connect("secret-token".into()).await.unwrap();
    s.observe(Some(("dest", settings())), true, true).await;
    p.end_auth.store(true, std::sync::atomic::Ordering::Relaxed);
    s.observe(None, false, false).await;
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(16)).await;
    s.observe(None, false, false).await;
    assert_eq!(*p.calls.lock().unwrap(), vec!["start", "end"]);
    s.confirm_ended().await.unwrap();
    p.end_auth
        .store(false, std::sync::atomic::Ordering::Relaxed);
    tokio::time::resume();
    s.observe(Some(("dest", settings())), true, true).await;
    s.observe(None, false, false).await;
    assert_eq!(
        *p.calls.lock().unwrap(),
        vec!["start", "end", "start", "end"]
    );
    task.abort();
}

#[tokio::test]
async fn relay_configuration_keeps_ephemeral_credentials_out_of_storage_and_ipc() {
    let (s, p, _, task) = fixture().await;
    s.connect("secret-token".into()).await.unwrap();
    let mut state = crate::tests::app_state_gated();
    state.tiktok = Some(s.clone());
    state
        .update_installing
        .store(false, std::sync::atomic::Ordering::Relaxed);
    state.ingest_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let managed = crate::Destination {
        id: "managed".into(),
        name: "TikTok".into(),
        orientation: "vertical".into(),
        tiktok: Some(settings()),
        url: String::new(),
        enabled: true,
    };
    let mut configured = state.destinations.lock().await.clone();
    configured.push(managed);
    crate::apply_destinations(
        &state,
        configured.clone(),
        configured[0].id.clone(),
        |_| async { Ok(()) },
    )
    .await
    .unwrap();
    crate::do_start(&state, 60, Some(0)).await.unwrap();
    assert!(
        p.calls.lock().unwrap().is_empty(),
        "Opening the listener must not create a room"
    );
    assert_eq!(crate::runtime_specs(&state, &configured).await.len(), 1);
    s.observe(Some(("managed", settings())), true, true).await;
    let specs = crate::runtime_specs(&state, &configured).await;
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[1].url, "rtmps://live.example.test/app/secret-key");
    let mut secrets = Vec::new();
    crate::extend_tiktok_secrets(&state, &mut secrets).await;
    let scrubbed = crate::scrub("User label secret-token secret-key".into(), &secrets);
    assert!(!scrubbed.contains("secret-token"));
    assert!(!scrubbed.contains("secret-key"));
    assert_eq!(
        specs[1].orientation,
        streamshift_relay::egress::Orientation::Vertical
    );
    let persisted = Arc::new(StdMutex::new(String::new()));
    let capture = persisted.clone();
    crate::apply_destinations(
        &state,
        configured.clone(),
        configured[0].id.clone(),
        move |saved| async move {
            *capture.lock().unwrap() = serde_json::to_string(&saved).unwrap();
            Ok(())
        },
    )
    .await
    .unwrap();
    let dto = serde_json::to_string(&crate::state_dto(&state).await).unwrap();
    for data in [dto, persisted.lock().unwrap().clone()] {
        assert!(data.contains("Tonight"));
        assert!(!data.contains("secret-token"));
        assert!(!data.contains("secret-key"));
    }
    let targets = state
        .relay
        .lock()
        .await
        .as_ref()
        .unwrap()
        .target_snapshots()
        .await;
    assert_eq!(targets.len(), 2);
    assert!(
        targets.iter().all(|t| t.state != "live"),
        "API success alone must not claim Live"
    );
    s.observe(None, false, false).await;
    assert_eq!(crate::runtime_specs(&state, &configured).await.len(), 1);
    state.relay.lock().await.take().unwrap().shutdown().await;
    assert_eq!(*p.calls.lock().unwrap(), vec!["start", "end"]);
    task.abort();
}

#[tokio::test]
async fn secure_storage_failure_prevents_start_instead_of_losing_recovery_identity() {
    #[derive(Default)]
    struct FailStore {
        memory: MemoryStore,
        fail: std::sync::atomic::AtomicBool,
    }
    impl Store for FailStore {
        fn read(&self) -> Result<Option<String>, String> {
            self.memory.read()
        }
        fn write(&self, value: String) -> Result<(), String> {
            if self.fail.load(std::sync::atomic::Ordering::Relaxed) {
                Err("Storage unavailable".into())
            } else {
                self.memory.write(value)
            }
        }
    }
    let (other, p, _, task) = fixture().await;
    let store = Arc::new(FailStore::default());
    let s = Service::with_store(&other.client.base, store.clone())
        .await
        .unwrap();
    s.connect("secret-token".into()).await.unwrap();
    store.fail.store(true, std::sync::atomic::Ordering::Relaxed);
    s.observe(Some(("dest", settings())), true, true).await;
    assert!(p.calls.lock().unwrap().is_empty());
    assert!(s.binding().await.is_none());
    assert!(s
        .snapshot()
        .await
        .error
        .unwrap()
        .contains("Storage unavailable"));
    assert!(store.read().unwrap().unwrap().contains("secret-token"));
    store
        .fail
        .store(false, std::sync::atomic::Ordering::Relaxed);
    s.observe(None, false, false).await;
    s.observe(Some(("dest", settings())), true, true).await;
    assert!(s.binding().await.is_some());
    store.fail.store(true, std::sync::atomic::Ordering::Relaxed);
    s.observe(None, false, false).await;
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(16)).await;
    s.observe(None, false, false).await;
    assert_eq!(
        *p.calls.lock().unwrap(),
        vec!["start", "end"],
        "An acknowledged End must not be sent again to compensate for a local disk failure"
    );
    task.abort();
}

#[tokio::test]
async fn slow_provider_does_not_block_status_and_response_limit_is_enforced() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let entered = Arc::new(tokio::sync::Notify::new());
    let signal = entered.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/tiktok/info", get(info))
        .route("/large", get(|| async { "x".repeat(65537) }))
        .route(
            "/tiktok/stream/start",
            post(move || {
                let signal = signal.clone();
                async move {
                    signal.notify_one();
                    std::future::pending::<String>().await
                }
            }),
        )
        .with_state(Arc::new(Provider::default()));
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let s = Service::with_store(&base, Arc::new(MemoryStore::default()))
        .await
        .unwrap();
    s.connect("secret-token".into()).await.unwrap();
    let start = s.clone();
    let request = tokio::spawn(async move {
        start.observe(Some(("dest", settings())), true, true).await;
    });
    entered.notified().await;
    let snapshot = tokio::time::timeout(std::time::Duration::from_millis(100), s.snapshot())
        .await
        .unwrap();
    assert_eq!(snapshot.phase, "preparing");
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(16)).await;
    request.await.unwrap();
    tokio::time::resume();
    let snapshot = s.snapshot().await;
    assert!(snapshot.needs_recovery);
    assert!(snapshot.error.unwrap().contains("did not complete"));
    let error = s
        .client
        .json::<Value>(s.client.request(reqwest::Method::GET, "/large", ""))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("too large"));
    server.abort();
}

#[tokio::test]
async fn managed_status_projects_provider_failures_and_real_transport_security() {
    let (s, p, _, task) = fixture().await;
    s.connect("secret-token".into()).await.unwrap();
    let mut state = crate::tests::app_state_gated();
    state.tiktok = Some(s.clone());
    *state.destinations.lock().await = vec![crate::Destination {
        id: "managed".into(),
        name: "TikTok".into(),
        orientation: "vertical".into(),
        tiktok: Some(settings()),
        url: String::new(),
        enabled: true,
    }];
    p.plain_ingest
        .store(true, std::sync::atomic::Ordering::Relaxed);
    s.observe(Some(("managed", settings())), true, true).await;
    let dto = crate::state_dto(&state).await;
    assert!(
        !dto.destinations[0].encrypted,
        "A provider's plain RTMP endpoint must not be labelled encrypted"
    );
    assert_ne!(dto.destinations[0].state, "live");
    s.observe(None, false, false).await;
    p.fail_start
        .store(true, std::sync::atomic::Ordering::Relaxed);
    s.observe(Some(("managed", settings())), true, true).await;
    let dto = crate::state_dto(&state).await;
    assert!(dto.destinations[0]
        .error
        .as_ref()
        .unwrap()
        .contains("could not complete"));
    assert_eq!(dto.destinations[0].state, "error");
    task.abort();
}

#[tokio::test]
async fn access_follows_streamlabs_scope_codes_not_only_can_be_live() {
    let (s, p, _, task) = fixture().await;
    s.connect("secret-token".into()).await.unwrap();
    let user = json!({"username":"fixture_user"});
    // (reply, can_be_live shown to the panel, error shown)
    let cases = [
        // Approved by reason code even when the older flag is absent or false.
        (json!({"user":user,"reason":1}), Some(true), None),
        (
            json!({"user":user,"reason":1,"can_be_live":false}),
            Some(true),
            None,
        ),
        (json!({"user":user,"reason":"1"}), Some(true), None),
        (
            json!({"user":user,"reason":2,"can_be_live":false}),
            None,
            Some(KEY_ONLY),
        ),
        (
            json!({"user":user,"reason":0,"can_be_live":true}),
            Some(false),
            Some(ACCESS_REQUIRED),
        ),
        (json!({"user":user,"reason":-1}), None, Some(SIGN_IN_AGAIN)),
        (json!({"info":[]}), None, Some(SIGN_IN_AGAIN)),
        (
            json!({"user":user,"reason":1,"application_status":{"status":"never_applied","timestamp":null}}),
            Some(false),
            Some(ACCESS_REQUIRED),
        ),
        (
            json!({"user":user,"reason":2,"application_status":{"status":"never_applied"}}),
            None,
            Some(KEY_ONLY),
        ),
        (
            json!({"user":user,"reason":1,"application_status":{"status":"rejected","timestamp":"2026-11-01"}}),
            Some(false),
            Some(ACCESS_REQUIRED),
        ),
        (
            json!({"user":user,"reason":1,"application_status":{"status":"rejected","timestamp":null}}),
            Some(true),
            None,
        ),
        // Replies without a reason code keep the older meaning of can_be_live.
        (json!({"user":user,"can_be_live":true}), Some(true), None),
        (json!({"user":user}), Some(false), Some(ACCESS_REQUIRED)),
        (
            json!({"user":user,"reason":7,"can_be_live":true}),
            Some(true),
            None,
        ),
    ];
    for (reply, can_be_live, error) in cases {
        *p.info_reply.lock().unwrap() = Some(reply.clone());
        s.check_access().await.unwrap();
        let snap = s.snapshot().await;
        assert_eq!(snap.can_be_live, can_be_live, "{reply}");
        assert_eq!(snap.error.as_deref(), error, "{reply}");
        assert_eq!(snap.username.as_deref(), Some("fixture_user"), "{reply}");
    }
    task.abort();
}

#[tokio::test]
async fn approved_reason_goes_live_and_a_stale_sign_in_asks_to_reconnect() {
    let (s, p, store, task) = fixture().await;
    s.connect("secret-token".into()).await.unwrap();
    let saved = store.0.lock().unwrap().clone();
    // Streamlabs asks for a new sign-in: nothing starts, and Reconnect is the way out.
    *p.info_reply.lock().unwrap() = Some(json!({"user":{"username":"fixture_user"},"reason":-1}));
    s.observe(Some(("dest", settings())), true, true).await;
    assert!(p.calls.lock().unwrap().is_empty());
    let snap = s.snapshot().await;
    assert_eq!(snap.error.as_deref(), Some(SIGN_IN_AGAIN));
    assert_eq!(snap.can_be_live, None);
    assert_eq!(
        s.connect("secret-token".into()).await.unwrap_err(),
        SIGN_IN_AGAIN
    );
    assert_eq!(
        *store.0.lock().unwrap(),
        saved,
        "a stale sign-in is not saved"
    );
    s.observe(None, false, false).await;
    // Approved by code with no can_be_live field: the room starts.
    *p.info_reply.lock().unwrap() = Some(json!({"user":{"username":"fixture_user"},"reason":1}));
    s.connect("secret-token".into()).await.unwrap();
    s.observe(Some(("dest", settings())), true, true).await;
    assert_eq!(*p.calls.lock().unwrap(), ["start"]);
    assert!(s.binding().await.is_some());
    task.abort();
}
