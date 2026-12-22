//! Usage and cost events.
//!
//! The default writer batches a bounded memory queue. With a journal, the
//! caller waits for a local sync and the writer retries failed store batches.

mod journal;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream::{self, Stream, StreamExt};
use kalgateway_store::KalStore;
use serde_json::Value;

pub use kalgateway_store::UsageEvent;
use tokio::sync::{mpsc, oneshot};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type BoxStream = Pin<Box<dyn Stream<Item = Result<Bytes, BoxError>> + Send>>;

/// How many events may wait for the writer before new ones are dropped.
pub const DEFAULT_QUEUE_CAPACITY: usize = 4096;

/// Tokens reported by an upstream, in either wire shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cached: Option<u64>,
}

impl TokenUsage {
    pub const fn total(&self) -> u64 {
        self.input.saturating_add(self.output)
    }

    /// Read a usage object. OpenAI names the fields prompt and completion; the
    /// Messages API names them input and output.
    pub fn from_usage(value: &Value) -> Option<Self> {
        let input = value
            .get("prompt_tokens")
            .or_else(|| value.get("input_tokens"))
            .or_else(|| value.get("inputTokens"))
            .or_else(|| value.get("promptTokenCount"))
            .and_then(Value::as_u64);
        let output = value
            .get("completion_tokens")
            .or_else(|| value.get("output_tokens"))
            .or_else(|| value.get("outputTokens"))
            .or_else(|| value.get("candidatesTokenCount"))
            .and_then(Value::as_u64);
        if input.is_none() && output.is_none() {
            return None;
        }
        let cached = value
            .get("cached_tokens")
            .or_else(|| value.pointer("/prompt_tokens_details/cached_tokens"))
            .and_then(Value::as_u64);
        Some(Self {
            input: input.unwrap_or(0),
            output: output
                .unwrap_or(0)
                .saturating_add(value["thoughtsTokenCount"].as_u64().unwrap_or(0)),
            cached,
        })
    }

    /// Read the usage of a complete JSON response body.
    pub fn from_body(body: &[u8]) -> Option<Self> {
        // Skip completion text and large embedding arrays without allocating
        // a second copy of the response just to extract the usage object.
        #[derive(serde::Deserialize)]
        struct Nested {
            usage: Option<Value>,
        }
        #[derive(serde::Deserialize)]
        struct Envelope {
            usage: Option<Value>,
            #[serde(rename = "usageMetadata")]
            metadata: Option<Value>,
            response: Option<Value>,
            message: Option<Nested>,
            prompt_eval_count: Option<u64>,
            eval_count: Option<u64>,
        }
        let parsed: Envelope = serde_json::from_slice(body).ok()?;
        if let Some(input) = parsed.prompt_eval_count {
            return Some(Self {
                input,
                output: parsed.eval_count.unwrap_or(0),
                cached: None,
            });
        }
        let usage = parsed
            .usage
            .or(parsed.metadata)
            .or_else(|| parsed.message?.usage);
        Self::from_usage(
            usage
                .as_ref()
                .or_else(|| parsed.response.as_ref()?.get("usage"))?,
        )
    }
}

/// Keeps the last usage seen in complete server-sent event data lines.
#[derive(Default)]
struct UsageScanner {
    line: Vec<u8>,
    skipping: bool,
    usage: Option<TokenUsage>,
}

impl UsageScanner {
    fn push(&mut self, chunk: &[u8]) {
        for byte in chunk {
            if *byte == b'\n' {
                self.finish_line();
            } else if self.line.len() >= 1024 * 1024 {
                self.skipping = true;
            } else {
                self.line.push(*byte);
            }
        }
    }

