//! A bounded diagnostics queue. Only its worker touches the filesystem or stderr.
use std::{
    collections::VecDeque,
    io::{self, Write},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering},
        mpsc, Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use tracing_subscriber::fmt::writer::MakeWriter;

const MAX_RECORD_BYTES: usize = 64 * 1024;
const MAX_QUEUE_BYTES: usize = 4 * 1024 * 1024;
const MAX_QUEUE_RECORDS: usize = 256;
const RETRY_INTERVAL: Duration = Duration::from_secs(1);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, serde::Serialize)]
pub(crate) struct LogStatus {
    pub state: &'static str,
    pub queued_records: usize,
    pub queued_bytes: usize,
    pub dropped_records: u64,
    pub dropped_important: u64,
    pub oversized_records: u64,
    pub write_failures: u64,
    pub last_error: Option<&'static str>,
    pub shutdown_timed_out: bool,
}
impl Default for LogStatus {
    fn default() -> Self {
        Self {
            state: "starting",
            queued_records: 0,
            queued_bytes: 0,
            dropped_records: 0,
            dropped_important: 0,
            oversized_records: 0,
            write_failures: 0,
            last_error: None,
            shutdown_timed_out: false,
        }
    }
}
#[derive(Default)]
pub(super) struct Health {
    available: AtomicBool,
    running: AtomicBool,
    closed: AtomicBool,
    queued_records: AtomicUsize,
    queued_bytes: AtomicUsize,
    dropped: AtomicU64,
    important_dropped: AtomicU64,
    oversized: AtomicU64,
    failures: AtomicU64,
    error: AtomicU8,
    timed_out: AtomicBool,
}
impl Health {
    pub(super) fn snapshot(&self) -> LogStatus {
        LogStatus {
            state: if !self.running.load(Ordering::Relaxed) {
                if self.closed.load(Ordering::Relaxed) {
                    "stopped"
                } else {
                    "unavailable"
                }
            } else if self.available.load(Ordering::Relaxed) {
                "writing"
            } else if self.error.load(Ordering::Relaxed) == 0 {
                "starting"
            } else {
                "unavailable"
            },
            queued_records: self.queued_records.load(Ordering::Relaxed),
            queued_bytes: self.queued_bytes.load(Ordering::Relaxed),
            dropped_records: self.dropped.load(Ordering::Relaxed),
            dropped_important: self.important_dropped.load(Ordering::Relaxed),
            oversized_records: self.oversized.load(Ordering::Relaxed),
            write_failures: self.failures.load(Ordering::Relaxed),
            last_error: match self.error.load(Ordering::Relaxed) {
                0 => None,
                1 => Some("permission_denied"),
                2 => Some("storage_full"),
                3 => Some("write_failed"),
                _ => Some("worker_stopped"),
            },
            shutdown_timed_out: self.timed_out.load(Ordering::Relaxed),
        }
    }
    fn failed(&self, error: &io::Error) {
        self.available.store(false, Ordering::Relaxed);
        self.failures.fetch_add(1, Ordering::Relaxed);
        self.error.store(
            match error.kind() {
                io::ErrorKind::PermissionDenied => 1,
                io::ErrorKind::StorageFull => 2,
                _ => 3,
            },
            Ordering::Relaxed,
        );
    }
    fn recovered(&self) {
        self.available.store(true, Ordering::Relaxed);
    }
    fn dropped(&self, important: bool) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
        if important {
            self.important_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
    pub(super) fn omitted(&self, important: bool, oversized: bool) {
        if oversized {
            self.oversized.fetch_add(1, Ordering::Relaxed);
        }
        self.dropped(important);
    }
}
struct Record {
    bytes: Vec<u8>,
    important: bool,
}
#[derive(Default)]
struct Pending {
    records: VecDeque<Record>,
    bytes: usize,
    closed: bool,
}
struct Queue {
    pending: Mutex<Pending>,
    wake: Condvar,
    health: Arc<Health>,
    max_records: usize,
    max_bytes: usize,
}
#[derive(Clone)]
pub(super) struct BackgroundWriter {
    queue: Arc<Queue>,
}
pub(crate) struct WorkerGuard {
    queue: Arc<Queue>,
    done: mpsc::Receiver<()>,
    thread: Option<thread::JoinHandle<()>>,
    finished: bool,
}
impl BackgroundWriter {
    pub(super) fn start<W, F>(
        factory: F,
        health: Arc<Health>,
        stderr: bool,
    ) -> io::Result<(Self, WorkerGuard)>
    where
        W: Write + Send + 'static,
        F: FnMut() -> io::Result<W> + Send + 'static,
    {
        Self::start_with_limits(factory, health, stderr, MAX_QUEUE_RECORDS, MAX_QUEUE_BYTES)
    }
    fn start_with_limits<W, F>(
        factory: F,
        health: Arc<Health>,
        stderr: bool,
        max_records: usize,
        max_bytes: usize,
    ) -> io::Result<(Self, WorkerGuard)>
    where
        W: Write + Send + 'static,
        F: FnMut() -> io::Result<W> + Send + 'static,
    {
        let queue = Arc::new(Queue {
            pending: Mutex::new(Pending::default()),
            wake: Condvar::new(),
            health,
            max_records,
            max_bytes,
        });
        let worker_queue = queue.clone();
        let (done_tx, done) = mpsc::channel();
        queue.health.running.store(true, Ordering::Relaxed);
        let thread = thread::Builder::new()
            .name("mora-logs".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(&worker_queue, factory, stderr)
                }));
                if result.is_err() {
                    worker_queue
                        .health
                        .available
                        .store(false, Ordering::Relaxed);
                    worker_queue.health.error.store(4, Ordering::Relaxed);
                    let mut pending = worker_queue
                        .pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    pending.closed = true;
                    for record in pending.records.drain(..) {
                        worker_queue.health.dropped(record.important);
                    }
                    pending.bytes = 0;
                    publish_depth(&worker_queue, &pending);
                }
                worker_queue.health.running.store(false, Ordering::Relaxed);
                let _ = done_tx.send(());
            });
        match thread {
            Ok(thread) => Ok((
                Self {
                    queue: queue.clone(),
                },
                WorkerGuard {
                    queue,
                    done,
                    thread: Some(thread),
                    finished: false,
                },
            )),
            Err(error) => {
                queue.health.running.store(false, Ordering::Relaxed);
                queue.health.error.store(4, Ordering::Relaxed);
                Err(error)
            }
        }
    }
    fn enqueue(&self, bytes: Vec<u8>, important: bool) {
        // Diagnostics must not wait for another emitter or a busy worker.
        let Ok(mut pending) = self.queue.pending.try_lock() else {
            self.queue.health.dropped(important);
            return;
        };
        // Reserve one quarter of admission capacity for warnings and errors.
        let record_limit = if important {
            self.queue.max_records
        } else {
            self.queue.max_records * 3 / 4
        };
        let byte_limit = if important {
            self.queue.max_bytes
        } else {
            self.queue.max_bytes * 3 / 4
        };
        if pending.closed
            || pending.records.len() >= record_limit
            || pending.bytes.saturating_add(bytes.len()) > byte_limit
        {
            self.queue.health.dropped(important);
            return;
        }
        pending.bytes += bytes.len();
        pending.records.push_back(Record { bytes, important });
        publish_depth(&self.queue, &pending);
        self.queue.wake.notify_one();
    }
}
fn publish_depth(queue: &Queue, pending: &Pending) {
    queue
        .health
        .queued_records
        .store(pending.records.len(), Ordering::Relaxed);
    queue
        .health
        .queued_bytes
        .store(pending.bytes, Ordering::Relaxed);
}
pub(super) struct RecordWriter {
    writer: BackgroundWriter,
    bytes: Vec<u8>,
    oversized: bool,
    important: bool,
}
impl Write for RecordWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.oversized {
            if self.bytes.len().saturating_add(buf.len()) <= MAX_RECORD_BYTES {
                self.bytes.extend_from_slice(buf);
            } else {
                self.oversized = true;
                self.bytes.clear();
            }
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Drop for RecordWriter {
    fn drop(&mut self) {
        if self.oversized {
            self.writer
                .queue
                .health
                .oversized
                .fetch_add(1, Ordering::Relaxed);
            self.writer.queue.health.dropped(self.important);
        } else if !self.bytes.is_empty() {
            self.writer
                .enqueue(std::mem::take(&mut self.bytes), self.important);
        }
    }
}
impl<'a> MakeWriter<'a> for BackgroundWriter {
    type Writer = RecordWriter;
    fn make_writer(&'a self) -> Self::Writer {
        RecordWriter {
            writer: self.clone(),
            bytes: Vec::new(),
            oversized: false,
            important: false,
        }
    }
    fn make_writer_for(&'a self, metadata: &tracing::Metadata<'_>) -> Self::Writer {
        let mut writer = self.make_writer();
        writer.important = matches!(
            *metadata.level(),
            tracing::Level::WARN | tracing::Level::ERROR
        );
        writer
    }
}
fn run<W, F>(queue: &Queue, mut factory: F, stderr: bool)
where
    W: Write,
    F: FnMut() -> io::Result<W>,
{
    let mut sink = None;
    let mut next_open = Instant::now();
    loop {
        if sink.is_none() && Instant::now() >= next_open {
            match factory() {
                Ok(writer) => {
                    sink = Some(writer);
                    queue.health.recovered();
                }
                Err(error) => {
                    queue.health.failed(&error);
                    eprintln!("Mora file logging unavailable; check Health diagnostics");
                }
            }
            next_open = Instant::now() + RETRY_INTERVAL;
        }
        let record = {
            let mut pending = queue.pending.lock().unwrap_or_else(|e| e.into_inner());
            if pending.records.is_empty() && !pending.closed {
                // Without a sink, wake exactly when the next open is due. A fixed interval
                // could return a moment early, find the retry not yet due, and wait a whole
                // second more, doubling the retry interval.
                let wait = if sink.is_none() {
                    next_open.saturating_duration_since(Instant::now())
                } else {
                    RETRY_INTERVAL
                };
                pending = queue
                    .wake
                    .wait_timeout(pending, wait)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            let record = pending.records.pop_front();
            if let Some(record) = &record {
                pending.bytes -= record.bytes.len();
            }
            publish_depth(queue, &pending);
            if record.is_none() && pending.closed {
                break;
            }
            record
        };
        let Some(record) = record else {
            continue;
        };
        let result = sink.as_mut().map(|sink| sink.write_all(&record.bytes));
        match result {
            Some(Ok(())) => queue.health.recovered(),
            Some(Err(error)) => {
                queue.health.failed(&error);
                queue.health.dropped(record.important);
                sink = None;
                next_open = Instant::now() + RETRY_INTERVAL;
            }
            None => queue.health.dropped(record.important),
        }
        if stderr || !queue.health.available.load(Ordering::Relaxed) {
            let _ = io::stderr().write_all(&record.bytes);
        }
    }
    if let Some(mut sink) = sink {
        if let Err(error) = sink.flush() {
            queue.health.failed(&error);
        }
    }
}
impl WorkerGuard {
    pub(crate) fn shutdown(&mut self) -> bool {
        self.shutdown_with_timeout(SHUTDOWN_TIMEOUT)
    }
    fn shutdown_with_timeout(&mut self, timeout: Duration) -> bool {
        if self.finished {
            return !self.queue.health.timed_out.load(Ordering::Relaxed);
        }
        {
            let mut pending = self.queue.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.closed = true;
            self.queue.health.closed.store(true, Ordering::Relaxed);
            self.queue.wake.notify_one();
        }
        self.finished = true;
        if self.done.recv_timeout(timeout).is_ok() {
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            true
        } else {
            self.queue.health.timed_out.store(true, Ordering::Relaxed);
            eprintln!("Mora log flush timed out; pending diagnostics may be lost");
            // An OS write cannot be cancelled safely. Do not hang app close/update on it.
            self.thread.take();
            false
        }
    }
}
impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// unit: a stuck or slow log sink injected at the worker seam.
#[cfg(test)]
mod tests {
    use super::*;
    struct BlockedSink {
        entered: mpsc::SyncSender<()>,
        release: mpsc::Receiver<()>,
        bytes: Arc<Mutex<Vec<u8>>>,
        first: bool,
    }
    impl Write for BlockedSink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.first {
                self.first = false;
                self.entered.send(()).unwrap();
                self.release.recv().unwrap();
            }
            self.bytes.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn slow_sink_does_not_block_emitters_and_pressure_reserves_important_capacity() {
        let (entered, received) = mpsc::sync_channel(1);
        let (release, unblock) = mpsc::channel();
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let captured = bytes.clone();
        let health = Arc::new(Health::default());
        let mut sink = Some(BlockedSink {
            entered,
            release: unblock,
            bytes: captured,
            first: true,
        });
        let (writer, mut guard) = BackgroundWriter::start_with_limits(
            move || Ok(sink.take().unwrap()),
            health.clone(),
            false,
            4,
            32,
        )
        .unwrap();
        writer.enqueue(b"first\n".to_vec(), false);
        received.recv_timeout(Duration::from_secs(2)).unwrap();
        for _ in 0..4 {
            writer.enqueue(b"low\n".to_vec(), false);
        }
        writer.enqueue(b"warn\n".to_vec(), true);
        writer.enqueue(b"error\n".to_vec(), true);
        let status = health.snapshot();
        assert_eq!(status.queued_records, 4);
        assert!(status.queued_bytes <= 32);
        assert_eq!(status.dropped_records, 2);
        assert_eq!(status.dropped_important, 1);
        release.send(()).unwrap();
        assert!(guard.shutdown());
        assert_eq!(&*bytes.lock().unwrap(), b"first\nlow\nlow\nlow\nwarn\n");
        assert_eq!(health.snapshot().queued_bytes, 0);
        writer.enqueue(b"late\n".to_vec(), false);
        assert_eq!(health.snapshot().dropped_records, 3);
    }
    #[test]
    fn bytes_and_oversized_records_are_bounded_and_counted() {
        let health = Arc::new(Health::default());
        let queue = Arc::new(Queue {
            pending: Mutex::new(Pending::default()),
            wake: Condvar::new(),
            health: health.clone(),
            max_records: 20,
            max_bytes: 16,
        });
        let writer = BackgroundWriter { queue };
        writer.enqueue(vec![b'x'; 12], false);
        writer.enqueue(vec![b'x'; 1], false);
        writer.enqueue(vec![b'x'; 4], true);
        writer.enqueue(vec![b'x'; 1], true);
        let mut record = writer.make_writer();
        record.write_all(&vec![b'x'; MAX_RECORD_BYTES + 1]).unwrap();
        drop(record);
        let status = health.snapshot();
        assert_eq!(status.queued_bytes, 16);
        assert_eq!(status.dropped_records, 3);
        assert_eq!(status.oversized_records, 1);
        assert_eq!(status.dropped_important, 1);
    }
    #[test]
    fn shutdown_has_a_deadline_even_when_the_sink_is_stuck() {
        let (entered, received) = mpsc::sync_channel(1);
        let (release, unblock) = mpsc::channel();
        let health = Arc::new(Health::default());
        let mut sink = Some(BlockedSink {
            entered,
            release: unblock,
            bytes: Arc::new(Mutex::new(Vec::new())),
            first: true,
        });
        let (writer, mut guard) =
            BackgroundWriter::start(move || Ok(sink.take().unwrap()), health.clone(), false)
                .unwrap();
        writer.enqueue(b"first\n".to_vec(), false);
        received.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(!guard.shutdown_with_timeout(Duration::from_millis(10)));
        assert!(health.snapshot().shutdown_timed_out);
        release.send(()).unwrap();
        guard.done.recv_timeout(Duration::from_secs(2)).unwrap();
    }

    #[derive(Clone)]
    struct CapturedSink(Arc<Mutex<Vec<u8>>>);
    impl Write for CapturedSink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn startup_file_failure_is_visible_and_recovers_without_restart() {
        let (signal, attempts) = mpsc::channel();
        let (release_sink, open_sink) = mpsc::channel();
        let allowed = Arc::new(AtomicBool::new(false));
        let ready = allowed.clone();
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let captured = bytes.clone();
        let health = Arc::new(Health::default());
        let (writer, mut guard) = BackgroundWriter::start(
            move || {
                if ready.load(Ordering::Relaxed) {
                    signal.send(true).unwrap();
                    // Admit the test record while the factory is still outside the
                    // queue lock. A concurrent enqueue may legitimately be dropped.
                    open_sink.recv_timeout(Duration::from_secs(2)).unwrap();
                    Ok(CapturedSink(captured.clone()))
                } else {
                    signal.send(false).unwrap();
                    Err(io::Error::new(io::ErrorKind::PermissionDenied, "fixture"))
                }
            },
            health.clone(),
            false,
        )
        .unwrap();
        assert!(!attempts.recv_timeout(Duration::from_secs(2)).unwrap());
        // Observe the worker's next factory call: the first failure has been recorded before it.
        assert!(!attempts.recv_timeout(Duration::from_secs(2)).unwrap());
        let failed = health.snapshot();
        assert_eq!(failed.state, "unavailable");
        assert_eq!(failed.last_error, Some("permission_denied"));
        allowed.store(true, Ordering::Relaxed);
        assert!(attempts.recv_timeout(Duration::from_secs(2)).unwrap());
        writer.enqueue(b"recovered\n".to_vec(), true);
        release_sink.send(()).unwrap();
        assert!(guard.shutdown());
        assert_eq!(&*bytes.lock().unwrap(), b"recovered\n");
        let recovered = health.snapshot();
        assert_eq!(recovered.last_error, Some("permission_denied"));
        assert!(recovered.write_failures >= 1);
        assert_eq!(recovered.dropped_records, 0);
    }
    #[test]
    fn write_failure_is_counted_and_shutdown_does_not_panic() {
        struct FailedSink;
        impl Write for FailedSink {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::StorageFull, "fixture"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let health = Arc::new(Health::default());
        let (writer, mut guard) =
            BackgroundWriter::start(|| Ok(FailedSink), health.clone(), false).unwrap();
        writer.enqueue(b"safe failure\n".to_vec(), true);
        assert!(guard.shutdown());
        let status = health.snapshot();
        assert_eq!(status.last_error, Some("storage_full"));
        assert_eq!(status.write_failures, 1);
        assert_eq!(status.dropped_records, 1);
        assert_eq!(status.dropped_important, 1);
    }
}
