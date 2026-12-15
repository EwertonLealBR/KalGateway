//! Separate asynchronous load generator and local inference stand-in.
//! See benchmarks/concurrency.py for the paired-run driver.
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{ensure, Result};
use axum::{body::Bytes, http::header, routing::post, Router};
use clap::{Parser, Subcommand};
use serde_json::json;
use tokio::sync::watch;

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    mode: Mode,
}

#[derive(Subcommand)]
enum Mode {
    Upstream {
        #[arg(long, default_value_t = 0)]
        delay_ms: u64,
    },
    Load {
        url: String,
        workers: usize,
        seconds: u64,
        #[arg(long, default_value = "chat")]
        workload: String,
    },
}

const ANSWER: &str = r#"{"id":"bench","model":"local","choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":10,"completion_tokens":5}}"#;
const SSE: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\ndata: [DONE]\n\n";
fn large() -> Bytes {
    Bytes::from(ANSWER.replace("\"ok\"", &format!("\"{}\"", "x".repeat(262144))))
}

async fn upstream(delay_ms: u64) -> Result<()> {
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    println!("{}", tcp.local_addr()?);
    let large = large();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |body: Bytes| {
            let large = large.clone();
            async move {
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                let body = std::str::from_utf8(&body).unwrap_or_default();
                let (mime, data) = if body.contains("\"stream\":true") {
                    ("text/event-stream", Bytes::from_static(SSE.as_bytes()))
                } else if body.contains("large-answer") {
                    ("application/json", large)
                } else {
                    ("application/json", Bytes::from_static(ANSWER.as_bytes()))
                };
                ([(header::CONTENT_TYPE, mime)], data)
            }
        }),
    );
    axum::serve(tcp, app).await?;
    Ok(())
}

#[derive(Default)]
struct Stats {
    times: Vec<u64>,
    refused: usize,
    errors: usize,
}

async fn load(url: String, workers: usize, seconds: u64, workload: String) -> Result<()> {
    ensure!(workers > 0 && seconds > 0);
    let key = std::env::var("BENCH_CALLER_KEY").unwrap_or_default();
    let (prompt, expected) = match workload.as_str() {
        "large" => ("large-answer", large()),
        "stream" => ("hi", Bytes::from_static(SSE.as_bytes())),
        "chat" | "budget" | "limits" | "journal" | "guardrail" => {
            ("hi", Bytes::from_static(ANSWER.as_bytes()))
        }
        _ => anyhow::bail!("unknown workload"),
    };
    let body = Bytes::from(serde_json::to_vec(
        &json!({"model":"bench","stream":workload=="stream","messages":[{"role":"user","content":prompt}],"max_tokens":128}),
    )?);
    let (start, signal) = watch::channel(None::<Instant>);
    let (ready, mut prepared) = tokio::sync::mpsc::channel(workers);
    let mut tasks = tokio::task::JoinSet::new();
    // Stagger client connections so listen backlog pressure is outside the
    // timed phase. The common start barrier still releases every worker.
    let warmup = Arc::new(tokio::sync::Semaphore::new(32));
    let full = Arc::new(expected);
    for _ in 0..workers {
        let (mut signal, ready, expected) = (signal.clone(), ready.clone(), full.clone());
        let warmup = warmup.clone();
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .http1_only()
            .pool_max_idle_per_host(1)
            .timeout(Duration::from_secs(30))
            .build()?;
        let req = client
            .post(&url)
            .bearer_auth(&key)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.clone())
            .build()?;
        tasks.spawn(async move {
            let once = || async {
                let r = client.execute(req.try_clone().unwrap()).await?;
                let status = r.status().as_u16();
                let answer = r.bytes().await?;
                Ok::<_, reqwest::Error>((status, answer == *expected))
            };
            let slot = warmup.acquire().await?;
            for _ in 0..3 {
                let (status, matched) = once().await?;
                ensure!(
                    status == 200 && matched,
                    "warm-up failed (HTTP {status}, expected body: {matched})"
                );
            }
            drop(slot);
            ready.send(()).await?;
            drop(ready);
            signal.changed().await?;
            let end = signal.borrow().unwrap();
            let mut stats = Stats::default();
            loop {
                let before = Instant::now();
                if before >= end {
                    break;
                }
                match once().await {
                    Ok((200, true)) => stats.times.push(before.elapsed().as_micros() as u64),
                    Ok((429 | 503, _)) => stats.refused += 1,
                    _ => stats.errors += 1,
                }
            }
            Ok::<_, anyhow::Error>(stats)
        });
    }
    drop(ready);
    for _ in 0..workers {
        if prepared.recv().await.is_none() {
            if let Some(failed) = tasks.join_next().await {
                failed??;
            }
            anyhow::bail!("load worker stopped before the start barrier");
        }
    }
    let begin = Instant::now();
    start.send(Some(begin + Duration::from_secs(seconds)))?;
    let mut total = Stats::default();
    while let Some(task) = tasks.join_next().await {
        let stats = task??;
        total.times.extend(stats.times);
        total.refused += stats.refused;
        total.errors += stats.errors;
    }
    let elapsed = begin.elapsed().as_secs_f64();
    total.times.sort_unstable();
    let n = total.times.len();
    ensure!(n > 0, "no correct responses");
    let p = |rank: usize| total.times[(n * rank).div_ceil(1000) - 1];
    println!(
        "{}",
        json!({"workers":workers,"elapsed_s":elapsed,"ok":n,"rps":n as f64/elapsed,
        "refused":total.refused,"errors":total.errors,"p50_us":p(500),"p95_us":p(950),
        "p99_us":p(990),"p999_us":p(999),"max_us":p(1000)})
    );
    Ok(())
}

#[tokio::main(worker_threads = 4)]
async fn main() -> Result<()> {
    match Cli::parse().mode {
        Mode::Upstream { delay_ms } => upstream(delay_ms).await,
        Mode::Load {
            url,
            workers,
            seconds,
            workload,
        } => load(url, workers, seconds, workload).await,
    }
}
