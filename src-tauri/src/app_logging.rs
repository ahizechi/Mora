//! Bounded, off-thread production diagnostics.
//!
//! Release builds have no console, so without this sink a startup panic or historical updater /
//! relay failure leaves support nothing to inspect. The writer rotates before an event would take
//! the active file over 2 MiB and retains three backups. Call sites still exclude credentials;
//! field redaction and URL omission provide another guard before either output sink.
//! Dependency events stay excluded even with verbose RUST_LOG.

mod worker;
pub(crate) use worker::{LogStatus, WorkerGuard};

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use tracing_subscriber::filter::FilterExt;
use tracing_subscriber::fmt::writer::MakeWriter;
use tracing_subscriber::prelude::*;

#[derive(Clone, serde::Serialize)]
pub(crate) struct RuntimeInfo {
    pub mode: &'static str,
    pub reason: &'static str,
    pub version: &'static str,
    pub build_id: &'static str,
}

const PACKAGED: &str = "packaged-build";

pub(crate) fn resolve_mode(
    debug_build: bool,
    path: &Path,
    override_value: Option<&str>,
) -> (&'static str, &'static str) {
    match override_value {
        Some("1" | "true") => return ("debug", "env"),
        Some("0" | "false") => return ("release", "env-disabled"),
        _ => {}
    }
    let parts: Vec<_> = path
        .components()
        .map(|part| part.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    let local = parts
        .windows(2)
        .any(|parts| parts[0] == "target" && matches!(parts[1].as_str(), "debug" | "release"));
    if debug_build {
        ("debug", "debug-build")
    } else if local {
        ("debug", "local-build")
    } else {
        ("release", PACKAGED)
    }
}

/// An installed release build, the only kind that updates itself.
pub(crate) fn is_packaged(debug_build: bool, path: &Path) -> bool {
    resolve_mode(debug_build, path, None).1 == PACKAGED
}

pub(crate) fn runtime_info() -> &'static RuntimeInfo {
    static INFO: std::sync::OnceLock<RuntimeInfo> = std::sync::OnceLock::new();
    INFO.get_or_init(|| {
        let path = std::env::current_exe().unwrap_or_default();
        let override_value = std::env::var("MORA_DEBUG").ok();
        let (mode, reason) = resolve_mode(cfg!(debug_assertions), &path, override_value.as_deref());
        RuntimeInfo {
            mode,
            reason,
            version: env!("CARGO_PKG_VERSION"),
            build_id: env!("MORA_BUILD_ID"),
        }
    })
}

pub(crate) fn shutdown_event() {
    let info = runtime_info();
    tracing::info!(
        event = "shutdown",
        version = info.version,
        build_id = info.build_id,
        mode = info.mode,
        "Mora stopped cleanly"
    );
}

static LOG_HEALTH: std::sync::OnceLock<Arc<worker::Health>> = std::sync::OnceLock::new();
pub(crate) fn status() -> LogStatus {
    LOG_HEALTH
        .get()
        .map(|health| health.snapshot())
        .unwrap_or_default()
}

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const BACKUP_COUNT: usize = 3;

// Transport and IPC libraries may trace whole requests, including query API keys and
// provider payloads. RUST_LOG must never enable those events in Mora's log or stderr.
fn safe_target(metadata: &tracing::Metadata<'_>) -> bool {
    ["mora", "streamshift_core", "streamshift_relay"]
        .iter()
        .any(|root| {
            metadata.target() == *root
                || metadata
                    .target()
                    .strip_prefix(root)
                    .is_some_and(|s| s.starts_with("::"))
        })
}

fn subscriber<W>(
    filter: tracing_subscriber::EnvFilter,
    writer: W,
) -> Box<dyn tracing::Subscriber + Send + Sync>
where
    W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    subscriber_with_info(filter, writer, runtime_info().clone())
}

struct IdentityFormat<E> {
    inner: E,
    info: RuntimeInfo,
}

