//! Separate asynchronous load generator and local inference stand-in.
//! See benchmarks/concurrency.py for the paired-run driver.
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{ensure, Result};
use axum::{
    body::{Body, Bytes},
    http::header,
    routing::post,
    Router,
};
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
        #[arg(long, default_value_t = 32)]
        chunks: usize,
        #[arg(long, default_value_t = 40)]
        first_chunk_ms: u64,
        #[arg(long, default_value_t = 10)]
        chunk_delay_ms: u64,
    },
    Load {
        url: String,
        workers: usize,
        seconds: u64,
        #[arg(long, default_value = "chat")]
        workload: String,
        #[arg(long, default_value_t = 32)]
        chunks: usize,
    },
}

const ANSWER: &str = r#"{"id":"bench","model":"local","choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":10,"completion_tokens":5}}"#;
const PRELUDE: &str =
    ": heartbeat\n\ndata: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n";
const CONTENT: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n";
const END: &str = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\ndata: [DONE]\n\n";

fn fixture(chunks: usize, first: u64, gap: u64) -> Body {
    Body::from_stream(futures_util::stream::unfold(0, move |i| async move {
        if i > chunks + 1 {
            return None;
        }
        let event = if i == 0 {
            PRELUDE
        } else if i == chunks + 1 {
            END
        } else {
            tokio::time::sleep(Duration::from_millis(if i == 1 { first } else { gap })).await;
            CONTENT
        };
        Some((
            Ok::<_, std::convert::Infallible>(Bytes::from_static(event.as_bytes())),
            i + 1,
        ))
    }))
}

// This is a closed fixture. Verify the full answer as well as the timestamp,
// so a partial response can never improve the reported percentiles.
#[derive(Default)]
struct StreamSample {
    pending: Vec<u8>,
    first: Option<u64>,
    chunks: usize,
    done: bool,
    usage: bool,
}
impl StreamSample {
    fn push(&mut self, bytes: &[u8], elapsed: u64) -> Result<()> {
        self.pending.extend_from_slice(bytes);
        while let Some(end) = self.pending.iter().position(|b| *b == b'\n') {
            let line = self.pending.drain(..=end).collect::<Vec<_>>();
            let Some(data) = std::str::from_utf8(&line)?.strip_prefix("data:") else {
                continue;
            };
            ensure!(!self.done);
            if data.trim() == "[DONE]" {
                self.done = true;
                continue;
            }
            let v: serde_json::Value = serde_json::from_str(data)?;
            if v["usage"]["completion_tokens"] == 5 {
                self.usage = true;
            }
            if let Some(content) = v["choices"][0]["delta"]["content"]
                .as_str()
                .filter(|s| !s.is_empty())
            {
                ensure!(content == "ok");
                self.first.get_or_insert(elapsed);
                self.chunks += 1;
            }
        }
        ensure!(self.pending.len() < 65536);
        Ok(())
    }
    fn finish(self, expected: usize) -> Result<u64> {
        ensure!(
            self.pending.is_empty() && self.done && self.usage && self.chunks == expected,
            "incomplete SSE fixture"
        );
        self.first.ok_or_else(|| anyhow::anyhow!("no content"))
    }
}
fn large() -> Bytes {
    Bytes::from(ANSWER.replace("\"ok\"", &format!("\"{}\"", "x".repeat(262144))))
}

async fn upstream(delay_ms: u64, chunks: usize, first: u64, gap: u64) -> Result<()> {
    ensure!((1..=10000).contains(&chunks));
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
                    ("text/event-stream", fixture(chunks, first, gap))
                } else if body.contains("large-answer") {
                    ("application/json", Body::from(large))
                } else {
                    ("application/json", Body::from(ANSWER))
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
    ttft: Vec<u64>,
    refused: usize,
    errors: usize,
}

