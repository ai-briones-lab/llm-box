// SPDX-License-Identifier: GPL-3.0-or-later
//! The page over an encrypted connection, once root turned it on (`llm-box https on`). Root's
//! helper keeps in one folder what is served: `cert.pem` (the certificate, then those above
//! it), `key.pem`, and `ca.crt` when the certificate is from the box's own authority, which
//! each device has to be told to trust. A new certificate is taken up while the server runs.
//!
//! Beside it the unencrypted port stays, for this machine itself (SSH, the desktop app,
//! scripts: by the name localhost or 127.0.0.1). Who comes to it from the network gets no
//! sign-in there: a page that says where the encrypted one is, and hands out `ca.crt`.

use std::{
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    },
    server::TlsStream,
};

use crate::App;

/// How long a device may take to agree on the encryption, and how many may be at it at once:
/// one that opens connections and says nothing does not keep the others out.
const HANDSHAKE: Duration = Duration::from_secs(10);
const AT_ONCE: usize = 256;
const LOOK_AGAIN: Duration = Duration::from_secs(30);

pub struct Certificate {
    dir: PathBuf,
    /// What is served, and when its files were last written.
    now: Mutex<(Arc<ServerConfig>, Stamp)>,
}

type Stamp = [Option<SystemTime>; 2];

impl Certificate {
    pub fn load(dir: &Path) -> io::Result<Self> {
        let stamp = stamp(dir);
        Ok(Certificate {
            dir: dir.to_path_buf(),
            now: Mutex::new((read(dir)?, stamp)),
        })
    }

    fn current(&self) -> Arc<ServerConfig> {
        self.now.lock().unwrap().0.clone()
    }

    /// Takes up a certificate written since. One that cannot be used leaves the last in place.
    pub fn look_again(&self) {
        let new = stamp(&self.dir);
        if self.now.lock().unwrap().1 == new {
            return;
        }
        match read(&self.dir) {
            Ok(config) => {
                *self.now.lock().unwrap() = (config, new);
                eprintln!("llm-box-web: a new certificate is served");
            }
            Err(e) => eprintln!("llm-box-web: the new certificate is not taken: {e}"),
        }
    }

    /// The box's own authority, when the certificate is from it.
    fn authority(&self) -> Option<Vec<u8>> {
        std::fs::read(self.dir.join("ca.crt")).ok()
    }
}

fn stamp(dir: &Path) -> Stamp {
    ["cert.pem", "key.pem"].map(|f| std::fs::metadata(dir.join(f)).ok()?.modified().ok())
}

fn read(dir: &Path) -> io::Result<Arc<ServerConfig>> {
    let bad = |file: &str, e: &dyn std::fmt::Display| {
        io::Error::other(format!("{}: {e}", dir.join(file).display()))
    };
    let chain = CertificateDer::pem_file_iter(dir.join("cert.pem"))
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|e| bad("cert.pem", &e))?;
    let key = PrivateKeyDer::from_pem_file(dir.join("key.pem")).map_err(|e| bad("key.pem", &e))?;
    // Deprecated for lacking post-quantum key exchange; the other provider needs CMake and much
    // longer to build on the box.
    #[allow(deprecated)]
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(|e| bad("cert.pem and key.pem", &e))?;
    // The conversations and the terminal are WebSockets, which HTTP/2 does another way.
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// Connections whose encryption is agreed on, for `axum::serve`.
pub struct Encrypted {
    ready: mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    addr: SocketAddr,
}

impl Encrypted {
    pub fn new(tcp: TcpListener, certificate: Arc<Certificate>) -> io::Result<Self> {
        let addr = tcp.local_addr()?;
        let (done, ready) = mpsc::channel(16);
        let watched = certificate.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(LOOK_AGAIN).await;
                watched.look_again();
            }
        });
        tokio::spawn(async move {
            let places = Arc::new(Semaphore::new(AT_ONCE));
            while let Ok(place) = places.clone().acquire_owned().await {
                let (stream, from) = match tcp.accept().await {
                    Ok(c) => c,
                    Err(_) => {
                        // No more files may be open, or the device was gone already.
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                let acceptor = TlsAcceptor::from(certificate.current());
                let done = done.clone();
                tokio::spawn(async move {
                    // A device that does not trust the certificate ends here: nothing to say.
                    if let Ok(Ok(tls)) =
                        tokio::time::timeout(HANDSHAKE, acceptor.accept(stream)).await
                    {
                        drop(place);
                        let _ = done.send((tls, from)).await;
                    }
                });
            }
        });
        Ok(Encrypted { ready, addr })
    }
}

