//! A private spool per gateway. A durable record exists before notifying the
//! writer. Replaying a committed event is safe because usage_events.id is unique.
use super::*;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

pub(super) struct Journal {
    dir: PathBuf,
    _lock: File,
    pub pending: Arc<AtomicU64>,
    pub quarantined: AtomicU64,
}

fn create(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

impl Journal {
    pub fn open(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(".writer.lock"))?;
        lock.try_lock().map_err(|e| {
            io::Error::other(format!(
                "usage journal is already in use or cannot be locked: {e}"
            ))
        })?;
        let mut quarantined = 0;
        let mut pending = 0;
        // Collect names before renaming so each segment is visited just once.
        let files = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
        for entry in files {
            let path = entry.path();
            if !matches!(
                path.extension().and_then(|v| v.to_str()),
                Some("writing" | "pending")
            ) {
                continue;
            }
            let (records, damaged) = decode(&path)?;
            if damaged {
                quarantined += 1;
                tracing::error!(?path, "quarantined damaged usage segment");
                // Publish the readable records before moving the damaged file.
                // A crash between the two operations can only cause idempotent replay.
                if !records.is_empty() {
                    let recovered = dir.join(format!("{}.pending", kalgateway_core::new_id()));
                    write_segment(&recovered, records.iter())?;
                    sync_dir(dir)?;
                }
                fs::rename(&path, path.with_extension("incomplete"))?;
            } else if path.extension().is_some_and(|v| v == "writing") {
                fs::rename(&path, path.with_extension("pending"))?;
            }
            pending += records.len() as u64;
        }
        sync_dir(dir)?;
        Ok(Self {
            dir: dir.to_owned(),
            quarantined: AtomicU64::new(quarantined),
            _lock: lock,
            pending: Arc::new(AtomicU64::new(pending)),
        })
    }

    fn append(&self, group: &[Append]) -> io::Result<()> {
        let path = self
            .dir
            .join(format!("{}.writing", kalgateway_core::new_id()));
        write_segment(&path, group.iter().map(|a| &a.event))?;
        let count = group.len() as u64;
        self.pending.fetch_add(count, Ordering::Release);
        if let Err(error) = fs::rename(&path, path.with_extension("pending")) {
            self.pending.fetch_sub(count, Ordering::Release);
            return Err(error);
        }
        sync_dir(&self.dir)
    }

    async fn drain(
        &self,
        store: &dyn KalStore,
        batch_size: usize,
        written: &AtomicU64,
    ) -> io::Result<()> {
        let mut remaining = self.pending.load(Ordering::Acquire);
        while remaining > 0 {
            let dir = self.dir.clone();
            let (paths, events) =
                tokio::task::spawn_blocking(move || read_batch(&dir, batch_size)).await??;
            if events.is_empty() {
                break;
            }
            let rows = store
                .insert_usage_events(&events)
                .await
                .map_err(io::Error::other)?;
            written.fetch_add(rows, Ordering::Relaxed);
            remaining = remaining.saturating_sub(events.len() as u64);
            let dir = self.dir.clone();
            let pending = self.pending.clone();
            tokio::task::spawn_blocking(move || {
                for (path, n) in paths {
                    fs::remove_file(path)?;
                    pending.fetch_sub(n, Ordering::Release);
                }
                sync_dir(&dir)
            })
            .await??;
        }
        Ok(())
    }
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn write_segment<'a>(path: &Path, events: impl Iterator<Item = &'a UsageEvent>) -> io::Result<()> {
    let mut file = io::BufWriter::new(create(path)?);
    for event in events {
        serde_json::to_writer(&mut file, event)?;
        file.write_all(b"\n")?;
    }
    file.flush()?;
    file.get_ref().sync_all()
}

fn decode(path: &Path) -> io::Result<(Vec<UsageEvent>, bool)> {
    let bytes = fs::read(path)?;
    let mut events = Vec::new();
    let mut damaged = false;
    for line in bytes.split(|b| *b == b'\n').filter(|s| !s.is_empty()) {
        match serde_json::from_slice(line) {
            Ok(event) => events.push(event),
            Err(_) => damaged = true,
        }
    }
    Ok((events, damaged || bytes.iter().all(u8::is_ascii_whitespace)))
}

