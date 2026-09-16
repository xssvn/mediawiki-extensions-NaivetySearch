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
use engine::{
    CompleteHit, CompleteRequest, Engine, InDoc, SCHEMA_VERSION, SearchRequest, SearchResponse,
};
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

type Reject = (StatusCode, String);

fn reject(e: impl ToString) -> Reject {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> tantivy::Result<T> + Send + 'static,
) -> Result<T, Reject> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(reject)?
        .map_err(reject)
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    let engine = Arc::new(Engine::open(&args.index).expect("open index"));
    let debounce = engine.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(300));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        loop {
            tick.tick().await;
            if !debounce.is_dirty() {
                continue;
            }
            let e = debounce.clone();
            if let Err((_, e)) = blocking(move || e.commit_if_dirty()).await {
                eprintln!("commit: {e}");
            }
        }
    });
    let app = Router::new()
        .route("/health", get(health))
        .route("/index", post(index))
        .route("/delete", post(delete))
        .route("/search", post(search))
        .route("/complete", post(complete))
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024))
        .with_state(App(engine.clone()));
    let listener = TcpListener::bind(args.bind).await.expect("bind");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal(engine.clone()))
        .await
        .expect("serve");
}

async fn shutdown_signal(engine: Arc<Engine>) {
    cfg_select! {
        unix => {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("sigterm");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
        }
        _ => {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
    let _ = blocking(move || engine.commit_if_dirty()).await;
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
    commit: bool,
}

async fn index(
    State(App(engine)): State<App>,
    Json(body): Json<IndexBody>,
) -> Result<StatusCode, Reject> {
    blocking(move || engine.index_docs(body.docs, body.commit)).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct DeleteBody {
    page_ids: Vec<u64>,
    commit: bool,
}

async fn delete(
    State(App(engine)): State<App>,
    Json(body): Json<DeleteBody>,
) -> Result<StatusCode, Reject> {
    blocking(move || engine.delete(&body.page_ids, body.commit)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn search(
    State(App(engine)): State<App>,
    Json(req): Json<SearchRequest>,
) -> Result<Json<SearchResponse>, Reject> {
    Ok(Json(blocking(move || engine.search(req)).await?))
}

async fn complete(
    State(App(engine)): State<App>,
    Json(req): Json<CompleteRequest>,
) -> Result<Json<Vec<CompleteHit>>, Reject> {
    Ok(Json(blocking(move || engine.complete(req)).await?))
}