impl axum::serve::Listener for Encrypted {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.ready.recv().await {
            Some(c) => c,
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(self.addr)
    }
}

/// The page on the encrypted port: its cookie is for encrypted connections only.
pub fn on_encrypted(router: Router) -> Router {
    router.layer(middleware::from_fn(async |mut req: Request, next: Next| {
        req.extensions_mut().insert(crate::mailbox::Encrypted);
        let mut answer = next.run(req).await;
        if let Some(cookie) = answer.headers().get(header::SET_COOKIE) {
            if let Ok(v) = HeaderValue::from_bytes(&[cookie.as_bytes(), b"; Secure"].concat()) {
                answer.headers_mut().insert(header::SET_COOKIE, v);
            }
        }
        answer
    }))
}

struct Elsewhere {
    app: Arc<App>,
    certificate: Arc<Certificate>,
    /// The port in the encrypted page's address, as devices see it.
    port: u16,
}

/// The unencrypted port while the encrypted one is on: the page for this machine, the way to
/// the encrypted one for everybody else.
pub fn on_plain(router: Router, app: Arc<App>, certificate: Arc<Certificate>, port: u16) -> Router {
    let state = Arc::new(Elsewhere {
        app,
        certificate,
        port,
    });
    router.layer(middleware::from_fn_with_state(state, elsewhere))
}

/// The host a request came for, without its port.
pub fn host(headers: &HeaderMap) -> Option<&str> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    if host.starts_with('[') {
        return host.find(']').map(|i| &host[..=i]);
    }
    Some(host.split(':').next().unwrap_or(host))
}

/// Whether what the browser sends is safe from others on the network.
pub fn private(encrypted: bool, headers: &HeaderMap) -> bool {
    encrypted || host(headers).is_some_and(is_this_machine)
}

pub fn is_this_machine(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host == "[::1]"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

async fn elsewhere(State(s): State<Arc<Elsewhere>>, req: Request, next: Next) -> Response {
    let Some(host) = host(req.headers()) else {
        // Every browser sends one: a script, which must not send the key or a password here.
        return use_https();
    };
    // A name that is not the box's is refused by the page itself, with what to do about it.
    if is_this_machine(host) || s.app.hosts.refuses(req.uri(), req.headers()).is_some() {
        return next.run(req).await;
    }
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return use_https();
    }
    let port = match s.port {
        443 => String::new(),
        p => format!(":{p}"),
    };
    let authority = s.certificate.authority();
    match (req.uri().path(), authority) {
        ("/llm-box-ca.crt", Some(ca)) => (
            [
                (header::CONTENT_TYPE, "application/x-x509-ca-cert"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"llm-box-ca.crt\"",
                ),
                (header::CACHE_CONTROL, "no-store"),
            ],
            ca,
        )
            .into_response(),
        (path, _) if path.starts_with("/api") => use_https(),
        // Every device trusts it already, or it is not ours to help with: straight there.
        (_, None) => Redirect::temporary(&format!("https://{host}{port}/")).into_response(),
        // The host is a name `Hosts` takes, or an address: nothing in it to escape.
        _ => (
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (header::CACHE_CONTROL, "no-store"),
                (header::X_FRAME_OPTIONS, "DENY"),
                (
                    header::CONTENT_SECURITY_POLICY,
                    "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src https:; base-uri 'none'; form-action 'none'",
                ),
            ],
            include_str!("../static/https.html").replace("{HTTPS}", &format!("https://{host}{port}")),
        )
            .into_response(),
    }
}

fn use_https() -> Response {
    (
        StatusCode::FORBIDDEN,
        "this box answers over an encrypted connection only: use https",
    )
        .into_response()
}
