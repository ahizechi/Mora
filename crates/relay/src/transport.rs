//! The egress transport: a destination connection is either plain RTMP over TCP or
//! **RTMPS** (RTMP inside TLS).
//!
//! Everything above this module - the RTMP handshake, the `rml_rtmp` client session, the
//! per-destination wire timeline - is byte-oriented and completely unaware of which one it
//! is speaking over. That is the whole point of [`EgressStream`]: TLS is a property of the
//! *socket*, not of the protocol we run on it, so adding RTMPS must not fork the publish
//! loop into two near-identical copies.
//!
//! **Certificate validation is not optional and there is no switch to turn it off.** The
//! client configuration is built from the platform verifier, so an `rtmps://` destination
//! is checked against the *Windows* certificate stores - the same roots Edge and OBS use,
//! including whatever enterprise CA the user's machine trusts and Windows' own revocation
//! handling. A destination whose certificate does not validate fails the connection and
//! goes down the ordinary reconnect/backoff path; it never falls back to plaintext, which
//! would silently hand the stream key to whoever answered.
//!
//! Windows certificate-chain validation may synchronously fetch an intermediate or CRL.
//! Handshakes run on bounded blocking workers, with one job per destination across retries.
//! Cancellation returns at the connection deadline; an in-progress OS verification retains
//! its worker lease until it actually finishes, without occupying an async media worker.

use anyhow::{Context, Result};
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::Instant;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::ClientConfig;
use tokio_rustls::TlsConnector;

use crate::rtmp::EgressTarget;

/// A live egress connection: plain TCP, or TCP wrapped in TLS.
///
/// The TLS variant is boxed because a `rustls` connection carries its own record buffers;
/// unboxed it would be several kilobytes wide, and *every* `EgressStream` - including the
/// plain-RTMP majority - would pay for it.
pub(crate) enum EgressStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl EgressStream {
    /// Whether this connection is carrying TLS (for logging only).
    pub(crate) fn is_tls(&self) -> bool {
        matches!(self, EgressStream::Tls(_))
    }
}

/// Names the variant and nothing else. Like [`EgressTarget`]'s, this `Debug` is written by
/// hand rather than derived: the inner types carry connection and session state that has no
/// business appearing in a log line or a panic message.
impl std::fmt::Debug for EgressStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            EgressStream::Plain(_) => "EgressStream::Plain",
            EgressStream::Tls(_) => "EgressStream::Tls",
        })
    }
}

// Both variants are `Unpin`, so the projections below are plain `Pin::new` re-wraps rather
// than anything that needs `pin_project`.
impl AsyncRead for EgressStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            EgressStream::Plain(s) => Pin::new(s).poll_read(cx, buf),
            EgressStream::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for EgressStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            EgressStream::Plain(s) => Pin::new(s).poll_write(cx, buf),
            EgressStream::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            EgressStream::Plain(s) => Pin::new(s).poll_flush(cx),
            EgressStream::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    /// On the TLS variant this sends `close_notify` before the TCP FIN, so the service sees
    /// a clean end-of-stream rather than a truncation. `end_publish` already sends RTMP's
    /// own `deleteStream` first; this closes the layer underneath it just as politely.
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            EgressStream::Plain(s) => Pin::new(s).poll_shutdown(cx),
            EgressStream::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

/// The process-wide TLS client configuration, built once.
///
/// Built lazily rather than at startup because a plain-RTMP-only user should never pay for
/// loading the platform's trust store, and because a failure here must surface on the
/// destination that needed TLS - where the operator can see it - not as a startup error.
fn tls_client_config() -> Result<Arc<ClientConfig>> {
    static CONFIG: std::sync::OnceLock<Arc<ClientConfig>> = std::sync::OnceLock::new();
    if let Some(c) = CONFIG.get() {
        return Ok(c.clone());
    }
    let built = build_platform_config().context("preparing TLS for rtmps://")?;
    // A concurrent caller may have won the race; either config is equivalent, so keep
    // whichever landed first.
    Ok(CONFIG.get_or_init(|| built).clone())
}