async fn load(
    url: String,
    workers: usize,
    seconds: u64,
    workload: String,
    chunks: usize,
) -> Result<()> {
    ensure!(workers > 0 && seconds > 0);
    let key = std::env::var("BENCH_CALLER_KEY").unwrap_or_default();
    let streaming = workload == "stream";
    let (prompt, expected) = match workload.as_str() {
        "large" => ("large-answer", large()),
        "stream" => ("hi", Bytes::new()),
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
            let once = |started: Instant| {
                let (client, req, expected) = (&client, &req, &expected);
                async move {
                    let mut r = client.execute(req.try_clone().unwrap()).await?;
                    let status = r.status().as_u16();
                    let mut ttft = None;
                    let matched = if streaming && status == 200 {
                        let mut sample = StreamSample::default();
                        while let Some(chunk) = r.chunk().await? {
                            sample.push(&chunk, started.elapsed().as_micros() as u64)?;
                        }
                        ttft = Some(sample.finish(chunks)?);
                        true
                    } else {
                        r.bytes().await? == **expected
                    };
                    Ok::<_, anyhow::Error>((status, matched, ttft))
                }
            };
            let slot = warmup.acquire().await?;
            for _ in 0..3 {
                let (status, matched, _) = once(Instant::now()).await?;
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
                match once(before).await {
                    Ok((200, true, ttft)) => {
                        stats.times.push(before.elapsed().as_micros() as u64);
                        if let Some(t) = ttft {
                            stats.ttft.push(t);
                        }
                    }
                    Ok((429 | 503, _, _)) => stats.refused += 1,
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
        total.ttft.extend(stats.ttft);
        total.refused += stats.refused;
        total.errors += stats.errors;
    }
    let elapsed = begin.elapsed().as_secs_f64();
    total.times.sort_unstable();
    let n = total.times.len();
    ensure!(n > 0, "no correct responses");
    let p = |rank: usize| total.times[(n * rank).div_ceil(1000) - 1];
    let mut result = json!({"workers":workers,"elapsed_s":elapsed,"ok":n,"rps":n as f64/elapsed,
        "refused":total.refused,"errors":total.errors,"p50_us":p(500),"p95_us":p(950),
        "p99_us":p(990),"p999_us":p(999),"max_us":p(1000)});
    if streaming {
        ensure!(total.ttft.len() == n);
        total.ttft.sort_unstable();
        for rank in [50, 95, 99] {
            result[format!("ttft_p{rank}_us")] = json!(total.ttft[(n * rank).div_ceil(100) - 1]);
        }
        result["failed"] = json!(total.errors + total.refused);
    }
    println!("{result}");
    Ok(())
}

#[tokio::main(worker_threads = 4)]
async fn main() -> Result<()> {
    match Cli::parse().mode {
        Mode::Upstream {
            delay_ms,
            chunks,
            first_chunk_ms,
            chunk_delay_ms,
        } => upstream(delay_ms, chunks, first_chunk_ms, chunk_delay_ms).await,
        Mode::Load {
            url,
            workers,
            seconds,
            workload,
            chunks,
        } => load(url, workers, seconds, workload, chunks).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crlf_first_content_time_survives_every_byte_split() -> Result<()> {
        let empty = "data: {\"choices\":[{\"delta\":{\"content\":\"\"}}]}\n\n";
        let prefix = format!("{PRELUDE}{empty}{CONTENT}").replace('\n', "\r\n");
        // StreamSample consumes a data line on LF, before the blank line.
        let first_line_end = prefix.strip_suffix("\r\n").unwrap().len();
        let wire = prefix + &format!("{CONTENT}{END}").replace('\n', "\r\n");
        for split in 0..=wire.len() {
            let (head, tail) = wire.as_bytes().split_at(split);
            let mut sample = StreamSample::default();
            sample.push(head, 10)?;
            let first = (split >= first_line_end).then_some(10);
            assert_eq!(sample.first, first, "after {split} bytes");
            sample.push(tail, 20)?;
            assert_eq!(sample.finish(2)?, first.unwrap_or(20), "split at {split}");
        }
        Ok(())
    }

    #[test]
    fn partial_final_line_invalidates_a_crlf_sample() -> Result<()> {
        let wire = format!("{CONTENT}{END}").replace('\n', "\r\n");
        // A partial [DONE] leaves the stream open. A trailing fragment
        // must also fail even when the content, usage and [DONE] are present.
        let trailing = format!("{wire}data: {{");
        for incomplete in [wire.strip_suffix("]\r\n\r\n").unwrap(), &trailing] {
            let mut sample = StreamSample::default();
            sample.push(incomplete.as_bytes(), 10)?;
            assert!(sample.finish(1).is_err());
        }
        Ok(())
    }

    #[test]
    fn only_content_sets_first_and_truncated_streams_fail() {
        let mut sample = StreamSample::default();
        sample.push(PRELUDE.as_bytes(), 2).unwrap();
        assert_eq!(sample.first, None);
        sample.push(&CONTENT.as_bytes()[..12], 4).unwrap();
        assert_eq!(sample.first, None);
        sample.push(&CONTENT.as_bytes()[12..], 800).unwrap();
        sample.push(CONTENT.as_bytes(), 1200).unwrap();
        sample.push(END.as_bytes(), 1210).unwrap();
        assert_eq!(sample.finish(2).unwrap(), 800);
        for incomplete in [
            PRELUDE.to_string(),
            format!("{PRELUDE}{CONTENT}"),
            format!("{PRELUDE}{END}"),
        ] {
            let mut sample = StreamSample::default();
            sample.push(incomplete.as_bytes(), 30).unwrap();
            assert!(sample.finish(1).is_err());
        }
    }
}