    fn finish_line(&mut self) {
        let line = std::mem::take(&mut self.line);
        if std::mem::take(&mut self.skipping) {
            self.usage = None;
            return;
        }
        let line = String::from_utf8_lossy(&line);
        let data = line.strip_prefix("data:").unwrap_or(&line);
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            return;
        }
        if let Some(mut usage) = TokenUsage::from_body(data.as_bytes()) {
            // Anthropic splits input and output across message_start and message_delta.
            if let Some(old) = self.usage {
                usage.input = usage.input.max(old.input);
                usage.output = usage.output.max(old.output);
            }
            self.usage = Some(usage);
        }
    }

    fn finish(&mut self) -> Option<TokenUsage> {
        self.finish_line();
        self.usage
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct TapError(String);

/// Pass a byte stream through unchanged and report the usage it carried when
/// the stream ends, whether it ended cleanly or with an error.
pub fn tap_usage<S, E, F>(inner: S, on_done: F) -> BoxStream
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: std::fmt::Display + Send + 'static,
    F: FnOnce(Option<TokenUsage>) + Send + 'static,
{
    tap_usage_async(inner, move |tokens| async move { on_done(tokens) })
}

/// Finish shared accounting before forwarding EOF.
pub fn tap_usage_async<S, E, F, Fut>(inner: S, on_done: F) -> BoxStream
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: std::fmt::Display + Send + 'static,
    F: FnOnce(Option<TokenUsage>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    tap_with_cancellation(inner, move |tokens, cancelled| async move {
        if !cancelled {
            on_done(tokens).await;
        }
    })
}

// Drop can happen before the first poll or while waiting for the next chunk.
// Take the callback exactly once, including when a client stops reading.
struct StreamAccounting<
    F: FnOnce(Option<TokenUsage>, bool) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
> {
    scanner: UsageScanner,
    done: Option<F>,
}
impl<F, Fut> Drop for StreamAccounting<F, Fut>
where
    F: FnOnce(Option<TokenUsage>, bool) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    fn drop(&mut self) {
        if let Some(done) = self.done.take() {
            let finish = done(self.scanner.usage, true);
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(finish);
            }
        }
    }
}

/// Complete accounting on EOF, upstream error or downstream cancellation.
pub fn tap_with_cancellation<S, E, F, Fut>(inner: S, done: F) -> BoxStream
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: std::fmt::Display + Send + 'static,
    F: FnOnce(Option<TokenUsage>, bool) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let accounting = StreamAccounting {
        scanner: UsageScanner::default(),
        done: Some(done),
    };
    Box::pin(stream::unfold(
        (Box::pin(inner), accounting),
        |(mut inner, mut accounting)| async move {
            match inner.next().await {
                Some(Ok(chunk)) => {
                    accounting.scanner.push(&chunk);
                    Some((Ok::<Bytes, BoxError>(chunk), (inner, accounting)))
                }
                Some(Err(err)) => {
                    if let Some(done) = accounting.done.take() {
                        done(None, false).await;
                    }
                    let error: BoxError = Box::new(TapError(err.to_string()));
                    Some((Err(error), (inner, accounting)))
                }
                None => {
                    if let Some(done) = accounting.done.take() {
                        done(accounting.scanner.finish(), false).await;
                    }
                    None
                }
            }
        },
    ))
}

enum Command {
    Wake,
    // Boxed: a queued event is much larger than the control messages.
    Event(Box<UsageEvent>),
    Flush(oneshot::Sender<()>),
    Shutdown(oneshot::Sender<()>),
}

/// Optional local counters, independent of store flushes and retention.
#[derive(Default)]
pub struct UsageTotals {
    pub tokens: AtomicU64,
    pub reported: AtomicU64,
    pub cost_micros: AtomicU64,
    pub priced: AtomicU64,
}

/// The queue between the request path and the store.
pub struct UsageRecorder {
    writes: Option<mpsc::Sender<journal::Write>>,
    journal: Option<Arc<journal::Journal>>,
    totals: OnceLock<Arc<UsageTotals>>,
    queue_wait: Duration,
    sender: mpsc::Sender<Command>,
    dropped: Arc<AtomicU64>,
    written: Arc<AtomicU64>,
}