fn build_platform_config() -> Result<Arc<ClientConfig>> {
    use rustls_platform_verifier::BuilderVerifierExt;
    // `builder_with_provider`, not `builder`: the latter reads a *process-global* default
    // provider that this library never installs (installing one from a library would
    // reach outside the crate and could collide with the host app's own choice). Naming
    // the provider here keeps the relay self-contained.
    let cfg = ClientConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_platform_verifier()?
    .with_no_client_auth();
    Ok(Arc::new(cfg))
}

/// Owns one destination's handshake budget across connection attempts. A timed-out OS
/// certificate check cannot be cancelled, so retrying must not start another one beside it.
pub(crate) struct Connector {
    handshake: Arc<tokio::sync::Semaphore>,
}
enum TlsConfig {
    Platform,
    #[cfg(test)]
    Provided(Arc<ClientConfig>),
}
impl TlsConfig {
    fn resolve(self) -> Result<Arc<ClientConfig>> {
        match self {
            Self::Platform => tls_client_config(),
            #[cfg(test)]
            Self::Provided(config) => Ok(config),
        }
    }
}
static TLS_HANDSHAKES: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(crate::egress::MAX_TARGETS);
const TLS_TIMEOUT: &str = "The secure connection check did not finish in time. Mora will retry.";
const TLS_UNAVAILABLE: &str = "A secure connection could not be started. Mora will retry.";
const TLS_FAILED: &str = "The secure connection check failed. Mora will retry.";

impl Connector {
    pub(crate) fn new() -> Self {
        Self {
            handshake: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }
    /// TCP, TLS and worker admission share the destination's connection deadline.
    pub(crate) async fn connect(
        &self,
        target: &EgressTarget,
        deadline: Instant,
        configure_socket: impl FnOnce(&TcpStream),
    ) -> Result<EgressStream> {
        self.connect_with(
            target,
            deadline,
            configure_socket,
            target.tls.then_some(TlsConfig::Platform),
        )
        .await
    }
    async fn connect_with(
        &self,
        target: &EgressTarget,
        deadline: Instant,
        configure_socket: impl FnOnce(&TcpStream),
        tls_config: Option<TlsConfig>,
    ) -> Result<EgressStream> {
        let leases = if tls_config.is_some() {
            Some(
                tokio::time::timeout_at(deadline.into(), async {
                    let destination = self.handshake.clone().acquire_owned().await?;
                    let process = TLS_HANDSHAKES.acquire().await?;
                    Ok::<_, tokio::sync::AcquireError>((destination, process))
                })
                .await
                .map_err(|_| anyhow::anyhow!(TLS_TIMEOUT))?
                .map_err(|_| anyhow::anyhow!(TLS_UNAVAILABLE))?,
            )
        } else {
            None
        };
        let addr = (target.host.as_str(), target.port);
        let tcp = tokio::time::timeout_at(deadline.into(), TcpStream::connect(addr))
            .await
            .with_context(|| format!("connecting to {}:{} timed out", addr.0, addr.1))?
            .with_context(|| format!("connecting to {}:{}", addr.0, addr.1))?;
        configure_socket(&tcp);
        let Some(config) = tls_config else {
            return Ok(EgressStream::Plain(tcp));
        };
        let server_name = ServerName::try_from(target.host.clone())
            .with_context(|| format!("\"{}\" is not a valid TLS server name", target.host))?;
        let runtime = tokio::runtime::Handle::current();
        let mut work = crate::AbortOnDrop(tokio::task::spawn_blocking(move || {
            let _leases = leases;
            anyhow::ensure!(Instant::now() < deadline, TLS_TIMEOUT);
            let config = config.resolve()?;
            runtime.block_on(async move {
                tokio::time::timeout_at(
                    deadline.into(),
                    TlsConnector::from(config).connect(server_name, tcp),
                )
                .await
                .map_err(|_| anyhow::anyhow!(TLS_TIMEOUT))?
                .context("TLS handshake verification failed")
            })
        }));
        // Cancel queued work on drop. A running syscall keeps its socket and leases;
        // its abandoned result is dropped without publishing.
        let tls = tokio::time::timeout_at(deadline.into(), &mut work.0)
            .await
            .map_err(|_| anyhow::anyhow!(TLS_TIMEOUT))?
            .map_err(|_| anyhow::anyhow!(TLS_FAILED))??;
        Ok(EgressStream::Tls(Box::new(tls)))
    }
}

// unit: TLS verifier stalls, panics and cancellations injected at the transport seam.
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
    use tokio_rustls::rustls::{RootCertStore, ServerConfig};
    use tokio_rustls::TlsAcceptor;

    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    fn target(host: &str, port: u16, tls: bool) -> EgressTarget {
        EgressTarget {
            host: host.to_string(),
            port,
            app: "app".into(),
            key: "streamkey".into(),
            tls,
        }
    }

