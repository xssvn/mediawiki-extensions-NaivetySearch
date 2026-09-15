mod engine;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use clap::Parser;
use engine::{CompleteRequest, Engine, InDoc, SearchRequest, SCHEMA_VERSION};
use serde::Deserialize;
use tantivy::version_string;
use tokio::net::TcpListener;

#[derive(Parser)]
struct Args {
    #[arg(long, default_value = "127.0.0.1:17377")]
    bind: SocketAddr,
    #[arg(long)]
    index: PathBuf,
}

#[derive(Clone)]
struct App(Arc<Engine>);

#[tokio::main]
async fn main() {
    let args = Args::parse();
    let engine = Arc::new(Engine::open(&args.index).expect("open index"));
    let debounce = engine.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(300));
        loop {
            tick.tick().await;
            let e = debounce.clone();
            match tokio::task::spawn_blocking(move || e.commit_if_dirty()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => eprintln!("commit: {e}"),
                Err(e) => eprintln!("commit: {e}"),
            }
        }
    });
    let app = Router::new()
        .route("/health", get(health))
        .route("/index", post(index))
        .route("/delete", post(delete))
        .route("/search", post(search))
        .route("/complete", post(complete))
        .layer(DefaultBodyLimit::disable())
        .with_state(App(engine.clone()));
    let listener = TcpListener::bind(args.bind).await.expect("bind");
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = tokio::task::spawn_blocking(move || engine.commit_if_dirty()).await;
        })
        .await
        .expect("serve");
}

async fn health(State(App(engine)): State<App>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "ok": true,
        "docs": engine.num_docs(),
        "schema": SCHEMA_VERSION,
        "tantivy": version_string(),
    }))
}

#[derive(Deserialize)]
struct IndexBody {
    docs: Vec<InDoc>,
}

async fn index(
    State(App(engine)): State<App>,
    Json(body): Json<IndexBody>,
) -> Result<StatusCode, (StatusCode, String)> {
    let commit = body.docs.len() > 1;
    tokio::task::spawn_blocking(move || engine.index_docs(body.docs, commit))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct DeleteBody {
    page_ids: Vec<u64>,
}

async fn delete(
    State(App(engine)): State<App>,
    Json(body): Json<DeleteBody>,
) -> Result<StatusCode, (StatusCode, String)> {
    let commit = body.page_ids.len() > 1;
    tokio::task::spawn_blocking(move || engine.delete(&body.page_ids, commit))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn search(
    State(App(engine)): State<App>,
    Json(req): Json<SearchRequest>,
) -> Result<Json<engine::SearchResponse>, (StatusCode, String)> {
    tokio::task::spawn_blocking(move || engine.search(req))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map(Json)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

async fn complete(
    State(App(engine)): State<App>,
    Json(req): Json<CompleteRequest>,
) -> Result<Json<Vec<engine::CompleteHit>>, (StatusCode, String)> {
    tokio::task::spawn_blocking(move || engine.complete(req))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map(Json)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}
