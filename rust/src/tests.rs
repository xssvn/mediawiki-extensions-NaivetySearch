use std::io::{Read, Write};
use std::sync::mpsc;

use axum::body::Body;
use axum::http::Request;
use tempfile::TempDir;
use tower::ServiceExt;

use super::*;

fn app() -> (TempDir, App) {
    let dir = TempDir::new().unwrap();
    let engine = Arc::new(Engine::open(dir.path()).unwrap());
    (dir, App::new(engine, 1, 1))
}

fn request(path: &str, body: impl Into<Body>) -> Request<Body> {
    Request::post(path)
        .header("content-type", "application/json")
        .body(body.into())
        .unwrap()
}

fn post(addr: SocketAddr, body: &str) -> tokio::task::JoinHandle<String> {
    let body = body.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "POST /index HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    })
}

#[test]
fn cli_rejects_zero_capacity_and_invalid_intervals() {
    for (flag, value) in [
        ("--search-concurrency", "0"),
        ("--write-requests", "0"),
        ("--commit-interval-ms", "0"),
        ("--commit-interval-ms", "60001"),
    ] {
        assert!(Args::try_parse_from(["searchd", "--index", "index", flag, value]).is_err());
    }
    let args = Args::try_parse_from(["searchd", "--index", "index"]).unwrap();
    assert_eq!((args.search_concurrency, args.write_requests), (4, 2));
    assert_eq!(args.commit_interval_ms, 300);
}

#[tokio::test]
async fn overload_rejects_before_json_and_keeps_routes_independent() {
    let (_dir, app) = app();
    let routes = router(app.clone());
    let read = app.reads.clone().acquire_owned().await.unwrap();
    for path in ["/search", "/complete"] {
        let response = routes
            .clone()
            .oneshot(request(path, "invalid json"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
    let response = routes
        .clone()
        .oneshot(request("/index", r#"{"docs":[],"commit":false}"#))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let write = app.writes.clone().acquire_owned().await.unwrap();
    for path in ["/index", "/delete"] {
        let response = routes
            .clone()
            .oneshot(request(path, "invalid json"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
    let response = routes
        .clone()
        .oneshot(Request::get("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    drop((read, write));
    let response = routes.oneshot(request("/search", "{}")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(app.reads.available_permits(), 1);
    assert_eq!(app.writes.available_permits(), 1);
}

#[tokio::test]
async fn invalid_pagination_is_bad_request() {
    let (_dir, app) = app();
    let routes = router(app.clone());
    for body in [r#"{"limit":501}"#, r#"{"offset":10000}"#] {
        let response = routes
            .clone()
            .oneshot(request("/search", body))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(app.reads.available_permits(), 1);
    }
}

#[tokio::test]
async fn body_limits_are_route_specific() {
    let (_dir, app) = app();
    let routes = router(app.clone());
    let query = serde_json::json!({"query": "x".repeat(64 * 1024)}).to_string();
    let response = routes
        .clone()
        .oneshot(request("/search", query))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let body = serde_json::json!({
        "docs": [{"page_id":1,"namespace":0,"title":"Scout","text":"tower ".repeat(12_000)}],
        "commit":true,
    })
    .to_string();
    let response = routes.oneshot(request("/index", body)).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(app.engine.num_docs(), 1);
    assert_eq!(app.reads.available_permits(), 1);
    assert_eq!(app.writes.available_permits(), 1);
}

#[tokio::test]
async fn cancelled_blocking_work_retains_capacity() {
    let capacity = Arc::new(Semaphore::new(1));
    let permit = capacity.clone().acquire_owned().await.unwrap();
    let (started, ready) = oneshot::channel();
    let (release, released) = mpsc::channel();
    let task = tokio::spawn(blocking(permit, move || {
        started.send(()).unwrap();
        released.recv().unwrap();
        Ok(())
    }));
    ready.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(capacity.available_permits(), 0);
    release.send(()).unwrap();
    let _permit = tokio::time::timeout(Duration::from_secs(5), capacity.acquire())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn shutdown_drains_accepted_write_before_flushing() {
    let (dir, app) = app();
    let writer = app.writer.clone().acquire_owned().await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown, signal) = oneshot::channel();
    let (signaled, observed) = oneshot::channel();
    let server = tokio::spawn(serve(
        listener,
        app.clone(),
        Duration::from_secs(60),
        async move {
            signal.await.unwrap();
            signaled.send(()).unwrap();
        },
    ));
    let response = post(
        addr,
        r#"{"docs":[{"page_id":1,"namespace":0,"title":"Scout"}],"commit":false}"#,
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while app.writes.available_permits() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    shutdown.send(()).unwrap();
    observed.await.unwrap();
    assert!(!server.is_finished());
    drop(writer);
    assert!(response.await.unwrap().starts_with("HTTP/1.1 204"));
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!app.engine.is_dirty());
    drop(app);
    assert_eq!(Engine::open(dir.path()).unwrap().num_docs(), 1);
}

#[tokio::test]
async fn shutdown_waits_for_detached_write_before_flushing() {
    let (dir, app) = app();
    let permit = app.writes.clone().acquire_owned().await.unwrap();
    let writer = app.writer.clone().acquire_owned().await.unwrap();
    let engine = app.engine.clone();
    let (started, ready) = oneshot::channel();
    let (release, released) = mpsc::channel();
    let task = tokio::spawn(blocking((permit, writer), move || {
        started.send(()).unwrap();
        released.recv().unwrap();
        let docs =
            serde_json::from_str(r#"[{"page_id":1,"namespace":0,"title":"Scout"}]"#).unwrap();
        engine.index_docs(docs, false)
    }));
    ready.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut server = tokio::spawn(serve(
        listener,
        app.clone(),
        Duration::from_secs(60),
        async {},
    ));
    tokio::select! {
        result = &mut server => panic!("shutdown finished before detached write: {result:?}"),
        _ = tokio::time::sleep(Duration::from_millis(30)) => {}
    }
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!app.engine.is_dirty());
    drop(app);
    assert_eq!(Engine::open(dir.path()).unwrap().num_docs(), 1);
}