impl<S, N, E> tracing_subscriber::fmt::FormatEvent<S, N> for IdentityFormat<E>
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    N: for<'a> tracing_subscriber::fmt::FormatFields<'a> + 'static,
    E: tracing_subscriber::fmt::FormatEvent<S, N>,
{
    fn format_event(
        &self,
        context: &tracing_subscriber::fmt::FmtContext<'_, S, N>,
        mut writer: tracing_subscriber::fmt::format::Writer<'_>,
        event: &tracing::Event<'_>,
    ) -> std::fmt::Result {
        let mut line = CappedText::default();
        let formatted = self.inner.format_event(
            context,
            tracing_subscriber::fmt::format::Writer::new(&mut line),
            event,
        );
        let mut record: serde_json::Value = if formatted.is_ok() {
            serde_json::from_str(&line.text).map_err(|_| std::fmt::Error)?
        } else {
            if let Some(health) = LOG_HEALTH.get() {
                health.omitted(
                    matches!(
                        *event.metadata().level(),
                        tracing::Level::WARN | tracing::Level::ERROR
                    ),
                    line.overflowed,
                );
            }
            let mut timestamp = String::new();
            tracing_subscriber::fmt::time::FormatTime::format_time(
                &tracing_subscriber::fmt::time::SystemTime,
                &mut tracing_subscriber::fmt::format::Writer::new(&mut timestamp),
            )?;
            serde_json::json!({"timestamp":timestamp,"level":event.metadata().level().as_str(), "fields":{
                "event":"record_omitted", "message":"Diagnostic record exceeded its size limit or could not be formatted."}})
        };
        redact(&mut record, 0);
        record["app"] = "Mora".into();
        record["version"] = self.info.version.into();
        record["build"] = self.info.build_id.into();
        record["mode"] = self.info.mode.into();
        record["modeReason"] = self.info.reason.into();
        record["component"] = event.metadata().target().into();
        let source = event
            .metadata()
            .file()
            .unwrap_or("unknown")
            .replace('\\', "/");
        let parts: Vec<_> = source.rsplit('/').take(2).collect();
        record["source"] = serde_json::json!({"file":parts.into_iter().rev().collect::<Vec<_>>().join("/"),"line":event.metadata().line()});
        record["event"] = record["fields"]["event"]
            .as_str()
            .unwrap_or("diagnostic")
            .into();
        record["message"] = record["fields"]["message"].clone();
        if self.info.mode == "release" {
            writeln!(writer, "{record}")
        } else {
            writeln!(
                writer,
                "Mora {} {} [{}:{}] {} {} {} {} {} {}",
                self.info.version,
                self.info.build_id,
                self.info.mode,
                self.info.reason,
                record["timestamp"].as_str().unwrap_or("time unavailable"),
                event.metadata().level(),
                event.metadata().target(),
                record["event"],
                record["source"],
                record["fields"]
            )
        }
    }
}

#[derive(Default)]
struct CappedText {
    text: String,
    overflowed: bool,
}
impl std::fmt::Write for CappedText {
    fn write_str(&mut self, value: &str) -> std::fmt::Result {
        if self.text.len().saturating_add(value.len()) > 64 * 1024 {
            self.overflowed = true;
            return Err(std::fmt::Error);
        }
        self.text.push_str(value);
        Ok(())
    }
}
fn private_field(name: &str) -> bool {
    let name = name.to_ascii_lowercase().replace(['_', '-'], "");
    name.contains("password")
        || name.contains("token")
        || name.contains("secret")
        || name.contains("authorization")
        || name.contains("cookie")
        || name.contains("url")
        || (name.contains("key") && !name.starts_with("keyframe"))
        || matches!(
            name.as_str(),
            "payload" | "request" | "response" | "headers" | "body"
        )
}
fn safe_text(value: &str) -> String {
    let mut end = value.len().min(4096);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    let truncated = end < value.len();
    let mut value = value[..end].to_owned();
    for scheme in [
        "rtmps://", "rtmp://", "https://", "http://", "wss://", "ws://",
    ] {
        while let Some(start) = value.find(scheme) {
            let end = value[start..]
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | '>' | '\\'))
                .map_or(value.len(), |n| start + n);
            value.replace_range(start..end, "[URL omitted]");
        }
    }
    if truncated {
        value.push_str(" [truncated]");
    }
    value
}
fn redact(value: &mut serde_json::Value, depth: usize) {
    if depth >= 8 {
        *value = "[depth limit]".into();
        return;
    }
    match value {
        serde_json::Value::Object(fields) => {
            for (name, value) in fields {
                if private_field(name) {
                    *value = "[redacted]".into();
                } else {
                    redact(value, depth + 1);
                }
            }
        }
        serde_json::Value::Array(values) => {
            values.truncate(64);
            for value in values {
                redact(value, depth + 1);
            }
        }
        serde_json::Value::String(text) => {
            if text.len() <= 4096 && (text.starts_with('{') || text.starts_with('[')) {
                if let Ok(mut nested) = serde_json::from_str::<serde_json::Value>(text) {
                    redact(&mut nested, depth + 1);
                    *value = nested;
                    return;
                }
            }
            *text = safe_text(text);
        }
        _ => {}
    }
}

