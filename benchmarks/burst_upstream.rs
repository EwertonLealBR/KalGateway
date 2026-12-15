//! Async equivalent of the Python fixture for the fixed-size burst probe.
use axum::{
    body::Bytes,
    http::header,
    routing::{get, post},
    Router,
};

#[tokio::main(worker_threads = 4)]
async fn main() -> anyhow::Result<()> {
    let answer = Bytes::from(std::env::var("BENCH_ANSWER")?);
    let app =
        Router::new()
            .route("/health", get(|| async { "ok" }))
            .route(
                "/v1/chat/completions",
                post(move |_: Bytes| async move {
                    ([(header::CONTENT_TYPE, "application/json")], answer)
                }),
            );
    let listener = tokio::net::TcpListener::bind("0.0.0.0:8000").await?;
    axum::serve(listener, app).await?;
    Ok(())
}