type Batch = (Vec<(PathBuf, u64)>, Vec<UsageEvent>);
fn read_batch(dir: &Path, limit: usize) -> io::Result<Batch> {
    let mut paths = Vec::new();
    let mut events = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if !path.extension().is_some_and(|v| v == "pending") {
            continue;
        }
        let (group, damaged) = decode(&path)?;
        if damaged {
            return Err(io::Error::other(
                "damaged journal segment, restart to recover",
            ));
        }
        paths.push((path, group.len() as u64));
        events.extend(group);
        if events.len() >= limit {
            break;
        }
    }
    Ok((paths, events))
}

pub(super) struct Append {
    pub event: UsageEvent,
    pub ack: oneshot::Sender<bool>,
}
pub(super) enum Write {
    Record(Box<Append>),
    Barrier(Command),
}

// This thread owns all fsyncs on the acknowledgement path. Under load, requests
// arriving during one sync naturally form the next group, without a sleep.
pub(super) fn writer(
    journal: Arc<Journal>,
    batch: usize,
    notify: mpsc::Sender<Command>,
) -> io::Result<mpsc::Sender<Write>> {
    let (tx, mut rx) = mpsc::channel(DEFAULT_QUEUE_CAPACITY);
    std::thread::Builder::new()
        .name("usage-journal".into())
        .spawn(move || {
            let mut group = Vec::with_capacity(batch.clamp(1, 512));
            while let Some(mut item) = rx.blocking_recv() {
                loop {
                    let barrier = match item {
                        Write::Record(event) => {
                            group.push(*event);
                            None
                        }
                        Write::Barrier(command) => Some(command),
                    };
                    if barrier.is_none() && group.len() < batch.clamp(1, 512) {
                        if let Ok(next) = rx.try_recv() {
                            item = next;
                            continue;
                        }
                    }
                    if !group.is_empty() {
                        let result = journal.append(&group);
                        if let Err(error) = &result {
                            tracing::error!(%error,"usage journal append failed");
                        } else {
                            let _ = notify.try_send(Command::Wake);
                        }
                        for event in group.drain(..) {
                            let _ = event.ack.send(result.is_ok());
                        }
                    }
                    if let Some(command) = barrier {
                        if matches!(command, Command::Shutdown(_)) {
                            drop(journal);
                            let _ = notify.blocking_send(command);
                            return;
                        }
                        let _ = notify.blocking_send(command);
                    }
                    break;
                }
            }
        })?;
    Ok(tx)
}

pub(super) async fn run(
    journal: Arc<Journal>,
    mut rx: mpsc::Receiver<Command>,
    store: Arc<dyn KalStore>,
    batch: usize,
    interval: Duration,
    written: Arc<AtomicU64>,
) {
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Complete recovery before acknowledging any flush barrier.
    let mut failed = match journal.drain(store.as_ref(), batch, &written).await {
        Ok(()) => false,
        Err(error) => {
            tracing::error!(%error,"usage recovery failed, retaining backlog");
            true
        }
    };
    loop {
        let (stop, ack) = tokio::select! {
            command = rx.recv() => match command {
                Some(Command::Flush(ack)) => (false, Some(ack)),
                Some(Command::Shutdown(ack)) => (true, Some(ack)),
                Some(Command::Wake) if failed || journal.pending.load(Ordering::Acquire) < batch as u64 => continue,
                Some(Command::Wake) => (false, None),
                Some(Command::Event(_)) => unreachable!(),
                None => (true, None),
            },
            _ = ticker.tick() => (false, None)
        };
        failed = match journal.drain(store.as_ref(), batch, &written).await {
            Ok(()) => false,
            Err(error) => {
                tracing::error!(%error,"usage flush failed, keeping journal for retry");
                true
            }
        };
        if stop {
            drop(journal);
            if let Some(ack) = ack {
                let _ = ack.send(());
            }
            return;
        }
        if let Some(ack) = ack {
            let _ = ack.send(());
        }
    }
}
