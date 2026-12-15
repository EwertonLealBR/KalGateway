//! Best-effort success logs. Errors, audit records and accounting never use this queue.
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc,
};
use std::thread;

struct Entry {
    model: String,
    target: String,
    status: u16,
    cached: bool,
}
pub struct AccessLog {
    every: u64,
    next: AtomicU64,
    dropped: AtomicU64,
    tx: Option<mpsc::SyncSender<Entry>>,
    worker: Option<thread::JoinHandle<()>>,
}
impl AccessLog {
    pub fn new(every: u64) -> Self {
        let mut log = Self {
            every,
            next: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            tx: None,
            worker: None,
        };
        if every > 0 {
            let (tx, rx) = mpsc::sync_channel::<Entry>(2048);
            let worker = thread::Builder::new()
                .name("proxy-access".into())
                .spawn(move || {
                    for entry in rx {
                        tracing::info!(
                            target: "kalgateway_proxy",
                            model = %entry.model,
                            target = %entry.target,
                            upstream_status = entry.status,
                            cached = entry.cached,
                            "proxied request"
                        );
                    }
                })
                .expect("start proxy access logger");
            log.worker = Some(worker);
            log.tx = Some(tx);
        }
        log
    }
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
    pub(crate) fn log(&self, model: &str, target: &str, status: u16, cached: bool) {
        if status >= 400 {
            tracing::warn!(target:"kalgateway_proxy",model,target,upstream_status=status,"upstream returned an error");
            return;
        }
        let Some(tx) = &self.tx else { return };
        if !tracing::enabled!(target:"kalgateway_proxy",tracing::Level::INFO)
            || (self.every > 1
                && !self
                    .next
                    .fetch_add(1, Ordering::Relaxed)
                    .is_multiple_of(self.every))
        {
            return;
        }
        if tx
            .try_send(Entry {
                model: model.into(),
                target: target.into(),
                status,
                cached,
            })
            .is_err()
        {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}
impl Drop for AccessLog {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