struct PendingSend<'a>(Option<&'a AtomicU64>);
impl Drop for PendingSend<'_> {
    fn drop(&mut self) {
        if let Some(counter) = self.0 {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl UsageRecorder {
    /// Opt into durable delivery. The path must be private to this process.
    pub fn journaled(
        store: Arc<dyn KalStore>,
        max_batch: usize,
        interval: Duration,
        dir: &std::path::Path,
    ) -> std::io::Result<Arc<Self>> {
        let journal = Arc::new(journal::Journal::open(dir)?);
        let (sender, receiver) = mpsc::channel(1);
        let written = Arc::new(AtomicU64::new(0));
        tokio::spawn(journal::run(
            journal.clone(),
            receiver,
            store,
            max_batch.max(1),
            interval.max(Duration::from_millis(10)),
            written.clone(),
        ));
        Ok(Arc::new(Self {
            writes: Some(journal::writer(journal.clone(), max_batch, sender.clone())?),
            journal: Some(journal),
            queue_wait: Duration::ZERO,
            totals: OnceLock::new(),
            sender,
            dropped: Arc::new(AtomicU64::new(0)),
            written,
        }))
    }

    pub fn journal_pending(&self) -> Option<u64> {
        self.journal
            .as_ref()
            .map(|j| j.pending.load(Ordering::Acquire))
    }

    /// Start the writer. It flushes when the batch is full or the interval
    /// passes, whichever comes first.
    pub fn spawn(
        store: Arc<dyn KalStore>,
        max_batch: usize,
        flush_interval: Duration,
    ) -> Arc<Self> {
        Self::with_capacity(store, max_batch, flush_interval, DEFAULT_QUEUE_CAPACITY)
    }

    /// Start the writer with an explicit queue size.
    pub fn with_capacity(
        store: Arc<dyn KalStore>,
        max_batch: usize,
        flush_interval: Duration,
        capacity: usize,
    ) -> Arc<Self> {
        Self::with_queue_wait(store, max_batch, flush_interval, capacity, Duration::ZERO)
    }

    /// Wait for capacity only when the in-memory queue is already full.
    pub fn with_queue_wait(
        store: Arc<dyn KalStore>,
        max_batch: usize,
        flush_interval: Duration,
        capacity: usize,
        queue_wait: Duration,
    ) -> Arc<Self> {
        let (sender, receiver) = mpsc::channel(capacity.max(1));
        let dropped = Arc::new(AtomicU64::new(0));
        let written = Arc::new(AtomicU64::new(0));
        tokio::spawn(run(
            receiver,
            store,
            max_batch.max(1),
            flush_interval.max(Duration::from_millis(10)),
            written.clone(),
            dropped.clone(),
        ));
        Arc::new(Self {
            writes: None,
            journal: None,
            queue_wait,
            totals: OnceLock::new(),
            sender,
            dropped,
            written,
        })
    }

    pub fn enable_totals(&self) -> Arc<UsageTotals> {
        self.totals.get_or_init(Default::default).clone()
    }

    /// Journaled delivery syncs the event before it returns. Memory-only delivery is nonblocking by default.
    pub async fn record(&self, event: UsageEvent) {
        if let Some(totals) = self.totals.get() {
            if event.input_tokens.is_some() || event.output_tokens.is_some() {
                totals.tokens.fetch_add(
                    event
                        .input_tokens
                        .unwrap_or(0)
                        .saturating_add(event.output_tokens.unwrap_or(0)),
                    Ordering::Relaxed,
                );
                totals.reported.fetch_add(1, Ordering::Relaxed);
            }
            if let Some(cost) = event.cost_micros {
                totals.cost_micros.fetch_add(cost, Ordering::Relaxed);
                totals.priced.fetch_add(1, Ordering::Relaxed);
            }
        }
        if let Some(writes) = &self.writes {
            let (ack, done) = oneshot::channel();
            if writes
                .send(journal::Write::Record(Box::new(journal::Append {
                    event,
                    ack,
                })))
                .await
                .is_err()
                || !done.await.unwrap_or(false)
            {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            return;
        }
        match self.sender.try_send(Command::Event(Box::new(event))) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(command)) if !self.queue_wait.is_zero() => {
                // Cancellation and timeout must both be visible in loss counters.
                let mut pending = PendingSend(Some(&self.dropped));
                if let Ok(Ok(())) =
                    tokio::time::timeout(self.queue_wait, self.sender.send(command)).await
                {
                    pending.0 = None;
                }
            }
            Err(_) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    async fn barrier(&self, command: Command) -> bool {
        match &self.writes {
            Some(writes) => writes.send(journal::Write::Barrier(command)).await.is_ok(),
            None => self.sender.send(command).await.is_ok(),
        }
    }

    /// Wait until the writer has attempted to flush the backlog.
    pub async fn flush(&self) {
        let (ack, wait) = oneshot::channel();
        if self.barrier(Command::Flush(ack)).await {
            let _ = wait.await;
        }
    }

    /// Wait for one final flush attempt. Uncommitted journal entries survive shutdown.
    pub async fn shutdown(&self) {
        let (ack, wait) = oneshot::channel();
        if self.barrier(Command::Shutdown(ack)).await {
            let _ = wait.await;
        }
    }

    /// Events dropped by the queue, journal or memory-only writer.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
            + self
                .journal
                .as_ref()
                .map_or(0, |j| j.quarantined.load(Ordering::Relaxed))
    }

    /// Events written to the store so far.
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }
}

async fn run(
    mut receiver: mpsc::Receiver<Command>,
    store: Arc<dyn KalStore>,
    max_batch: usize,
    interval: Duration,
    written: Arc<AtomicU64>,
    dropped: Arc<AtomicU64>,
) {
    let mut batch: Vec<UsageEvent> = Vec::with_capacity(max_batch);
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            command = receiver.recv() => match command {
                Some(Command::Wake)=>unreachable!(),
                Some(Command::Event(event)) => {
                    batch.push(*event);
                    if batch.len() >= max_batch {
                        write(&store, &mut batch, &written, &dropped).await;
                    }
                }
                Some(Command::Flush(ack)) => {
                    write(&store, &mut batch, &written, &dropped).await;
                    let _ = ack.send(());
                }
                Some(Command::Shutdown(ack)) => {
                    write(&store, &mut batch, &written, &dropped).await;
                    let _ = ack.send(());
                    break;
                }
                None => {
                    write(&store, &mut batch, &written, &dropped).await;
                    break;
                }
            },
            _ = ticker.tick() => {
                if !batch.is_empty() {
                    write(&store, &mut batch, &written, &dropped).await;
                }
            }
        }
    }
}