    /// A throwaway CA + leaf for `localhost`, minted per test. Nothing is written to disk
    /// and no key material is checked in - the private key exists only for this process.
    struct TestPki {
        ca_der: CertificateDer<'static>,
        leaf_chain: Vec<CertificateDer<'static>>,
        leaf_key: PrivateKeyDer<'static>,
    }

    fn test_pki(signed_by_ca: bool) -> TestPki {
        use rcgen::{CertificateParams, KeyPair};
        let mut ca_params = CertificateParams::new(Vec::new()).unwrap();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_key = KeyPair::generate().unwrap();
        let ca = ca_params.self_signed(&ca_key).unwrap();

        let leaf_params =
            CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()]).unwrap();
        let leaf_key = KeyPair::generate().unwrap();
        let (leaf, chain) = if signed_by_ca {
            let leaf = leaf_params.signed_by(&leaf_key, &ca, &ca_key).unwrap();
            let der = leaf.der().clone();
            (der.clone(), vec![der, ca.der().clone()])
        } else {
            // Self-signed by an authority nothing trusts: the "someone else answered"
            // case.
            let leaf = leaf_params.self_signed(&leaf_key).unwrap();
            let der = leaf.der().clone();
            (der.clone(), vec![der])
        };
        let _ = leaf;
        TestPki {
            ca_der: ca.der().clone(),
            leaf_chain: chain,
            leaf_key: PrivateKeyDer::try_from(leaf_key.serialize_der()).unwrap(),
        }
    }

    /// Accept exactly one TLS connection, echo the first bytes back, and stop.
    async fn spawn_tls_echo(pki: &TestPki) -> u16 {
        let server_config = ServerConfig::builder_with_provider(Arc::new(
            tokio_rustls::rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(pki.leaf_chain.clone(), pki.leaf_key.clone_key())
        .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(server_config));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((sock, _)) = listener.accept().await {
                if let Ok(mut tls) = acceptor.accept(sock).await {
                    let mut buf = [0u8; 64];
                    if let Ok(n) = tls.read(&mut buf).await {
                        let _ = tls.write_all(&buf[..n]).await;
                        let _ = tls.flush().await;
                    }
                }
            }
        });
        port
    }

    fn client_config_trusting(ca: &CertificateDer<'static>) -> Arc<ClientConfig> {
        let mut roots = RootCertStore::empty();
        roots.add(ca.clone()).unwrap();
        Arc::new(
            ClientConfig::builder_with_provider(Arc::new(
                tokio_rustls::rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
        )
    }

    #[derive(Debug)]
    struct ParkedVerifier {
        inner: Arc<dyn tokio_rustls::rustls::client::danger::ServerCertVerifier>,
        entered: std::sync::mpsc::Sender<()>,
        gate: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
        panic_message: Option<&'static str>,
    }
    impl tokio_rustls::rustls::client::danger::ServerCertVerifier for ParkedVerifier {
        fn verify_server_cert(
            &self,
            leaf: &CertificateDer<'_>,
            chain: &[CertificateDer<'_>],
            name: &ServerName<'_>,
            ocsp: &[u8],
            now: tokio_rustls::rustls::pki_types::UnixTime,
        ) -> std::result::Result<
            tokio_rustls::rustls::client::danger::ServerCertVerified,
            tokio_rustls::rustls::Error,
        > {
            let _ = self.entered.send(());
            let (lock, changed) = &*self.gate;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = changed.wait(released).unwrap();
            }
            if let Some(message) = self.panic_message {
                panic!("{message}");
            }
            self.inner.verify_server_cert(leaf, chain, name, ocsp, now)
        }
        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            signature: &tokio_rustls::rustls::DigitallySignedStruct,
        ) -> std::result::Result<
            tokio_rustls::rustls::client::danger::HandshakeSignatureValid,
            tokio_rustls::rustls::Error,
        > {
            self.inner.verify_tls12_signature(message, cert, signature)
        }
        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            signature: &tokio_rustls::rustls::DigitallySignedStruct,
        ) -> std::result::Result<
            tokio_rustls::rustls::client::danger::HandshakeSignatureValid,
            tokio_rustls::rustls::Error,
        > {
            self.inner.verify_tls13_signature(message, cert, signature)
        }
        fn supported_verify_schemes(&self) -> Vec<tokio_rustls::rustls::SignatureScheme> {
            self.inner.supported_verify_schemes()
        }
    }
    fn parked_config(
        pki: &TestPki,
        entered: std::sync::mpsc::Sender<()>,
        gate: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
        panic_message: Option<&'static str>,
    ) -> Arc<ClientConfig> {
        let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
        let mut roots = RootCertStore::empty();
        roots.add(pki.ca_der.clone()).unwrap();
        let inner = tokio_rustls::rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            provider.clone(),
        )
        .build()
        .unwrap();
        Arc::new(
            ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(ParkedVerifier {
                    inner,
                    entered,
                    gate,
                    panic_message,
                }))
                .with_no_client_auth(),
        )
    }
    fn release_verifier(gate: &(std::sync::Mutex<bool>, std::sync::Condvar)) {
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    }

    #[tokio::test]
    async fn parked_certificate_verification_does_not_stop_the_async_worker() {
        let pki = test_pki(true);
        let port = spawn_tls_echo(&pki).await;
        let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let config = parked_config(&pki, entered_tx, gate.clone(), None);
        let runtime = tokio::runtime::Handle::current();
        let observer = std::thread::spawn(move || {
            let entered = entered_rx.recv_timeout(Duration::from_secs(5)).is_ok();
            let (alive_tx, alive_rx) = std::sync::mpsc::channel();
            if entered {
                runtime.spawn(async move {
                    let _ = alive_tx.send(());
                });
            }
            let alive = entered && alive_rx.recv_timeout(Duration::from_secs(2)).is_ok();
            release_verifier(&gate);
            alive
        });
        let mut stream = Connector::new()
            .connect_with(
                &target("127.0.0.1", port, true),
                deadline(),
                |_| {},
                Some(TlsConfig::Provided(config)),
            )
            .await
            .unwrap();
        assert!(stream.is_tls());
        stream.write_all(b"still-paced").await.unwrap();
        stream.flush().await.unwrap();
        let mut got = [0u8; 11];
        tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut got))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&got, b"still-paced");
        assert!(
            observer.join().unwrap(),
            "The certificate callback stopped unrelated async work until it was released"
        );
    }

    #[tokio::test]
    async fn a_timed_out_verifier_keeps_its_lease_without_blocking_other_destinations() {
        let pki = test_pki(true);
        let slow_port = spawn_tls_echo(&pki).await;
        let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let config = parked_config(&pki, entered_tx, gate.clone(), None);
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let cleanup = std::thread::spawn(move || {
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            release_verifier(&gate);
        });
        let connector = Arc::new(Connector::new());
        let slow = connector.clone();
        let slow_config = config.clone();
        let began = Instant::now();
        let attempt = tokio::spawn(async move {
            slow.connect_with(
                &target("127.0.0.1", slow_port, true),
                began + Duration::from_millis(500),
                |_| {},
                Some(TlsConfig::Provided(slow_config)),
            )
            .await
        });
        let entered_rx = tokio::task::spawn_blocking(move || {
            entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            entered_rx
        })
        .await
        .unwrap();
        let failure = attempt.await.unwrap().unwrap_err();
        assert_eq!(format!("{failure:#}"), TLS_TIMEOUT);
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "The deadline must return while the OS callback is still parked"
        );
        assert_eq!(
            connector.handshake.available_permits(),
            0,
            "Only the actual worker can release its outstanding job"
        );
        let next_port = spawn_tls_echo(&pki).await;
        let retry = connector
            .connect_with(
                &target("127.0.0.1", next_port, true),
                Instant::now() + Duration::from_millis(200),
                |_| {},
                Some(TlsConfig::Provided(config)),
            )
            .await
            .unwrap_err();
        assert_eq!(format!("{retry:#}"), TLS_TIMEOUT);
        assert!(
            matches!(
                entered_rx.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty)
            ),
            "Retry cannot start a second verifier beside the cancelled one"
        );
        let healthy_port = spawn_tls_echo(&pki).await;
        let mut healthy = Connector::new()
            .connect_with(
                &target("127.0.0.1", healthy_port, true),
                deadline(),
                |_| {},
                Some(TlsConfig::Provided(client_config_trusting(&pki.ca_der))),
            )
            .await
            .unwrap();
        assert!(healthy.is_tls());
        healthy.write_all(b"healthy").await.unwrap();
        healthy.flush().await.unwrap();
        let mut reply = [0u8; 7];
        tokio::time::timeout(Duration::from_secs(2), healthy.read_exact(&mut reply))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&reply, b"healthy");
        release_tx.send(()).unwrap();
        cleanup.join().unwrap();
        let lease = tokio::time::timeout(Duration::from_secs(2), connector.handshake.acquire())
            .await
            .unwrap()
            .unwrap();
        drop(lease);
        assert_eq!(connector.handshake.available_permits(), 1);
    }

    #[test]
    fn cancelling_a_queued_handshake_never_starts_its_certificate_check() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let (began_tx, began_rx) = tokio::sync::oneshot::channel();
            let busy = tokio::task::spawn_blocking(move || {
                let _ = began_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
            });
            began_rx.await.unwrap();
            let pki = test_pki(true);
            let port = spawn_tls_echo(&pki).await;
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let config = parked_config(
                &pki,
                entered_tx,
                Arc::new((std::sync::Mutex::new(true), std::sync::Condvar::new())),
                None,
            );
            let connector = Arc::new(Connector::new());
            let attempt_owner = connector.clone();
            let (tuned_tx, tuned_rx) = tokio::sync::oneshot::channel();
            let attempt = tokio::spawn(async move {
                attempt_owner
                    .connect_with(
                        &target("127.0.0.1", port, true),
                        deadline(),
                        move |_| {
                            let _ = tuned_tx.send(());
                        },
                        Some(TlsConfig::Provided(config)),
                    )
                    .await
            });
            tokio::time::timeout(Duration::from_secs(2), tuned_rx)
                .await
                .unwrap()
                .unwrap();
            attempt.abort();
            assert!(attempt.await.unwrap_err().is_cancelled());
            release_tx.send(()).unwrap();
            busy.await.unwrap();
            let lease = tokio::time::timeout(Duration::from_secs(2), connector.handshake.acquire())
                .await
                .unwrap()
                .unwrap();
            drop(lease);
            assert!(
                entered_rx.try_recv().is_err(),
                "Cancelled work must be dropped before calling the verifier"
            );
            assert_eq!(connector.handshake.available_permits(), 1);
        });
    }

    #[tokio::test]
    async fn a_verifier_panic_is_isolated_and_its_payload_is_not_returned() {
        const SECRET: &str = "synthetic-publish-key-sentinel";
        let pki = test_pki(true);
        let port = spawn_tls_echo(&pki).await;
        let (tx, _rx) = std::sync::mpsc::channel();
        let config = parked_config(
            &pki,
            tx,
            Arc::new((std::sync::Mutex::new(true), std::sync::Condvar::new())),
            Some(SECRET),
        );
        let connector = Connector::new();
        let failure = connector
            .connect_with(
                &target("127.0.0.1", port, true),
                deadline(),
                |_| {},
                Some(TlsConfig::Provided(config)),
            )
            .await
            .unwrap_err();
        let message = format!("{failure:#}");
        assert_eq!(message, TLS_FAILED);
        assert!(!message.contains(SECRET));
        assert_eq!(connector.handshake.available_permits(), 1);
        let port = spawn_tls_echo(&pki).await;
        let recovered = connector
            .connect_with(
                &target("127.0.0.1", port, true),
                deadline(),
                |_| {},
                Some(TlsConfig::Provided(client_config_trusting(&pki.ca_der))),
            )
            .await
            .unwrap();
        assert!(recovered.is_tls());
    }

    // An rtmps:// destination whose certificate validates gets a working, TLS-wrapped byte
    // stream - the RTMP layer above can then use it exactly like a plain socket.
    #[tokio::test]
    async fn rtmps_connects_and_carries_bytes_when_the_certificate_validates() {
        let pki = test_pki(true);
        let port = spawn_tls_echo(&pki).await;
        let mut stream = Connector::new()
            .connect_with(
                &target("localhost", port, true),
                deadline(),
                |_| {},
                Some(TlsConfig::Provided(client_config_trusting(&pki.ca_der))),
            )
            .await
            .expect("handshake with a trusted certificate must succeed");
        assert!(stream.is_tls(), "an rtmps:// target must end up on TLS");

        stream.write_all(b"rtmp-ish").await.unwrap();
        stream.flush().await.unwrap();
        let mut got = [0u8; 8];
        stream.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"rtmp-ish", "bytes must survive the TLS layer intact");
    }

    // The security-critical half: an untrusted certificate must FAIL. This deliberately
    // goes through the production `connect`, i.e. the real platform verifier against the
    // real Windows trust stores - proving there is no accept-invalid-certs path in the
    // shipped build. If someone ever adds one, this test starts failing.
    #[tokio::test]
    async fn rtmps_refuses_a_certificate_the_platform_does_not_trust() {
        let pki = test_pki(false);
        let port = spawn_tls_echo(&pki).await;
        let err = Connector::new()
            .connect(&target("localhost", port, true), deadline(), |_| {})
            .await
            .expect_err("a self-signed certificate must not be accepted");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("TLS handshake"),
            "the failure must name the TLS handshake, got: {msg}"
        );
        assert!(
            !msg.contains("streamkey"),
            "no error may carry the stream key: {msg}"
        );
    }

    // Regression guard for the plain path: an rtmp:// target must still get an ordinary
    // TCP socket with no TLS anywhere near it.
    #[tokio::test]
    async fn plain_rtmp_is_untouched_by_the_tls_work() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 64];
                if let Ok(n) = sock.read(&mut buf).await {
                    let _ = sock.write_all(&buf[..n]).await;
                }
            }
        });
        let mut stream = Connector::new()
            .connect(&target("127.0.0.1", port, false), deadline(), |_| {})
            .await
            .unwrap();
        assert!(!stream.is_tls(), "an rtmp:// target must stay plaintext");
        stream.write_all(b"plain").await.unwrap();
        let mut got = [0u8; 5];
        stream.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"plain");
    }

    // The socket tuning hook (`TCP_NODELAY` + keepalive) has to run on the raw TCP socket
    // for both schemes - under TLS it would otherwise be skipped, and the wire timeline
    // would inherit Nagle's coalescing delay.
    #[tokio::test]
    async fn the_socket_is_tuned_before_tls_wraps_it() {
        let pki = test_pki(true);
        let port = spawn_tls_echo(&pki).await;
        let tuned = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = tuned.clone();
        let _ = Connector::new()
            .connect_with(
                &target("localhost", port, true),
                deadline(),
                move |s| {
                    s.set_nodelay(true).unwrap();
                    flag.store(true, std::sync::atomic::Ordering::SeqCst);
                },
                Some(TlsConfig::Provided(client_config_trusting(&pki.ca_der))),
            )
            .await
            .unwrap();
        assert!(tuned.load(std::sync::atomic::Ordering::SeqCst));
    }

    // A TLS destination that accepts the TCP connection and then says nothing must not
    // hold the destination in `connecting` forever - it has to hit the deadline so the
    // per-destination backoff can retry.
    #[tokio::test]
    async fn a_stalled_tls_handshake_gives_up_at_the_deadline() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        // Accept, then never speak TLS.
        tokio::spawn(async move {
            let held = listener.accept().await;
            tokio::time::sleep(Duration::from_secs(30)).await;
            drop(held);
        });
        let err = Connector::new()
            .connect(
                &target("127.0.0.1", port, true),
                Instant::now() + Duration::from_millis(300),
                |_| {},
            )
            .await
            .expect_err("a silent peer must time out");
        assert!(
            format!("{err:#}") == TLS_TIMEOUT,
            "expected a timeout, got: {err:#}"
        );
    }
}