fn subscriber_with_info<W>(
    filter: tracing_subscriber::EnvFilter,
    writer: W,
    info: RuntimeInfo,
) -> Box<dyn tracing::Subscriber + Send + Sync>
where
    W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    // Keep failures and explicit lifecycle events even when routine detail is filtered out.
    let filter = filter.or(tracing_subscriber::filter::filter_fn(|metadata| {
        matches!(
            *metadata.level(),
            tracing::Level::WARN | tracing::Level::ERROR
        ) || (*metadata.level() == tracing::Level::INFO
            && metadata.fields().field("event").is_some())
    }));
    Box::new(
        tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .json()
                .event_format(IdentityFormat {
                    inner: tracing_subscriber::fmt::format().json(),
                    info,
                })
                .with_writer(writer)
                .with_filter(filter)
                .with_filter(tracing_subscriber::filter::filter_fn(safe_target)),
        ),
    )
}

#[derive(Clone)]
struct BoundedLogWriter {
    state: Arc<Mutex<LogState>>,
}

struct LogState {
    path: PathBuf,
    file: Option<File>,
    bytes: u64,
    max_bytes: u64,
    backups: usize,
}

impl BoundedLogWriter {
    fn open(path: PathBuf, max_bytes: u64, backups: usize) -> io::Result<Self> {
        if max_bytes == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the log size limit must be greater than zero",
            ));
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let bytes = file.metadata()?.len();
        let writer = Self {
            state: Arc::new(Mutex::new(LogState {
                path,
                file: Some(file),
                bytes,
                max_bytes,
                backups,
            })),
        };
        // An old oversized file rotates before the first new event, not one launch later.
        if bytes > max_bytes {
            writer.lock().rotate()?;
        }
        Ok(writer)
    }

    fn lock(&self) -> MutexGuard<'_, LogState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

struct LogGuard<'a>(MutexGuard<'a, LogState>);

impl Write for LogGuard<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.0.file.is_none()
            || self.0.bytes >= self.0.max_bytes
            || (self.0.bytes > 0
                && self.0.bytes.saturating_add(buf.len() as u64) > self.0.max_bytes)
        {
            self.0.rotate()?;
        }
        // `Write::write` may legally consume only part of `buf`; callers such as `write_all` then
        // call us again. Limiting this write to the remaining space means even one unusually large
        // tracing event rotates across bounded files instead of defeating the cap in one syscall.
        let remaining = self.0.max_bytes.saturating_sub(self.0.bytes) as usize;
        let chunk = &buf[..buf.len().min(remaining)];
        let written = self
            .0
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("log file unavailable after rotation"))?
            .write(chunk)?;
        self.0.bytes = self.0.bytes.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("log file unavailable after rotation"))?
            .flush()
    }
}

impl<'a> MakeWriter<'a> for BoundedLogWriter {
    type Writer = LogGuard<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        LogGuard(self.lock())
    }
}

impl Write for BoundedLogWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.make_writer().write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.make_writer().flush()
    }
}

