mod engine;

#[cfg(test)]
mod tests;

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use clap::Parser;
use engine::{
    CompleteHit, CompleteRequest, Engine, InDoc, SCHEMA_VERSION, SearchRequest, SearchResponse,
};
use serde::Deserialize;
use tantivy::version_string;
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};

#[derive(Parser)]
#[command(version)]
struct Args {
    #[arg(long, default_value = "127.0.0.1:17377")]
    bind: SocketAddr,
    #[arg(long)]
    index: PathBuf,
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u16).range(1..))]
    search_concurrency: u16,
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u16).range(1..))]
    write_requests: u16,
    #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u64).range(1..=60_000))]
    commit_interval_ms: u64,
}

#[derive(Clone)]
struct App {
    engine: Arc<Engine>,
    reads: Arc<Semaphore>,
    writes: Arc<Semaphore>,
    writer: Arc<Semaphore>,
    write_limit: u32,
}

impl App {
    fn new(engine: Arc<Engine>, reads: u16, writes: u16) -> Self {
        Self {
            engine,
            reads: Arc::new(Semaphore::new(reads.into())),
            writes: Arc::new(Semaphore::new(writes.into())),
            writer: Arc::new(Semaphore::new(1)),
            write_limit: writes.into(),
        }
    }
}

#[derive(Clone)]
struct WorkPermit(Arc<OwnedSemaphorePermit>);

type Reject = (StatusCode, String);

fn reject(e: impl ToString) -> Reject {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

async fn blocking<T: Send + 'static>(
    guard: impl Send + 'static,
    f: impl FnOnce() -> tantivy::Result<T> + Send + 'static,
) -> Result<T, Reject> {
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        f()
    })
    .await
    .map_err(reject)?
    .map_err(|e| {
        let status = if matches!(e, tantivy::TantivyError::InvalidArgument(_)) {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        (status, e.to_string())
    })
}

async fn admit(
    State(limit): State<Arc<Semaphore>>,
    mut request: Request,
    next: Next,
) -> Result<Response, Reject> {
    let permit = limit.try_acquire_owned().map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "request capacity exhausted".into(),
        )
    })?;
    let permit = Arc::new(permit);
    request.extensions_mut().insert(WorkPermit(permit.clone()));
    let response = next.run(request).await;
    drop(permit);
    Ok(response)
}

fn router(app: App) -> Router {
    let writes = Router::new()
        .route("/index", post(index))
        .route("/delete", post(delete))
        .route_layer(middleware::from_fn_with_state(app.writes.clone(), admit))
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024));
    let reads = Router::new()
        .route("/search", post(search))
        .route("/complete", post(complete))
        .route_layer(middleware::from_fn_with_state(app.reads.clone(), admit))
        .layer(DefaultBodyLimit::max(64 * 1024));
    Router::new()
        .route("/health", get(health))
        .merge(writes)
        .merge(reads)
        .with_state(app)
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    let engine = Arc::new(Engine::open(&args.index).expect("open index"));
    let listener = TcpListener::bind(args.bind).await.expect("bind");
    serve(
        listener,
        App::new(engine, args.search_concurrency, args.write_requests),
        Duration::from_millis(args.commit_interval_ms),
        shutdown_signal(),
    )
    .await
    .expect("serve and flush");
}

async fn serve(
    listener: TcpListener,
    app: App,
    commit_interval: Duration,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let debounce = app.clone();
    let (stop, mut stopped) = oneshot::channel();
    let committer = tokio::spawn(async move {
        let mut tick = tokio::time::interval(commit_interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        loop {
            tokio::select! {
                _ = &mut stopped => break,
                _ = tick.tick() => {}
            }
            if !debounce.engine.is_dirty() {
                continue;
            }
            let writer = debounce
                .writer
                .clone()
                .acquire_owned()
                .await
                .expect("writer");
            let e = debounce.engine.clone();
            if let Err((_, e)) = blocking(writer, move || e.commit_if_dirty()).await {
                eprintln!("commit: {e}");
            }
        }
    });
    let result = axum::serve(listener, router(app.clone()))
        .with_graceful_shutdown(shutdown)
        .await;
    let _ = stop.send(());
    let background = committer.await;
    let _drained = app
        .writes
        .acquire_many(app.write_limit)
        .await
        .expect("writes");
    let writer = app.writer.clone().acquire_owned().await.expect("writer");
    blocking(writer, move || app.engine.commit_if_dirty())
        .await
        .map_err(|(_, error)| std::io::Error::other(error))?;
    background.map_err(std::io::Error::other)?;
    result
}

async fn shutdown_signal() {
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
}

async fn health(State(app): State<App>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "ok": true,
        "docs": app.engine.num_docs(),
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
    State(app): State<App>,
    Extension(WorkPermit(permit)): Extension<WorkPermit>,
    Json(body): Json<IndexBody>,
) -> Result<StatusCode, Reject> {
    let writer = app.writer.acquire_owned().await.expect("writer");
    blocking((permit, writer), move || {
        app.engine.index_docs(body.docs, body.commit)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct DeleteBody {
    page_ids: Vec<u64>,
    commit: bool,
}

async fn delete(
    State(app): State<App>,
    Extension(WorkPermit(permit)): Extension<WorkPermit>,
    Json(body): Json<DeleteBody>,
) -> Result<StatusCode, Reject> {
    let writer = app.writer.acquire_owned().await.expect("writer");
    blocking((permit, writer), move || {
        app.engine.delete(&body.page_ids, body.commit)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn search(
    State(app): State<App>,
    Extension(WorkPermit(permit)): Extension<WorkPermit>,
    Json(req): Json<SearchRequest>,
) -> Result<Json<SearchResponse>, Reject> {
    Ok(Json(
        blocking(permit, move || app.engine.search(req)).await?,
    ))
}

async fn complete(
    State(app): State<App>,
    Extension(WorkPermit(permit)): Extension<WorkPermit>,
    Json(req): Json<CompleteRequest>,
) -> Result<Json<Vec<CompleteHit>>, Reject> {
    Ok(Json(
        blocking(permit, move || app.engine.complete(req)).await?,
    ))
}