async fn write(
    store: &Arc<dyn KalStore>,
    batch: &mut Vec<UsageEvent>,
    written: &AtomicU64,
    dropped: &AtomicU64,
) {
    if batch.is_empty() {
        return;
    }
    match store.insert_usage_events(batch).await {
        Ok(rows) => {
            written.fetch_add(rows, Ordering::Relaxed);
        }
        Err(err) => {
            dropped.fetch_add(batch.len() as u64, Ordering::Relaxed);
            tracing::warn!(
                error = %err,
                events = batch.len(),
                "usage flush failed; these events are lost"
            );
        }
    }
    batch.clear();
}

#[cfg(test)]
mod tests {
    use super::{tap_usage, TokenUsage, UsageRecorder};
    use bytes::Bytes;
    use futures_util::stream::{self, StreamExt};
    use kalgateway_store::{KalStore, LibsqlStore, StoreTarget, UsageEvent};
    use serde_json::json;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn usage_is_read_in_both_wire_shapes() {
        let openai = json!({ "prompt_tokens": 7, "completion_tokens": 3, "cached_tokens": 2 });
        let usage = TokenUsage::from_usage(&openai).expect("openai usage");
        assert_eq!(usage.input, 7);
        assert_eq!(usage.output, 3);
        assert_eq!(usage.cached, Some(2));
        assert_eq!(usage.total(), 10);

        let anthropic = json!({ "input_tokens": 5, "output_tokens": 4 });
        let usage = TokenUsage::from_usage(&anthropic).expect("anthropic usage");
        assert_eq!(usage.input, 5);
        assert_eq!(usage.output, 4);
        assert_eq!(usage.cached, None);

        assert!(TokenUsage::from_usage(&json!({ "other": 1 })).is_none());
    }