impl LogState {
    fn rotate(&mut self) -> io::Result<()> {
        if let Some(file) = self.file.as_mut() {
            file.flush()?;
        }
        // Windows requires the file to close before rename. A failed rotation leaves None;
        // every later write retries rotation and flush returns an I/O error without panicking.
        self.file.take();

        if self.backups > 0 {
            let oldest = backup_path(&self.path, self.backups);
            match fs::remove_file(&oldest) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            for index in (1..self.backups).rev() {
                let from = backup_path(&self.path, index);
                let to = backup_path(&self.path, index + 1);
                match fs::rename(from, to) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            match fs::rename(&self.path, backup_path(&self.path, 1)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        } else {
            match fs::remove_file(&self.path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }

        self.file = Some(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?,
        );
        self.bytes = 0;
        Ok(())
    }
}

fn backup_path(path: &Path, index: usize) -> PathBuf {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("mora");
    let extension = path.extension().and_then(|s| s.to_str()).unwrap_or("log");
    path.with_file_name(format!("{stem}.{index}.{extension}"))
}

fn log_path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(crate::flavour::APP_NAME)
        .join("logs")
        .join("mora.log")
}

/// The folder Mora's logs are in; it holds nothing else.
pub(crate) fn log_dir() -> Option<PathBuf> {
    log_path().parent().map(Path::to_path_buf)
}

/// Keep the guard until app exit so accepted records drain before updater handoff.
pub(crate) fn init() -> Option<WorkerGuard> {
    install_panic_hook();
    let path = log_path();
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new(if runtime_info().mode == "debug" {
            "debug"
        } else {
            "info"
        })
    });

    let health = Arc::new(worker::Health::default());
    let _ = LOG_HEALTH.set(health.clone());
    let (writer, guard) = worker::BackgroundWriter::start(
        move || BoundedLogWriter::open(path.clone(), MAX_LOG_BYTES, BACKUP_COUNT),
        health,
        runtime_info().mode == "debug",
    )
    .ok()?;
    if subscriber(filter, writer).try_init().is_err() {
        eprintln!("Mora diagnostics subscriber could not be installed");
        return None;
    }

    let info = runtime_info();
    tracing::info!(
        event = "startup",
        version = info.version,
        build_id = info.build_id,
        mode = info.mode,
        mode_reason = info.reason,
        "Mora started"
    );

    Some(guard)
}

fn install_panic_hook() {
    // Install even if the worker/subscriber cannot start: default panic payloads can contain keys.
    let diagnostic = runtime_info().mode == "debug";
    std::panic::set_hook(Box::new(move |info| {
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let incident = SEQUENCE
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .saturating_add(1);
        if let Some(location) = info.location() {
            tracing::error!(
                event = "panic",
                incident,
                source_file = location.file(),
                source_line = location.line(),
                "unexpected panic"
            );
        } else {
            tracing::error!(
                event = "panic",
                incident,
                "unexpected panic (location unavailable)"
            );
        }
        if diagnostic {
            tracing::error!(event="panic_stack", incident, stack = %std::backtrace::Backtrace::force_capture(), "panic stack (payload omitted)");
        }
        if status().state != "writing" {
            eprintln!("Unexpected Mora panic; payload omitted. File logging unavailable.");
        }
    }));
}

// unit: log rotation and write failures injected at the sink; Mora's backend runs only inside its Tauri window.
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diagnostic_mode_uses_build_location_and_explicit_overrides() {
        let installed = Path::new("C:/Program Files/Mora/mora.exe");
        let local = Path::new("C:/repos/Mora/target/release/mora.exe");
        assert_eq!(
            resolve_mode(false, installed, None),
            ("release", "packaged-build")
        );
        assert_eq!(resolve_mode(false, local, None), ("debug", "local-build"));
        assert_eq!(
            resolve_mode(true, installed, None),
            ("debug", "debug-build")
        );
        assert_eq!(
            resolve_mode(false, installed, Some("true")),
            ("debug", "env")
        );
        assert_eq!(
            resolve_mode(true, local, Some("0")),
            ("release", "env-disabled")
        );
        assert_eq!(
            resolve_mode(false, installed, Some("yes")),
            ("release", "packaged-build")
        );
        assert_eq!(
            resolve_mode(false, Path::new("C:/target-release/mora.exe"), None),
            ("release", "packaged-build")
        );
    }

    #[test]
    fn release_records_identify_the_build_and_both_modes_exclude_dependency_secrets() {
        let dir = std::env::temp_dir().join(format!(
            "mora-log-identity-{}",
            streamshift_relay::gen_publish_token()
        ));
        for mode in ["debug", "release"] {
            let path = dir.join(format!("{mode}.log"));
            let writer = BoundedLogWriter::open(path.clone(), 4096, 1).unwrap();
            let info = RuntimeInfo {
                mode,
                reason: "fixture",
                version: "1.2.3",
                build_id: "fixture-build",
            };
            tracing::subscriber::with_default(
                subscriber_with_info(
                    tracing_subscriber::EnvFilter::new("trace"),
                    writer.clone(),
                    info,
                ),
                || {
                    tracing::error!(target:"tauri::ipc", payload="SECRET_SENTINEL", "private transport trace");
                    tracing::warn!(target:"mora::probe", event="connection_fault", "safe failure");
                },
            );
            writer.make_writer().flush().unwrap();
            let text = std::fs::read_to_string(path).unwrap();
            assert!(!text.contains("SECRET_SENTINEL"));
            assert!(text.contains("fixture-build") && text.contains("1.2.3"));
            if mode == "release" {
                let record: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert_eq!(record["mode"], "release");
                assert_eq!(record["app"], "Mora");
                assert_eq!(record["event"], "connection_fault");
                assert_eq!(record["component"], "mora::probe");
                assert_eq!(record["message"], "safe failure");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn verbose_transport_and_ipc_events_cannot_expose_credentials() {
        let dir = std::env::temp_dir().join(format!(
            "mora-log-privacy-{}",
            streamshift_relay::gen_publish_token()
        ));
        let path = dir.join("mora.log");
        let writer = BoundedLogWriter::open(path.clone(), 4096, 1).unwrap();
        tracing::subscriber::with_default(
            subscriber(
                tracing_subscriber::EnvFilter::new("trace,tungstenite::handshake::client=trace"),
                writer.clone(),
            ),
            || {
                tracing::trace!(target:"tungstenite::handshake::client",url="wss://ws.eulerstream.com?apiKey=SECRET_SENTINEL","raw handshake");
                tracing::error!(target:"tauri::ipc",payload="SECRET_SENTINEL",obs_password="OBS_PASSWORD_SENTINEL","raw IPC");
                tracing::trace!(target:"reqwest::connect", client_id="TWITCH_CLIENT_ID_SENTINEL", token="TWITCH_ACCESS_SENTINEL", "private Helix request");
                tracing::error!(target:"tauri::ipc", refresh_token="TWITCH_REFRESH_SENTINEL", "private Twitch state");
                tracing::warn!(target:"mora::audience::tiktok","safe provider failure");
            },
        );
        writer.make_writer().flush().unwrap();
        let log = std::fs::read_to_string(&path).unwrap();
        assert!(!log.contains("SECRET_SENTINEL"));
        assert!(!log.contains("OBS_PASSWORD_SENTINEL"));
        for secret in [
            "TWITCH_CLIENT_ID_SENTINEL",
            "TWITCH_ACCESS_SENTINEL",
            "TWITCH_REFRESH_SENTINEL",
        ] {
            assert!(!log.contains(secret));
        }
        assert!(log.contains("safe provider failure"));
        drop(writer);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rotation_failure_short_write_and_flush_are_recoverable() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("mora-log-fault-{}-{nonce}", std::process::id()));
        let path = dir.join("mora.log");
        let writer = BoundedLogWriter::open(path.clone(), 16, 1).unwrap();
        writer.make_writer().write_all(b"first").unwrap();
        // A directory in the backup slot makes remove_file fail on Windows and Unix.
        let obstruction = backup_path(&path, 1);
        fs::create_dir(&obstruction).unwrap();
        assert!(writer
            .make_writer()
            .write_all(b"too long for remaining space")
            .is_err());
        assert!(writer.make_writer().write_all(b"x").is_err());
        assert!(writer.make_writer().flush().is_err());
        fs::remove_dir(&obstruction).unwrap();
        writer.make_writer().write_all(b"recovered").unwrap();
        writer.make_writer().flush().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"recovered");
        assert!(fs::metadata(&path).unwrap().len() <= 16);
        drop(writer);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn sharing_violation_during_rename_does_not_poison_later_writes() {
        use std::os::windows::fs::OpenOptionsExt;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("mora-log-sharing-{}-{nonce}", std::process::id()));
        let path = dir.join("mora.log");
        let writer = BoundedLogWriter::open(path.clone(), 16, 1).unwrap();
        writer.make_writer().write_all(b"first").unwrap();
        // Permit the current writer, but deny DELETE sharing (required by Windows rename).
        let blocker = OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&path)
            .unwrap();
        assert!(writer
            .make_writer()
            .write_all(b"too long for remaining space")
            .is_err());
        assert!(writer.make_writer().write_all(b"x").is_err());
        assert!(writer.make_writer().flush().is_err());
        drop(blocker);
        writer.make_writer().write_all(b"recovered").unwrap();
        writer.make_writer().flush().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"recovered");
        drop(writer);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn open_failure_after_rotation_is_retryable_without_panicking() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("mora-log-open-{}-{nonce}", std::process::id()));
        let writer = BoundedLogWriter::open(dir.join("mora.log"), 16, 1).unwrap();
        writer.make_writer().write_all(b"first").unwrap();
        // Fault at the final open, as if the log directory disappeared during rotation.
        let missing = dir.join("missing");
        let next_path = missing.join("mora.log");
        writer.lock().path = next_path.clone();
        assert!(writer
            .make_writer()
            .write_all(b"too long for remaining space")
            .is_err());
        assert!(writer.make_writer().write_all(b"x").is_err());
        assert!(writer.make_writer().flush().is_err());
        fs::create_dir(&missing).unwrap();
        writer.make_writer().write_all(b"recovered").unwrap();
        writer.make_writer().flush().unwrap();
        assert_eq!(fs::read(&next_path).unwrap(), b"recovered");
        drop(writer);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bounded_writer_rotates_and_retains_only_the_configured_backups() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("mora-log-test-{}-{nonce}", std::process::id()));
        let path = dir.join("mora.log");
        {
            let writer = BoundedLogWriter::open(path.clone(), 16, 2).unwrap();
            for byte in *b"abcd" {
                let mut guard = writer.make_writer();
                guard.write_all(&[byte; 12]).unwrap();
            }
        }

        assert_eq!(fs::read(&path).unwrap(), vec![b'd'; 12]);
        assert_eq!(fs::read(backup_path(&path, 1)).unwrap(), vec![b'c'; 12]);
        assert_eq!(fs::read(backup_path(&path, 2)).unwrap(), vec![b'b'; 12]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn one_large_write_cannot_exceed_the_file_size_limit() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "mora-large-log-test-{}-{nonce}",
            std::process::id()
        ));
        let path = dir.join("mora.log");
        {
            let writer = BoundedLogWriter::open(path.clone(), 16, 2).unwrap();
            writer.make_writer().write_all(&[b'x'; 40]).unwrap();
        }

        assert_eq!(fs::metadata(&path).unwrap().len(), 8);
        assert_eq!(fs::metadata(backup_path(&path, 1)).unwrap().len(), 16);
        assert_eq!(fs::metadata(backup_path(&path, 2)).unwrap().len(), 16);
        fs::remove_dir_all(dir).unwrap();
    }

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    fn fixture_info(mode: &'static str) -> RuntimeInfo {
        RuntimeInfo {
            mode,
            reason: "fixture",
            version: "1.2.3",
            build_id: "fixture-build",
        }
    }
    #[test]
    fn both_formats_redact_nested_fields_urls_and_keep_failures_with_quiet_filters() {
        for mode in ["debug", "release"] {
            let capture = Capture::default();
            let output = capture.clone();
            tracing::subscriber::with_default(
                subscriber_with_info(
                    tracing_subscriber::EnvFilter::new("off"),
                    move || output.clone(),
                    fixture_info(mode),
                ),
                || {
                    let context = serde_json::json!({"users":[{"auth":{"Access_Token":"NESTED_SECRET"}}],"attempt":2});
                    tracing::warn!(target:"mora::probe", event="connection_fault", password="PASSWORD_SECRET", context=%context, error="request failed: rtmps://fixture.example/app/URL_SECRET", "safe failure");
                    tracing::error!(target:"tauri::ipc", payload="DEPENDENCY_SECRET", "private dependency trace");
                    tracing::info!(target:"mora::probe", "routine quiet record");
                    tracing::info!(target:"mora::probe", event="startup", "safe startup");
                },
            );
            let text = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
            for secret in [
                "NESTED_SECRET",
                "PASSWORD_SECRET",
                "URL_SECRET",
                "DEPENDENCY_SECRET",
            ] {
                assert!(!text.contains(secret));
            }
            assert!(text.contains("safe failure") && text.contains("connection_fault"));
            assert!(!text.contains("routine quiet record"));
            assert!(text.contains("safe startup"));
            assert_eq!(text.lines().count(), 2);
            if mode == "release" {
                let record: serde_json::Value =
                    serde_json::from_str(text.lines().next().unwrap()).unwrap();
                assert_eq!(record["fields"]["context"]["attempt"], 2);
                assert_eq!(
                    record["fields"]["context"]["users"][0]["auth"]["Access_Token"],
                    "[redacted]"
                );
                assert!(record["timestamp"].is_string() && record["source"]["line"].is_number());
            }
        }
    }
    #[test]
    fn oversized_input_becomes_one_valid_safe_record_and_depth_is_bounded() {
        let capture = Capture::default();
        let output = capture.clone();
        tracing::subscriber::with_default(
            subscriber_with_info(
                tracing_subscriber::EnvFilter::new("trace"),
                move || output.clone(),
                fixture_info("release"),
            ),
            || {
                tracing::error!(target:"mora::probe", payload="OVERSIZED_SECRET", detail=%"x".repeat(70 * 1024), "safe failure");
            },
        );
        let text = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        let record: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(record["event"], "record_omitted");
        assert!(record["timestamp"].is_string());
        assert!(!text.contains("OVERSIZED_SECRET") && text.len() < 1024);
        let mut nested = serde_json::json!({"value":"private"});
        for _ in 0..20 {
            nested = serde_json::json!({"child":nested});
        }
        redact(&mut nested, 0);
        assert!(!nested.to_string().contains("private"));
    }
    #[test]
    fn background_records_rotate_as_complete_json_and_shutdown_flushes_them() {
        let dir = std::env::temp_dir().join(format!(
            "mora-json-rotation-{}",
            streamshift_relay::gen_publish_token()
        ));
        let path = dir.join("mora.log");
        let output = path.clone();
        let health = Arc::new(worker::Health::default());
        let (writer, mut guard) = worker::BackgroundWriter::start(
            move || BoundedLogWriter::open(output.clone(), 1024, 3),
            health.clone(),
            false,
        )
        .unwrap();
        tracing::subscriber::with_default(
            subscriber_with_info(
                tracing_subscriber::EnvFilter::new("info"),
                writer,
                fixture_info("release"),
            ),
            || {
                for attempt in 0..12 {
                    tracing::warn!(target:"mora::probe",event="reconnect",attempt,"synthetic failure");
                }
            },
        );
        assert!(guard.shutdown());
        let files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert!(files.len() <= 4);
        for file in files {
            assert!(fs::metadata(&file).unwrap().len() <= 1024);
            for line in fs::read_to_string(file).unwrap().lines() {
                let record: serde_json::Value = serde_json::from_str(line).unwrap();
                assert_eq!(record["event"], "reconnect");
            }
        }
        assert_eq!(health.snapshot().write_failures, 0);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn measure_slow_writer_isolation() {
        #[derive(Clone)]
        struct SlowSink;
        impl Write for SlowSink {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                std::thread::sleep(std::time::Duration::from_millis(2));
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let emit = |subscriber| {
            let start = std::time::Instant::now();
            tracing::subscriber::with_default(subscriber, || {
                for attempt in 0..32 {
                    tracing::warn!(target:"mora::probe",event="probe",attempt,"synthetic fault");
                }
            });
            start.elapsed().as_secs_f64() * 1000.
        };
        let synchronous_ms = emit(subscriber_with_info(
            tracing_subscriber::EnvFilter::new("info"),
            || SlowSink,
            fixture_info("release"),
        ));
        let health = Arc::new(worker::Health::default());
        let (writer, mut guard) =
            worker::BackgroundWriter::start(|| Ok(SlowSink), health.clone(), false).unwrap();
        let background_ms = emit(subscriber_with_info(
            tracing_subscriber::EnvFilter::new("info"),
            writer,
            fixture_info("release"),
        ));
        assert!(guard.shutdown());
        println!("LOG_MEASUREMENT {{\"records\":32,\"injected_write_delay_ms\":2,\"synchronous_emit_ms\":{synchronous_ms:.3},\"background_emit_ms\":{background_ms:.3},\"dropped_records\":{}}}",health.snapshot().dropped_records);
    }
}