    #[test]
    fn usage_is_read_from_a_whole_body() {
        let body = br#"{"id":"x","usage":{"prompt_tokens":1,"completion_tokens":2}}"#;
        let usage = TokenUsage::from_body(body).expect("usage");
        assert_eq!(usage.total(), 3);
        assert!(TokenUsage::from_body(b"not json").is_none());
        assert!(TokenUsage::from_body(br#"{"id":"x"}"#).is_none());
    }

    #[tokio::test]
    async fn the_tap_passes_bytes_through_and_reports_usage() {
        let chunks = vec![
            Ok::<Bytes, std::io::Error>(Bytes::from_static(
                br#"data: {"choices":[{"delta":{"content":"Hi"}}]}

"#,
            )),
            Ok(Bytes::from_static(
                br#"data: {"usage":{"prompt_tokens":7,"completion_tokens":3}}

data: [DONE]

"#,
            )),
        ];
        let seen = Arc::new(std::sync::Mutex::new(None));
        let sink = seen.clone();

        let tapped = tap_usage(stream::iter(chunks), move |usage| {
            *sink.lock().expect("lock") = usage;
        });
        let collected: Vec<Bytes> = tapped.map(|chunk| chunk.expect("chunk")).collect().await;

        assert_eq!(collected.len(), 2, "every chunk is forwarded once");
        assert!(collected[0].starts_with(b"data:"));
        let usage = seen.lock().expect("lock").expect("usage was reported");
        assert_eq!(usage.input, 7);
        assert_eq!(usage.output, 3);
    }

    #[tokio::test]
    async fn a_stream_that_never_reports_usage_still_ends() {
        let chunks = vec![Ok::<Bytes, std::io::Error>(Bytes::from_static(
            br#"data: {"choices":[]}

"#,
        ))];
        let seen = Arc::new(std::sync::Mutex::new(Some(TokenUsage::default())));
        let sink = seen.clone();

        let tapped = tap_usage(stream::iter(chunks), move |usage| {
            *sink.lock().expect("lock") = usage;
        });
        let collected: Vec<Bytes> = tapped.map(|chunk| chunk.expect("chunk")).collect().await;

        assert_eq!(collected.len(), 1);
        assert!(seen.lock().expect("lock").is_none());
    }

    fn event(id: &str) -> UsageEvent {
        UsageEvent {
            id: id.to_string(),
            at: "2026-01-01T00:00:00Z".to_string(),
            request_id: format!("req-{id}"),
            api_key_id: Some("key-1".to_string()),
            model_id: Some("alpha".to_string()),
            provider: Some("openai".to_string()),
            upstream_model: Some("gpt-4o-mini".to_string()),
            input_tokens: Some(10),
            output_tokens: Some(5),
            cached_tokens: None,
            cost_micros: Some(42),
            status: "200".to_string(),
            latency_ms: Some(12),
            error: None,
        }
    }

    async fn store(dir: &tempfile::TempDir) -> Arc<dyn KalStore> {
        let path = dir.path().join("kalgateway.db");
        let store = LibsqlStore::open(&StoreTarget::Local {
            path: path.to_string_lossy().into_owned(),
        })
        .await
        .expect("open store");
        store.migrate().await.expect("migrate");
        Arc::new(store)
    }

    #[tokio::test]
    async fn grouped_journal_replays_complete_lines_after_a_torn_write() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool");
        let db = store(&dir).await;
        std::fs::create_dir(&spool).unwrap();
        let mut bytes = serde_json::to_vec(&event("survives")).unwrap();
        bytes.extend_from_slice(b"\n{");
        std::fs::write(spool.join("partial.writing"), bytes).unwrap();
        let recorder =
            UsageRecorder::journaled(db.clone(), 128, Duration::from_secs(60), &spool).unwrap();
        // Finish initial recovery before observing the below-threshold backlog.
        recorder.flush().await;
        futures_util::future::join_all((0..64).map(|i| recorder.record(event(&i.to_string()))))
            .await;
        assert!(recorder.journal_pending().unwrap() >= 64);
        let segments = std::fs::read_dir(&spool)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|v| v == "pending"))
            .count();
        assert!(segments > 0 && segments < 64);
        recorder.shutdown().await;
        assert_eq!(recorder.dropped(), 1);
        assert_eq!(db.usage_events(100).await.unwrap().len(), 65);
    }

    #[tokio::test]
    async fn durable_delivery_survives_store_failure_restart_and_duplicate_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("events");
        let db = Arc::new(
            LibsqlStore::open(&StoreTarget::Local {
                path: dir
                    .path()
                    .join("unmigrated.db")
                    .to_string_lossy()
                    .into_owned(),
            })
            .await
            .unwrap(),
        );
        let interval = Duration::from_secs(60);
        let recorder = UsageRecorder::journaled(db.clone(), 2, interval, &spool).unwrap();
        assert!(UsageRecorder::journaled(db.clone(), 2, interval, &spool).is_err());
        recorder.record(event("recover")).await;
        recorder.flush().await;
        assert_eq!(recorder.journal_pending(), Some(1));
        recorder.shutdown().await;
        drop(recorder);
        db.migrate().await.unwrap();
        std::fs::write(spool.join("partial.writing"), b"{").unwrap();
        std::fs::write(spool.join("bad.pending"), b"bad").unwrap();
        std::fs::write(
            spool.join("synced.writing"),
            serde_json::to_vec(&event("synced")).unwrap(),
        )
        .unwrap();
        let recorder = UsageRecorder::journaled(db.clone(), 2, interval, &spool).unwrap();
        recorder.record(event("recover")).await;
        recorder.record(event("another")).await;
        recorder.flush().await;
        assert_eq!(recorder.journal_pending(), Some(0));
        assert_eq!(db.usage_events(20).await.unwrap().len(), 3);
        assert_eq!(recorder.dropped(), 2);
        assert!(spool.join("bad.incomplete").exists());
        assert!(spool.join("partial.incomplete").exists());
        recorder.shutdown().await;
    }

    #[tokio::test]
    async fn events_reach_the_store_in_batches() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = store(&dir).await;
        let recorder = UsageRecorder::spawn(store.clone(), 10, Duration::from_secs(60));

        recorder.record(event("a")).await;
        recorder.record(event("b")).await;
        recorder.flush().await;

        let events = store.usage_events(10).await.expect("usage");
        assert_eq!(events.len(), 2);
        assert_eq!(recorder.written(), 2);
        assert_eq!(recorder.dropped(), 0);
    }

    #[tokio::test]
    async fn shutdown_writes_what_is_still_queued_before_it_returns() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = store(&dir).await;
        let recorder = UsageRecorder::spawn(store.clone(), 10, Duration::from_secs(60));

        recorder.record(event("queued")).await;
        recorder.shutdown().await;

        assert_eq!(
            recorder.written(),
            1,
            "the queued event was written before shutdown returned"
        );
        assert_eq!(store.usage_events(10).await.expect("usage").len(), 1);
    }

    #[tokio::test]
    async fn the_same_event_twice_is_stored_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = store(&dir).await;
        let recorder = UsageRecorder::spawn(store.clone(), 10, Duration::from_secs(60));

        recorder.record(event("same")).await;
        recorder.record(event("same")).await;
        recorder.flush().await;

        assert_eq!(store.usage_events(10).await.expect("usage").len(), 1);
    }

    #[tokio::test]
    async fn a_full_queue_drops_instead_of_blocking() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = store(&dir).await;
        let recorder =
            UsageRecorder::with_capacity(store.clone(), 1000, Duration::from_secs(60), 1);

        // The writer is busy with the first event while these are queued.
        for id in ["a", "b", "c"] {
            recorder.record(event(id)).await;
        }
        recorder.flush().await;

        assert!(recorder.dropped() > 0, "the queue could not hold them all");
        let stored = store.usage_events(10).await.expect("usage").len() as u64;
        assert_eq!(stored + recorder.dropped(), 3);
    }
    #[tokio::test]
    async fn waiting_on_a_full_queue_preserves_events_and_counts_timeouts() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir).await;
        let recorder = UsageRecorder::with_queue_wait(
            store.clone(),
            500,
            Duration::from_secs(60),
            1,
            Duration::from_millis(100),
        );
        for i in 0..1000 {
            recorder.record(event(&i.to_string())).await;
        }
        recorder.flush().await;
        assert_eq!(recorder.dropped(), 0);
        assert_eq!(recorder.written(), 1000);
        assert_eq!(store.usage_events(1000).await.unwrap().len(), 1000);
        let _reserved = recorder.sender.reserve().await.unwrap();
        recorder.record(event("overflow")).await;
        assert_eq!(recorder.dropped(), 1);
        let blocked = tokio::spawn({
            let writer = recorder.clone();
            async move { writer.record(event("cancelled")).await }
        });
        tokio::task::yield_now().await;
        blocked.abort();
        let _ = blocked.await;
        assert_eq!(recorder.dropped(), 2);
    }
}
