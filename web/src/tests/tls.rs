// SPDX-License-Identifier: GPL-3.0-or-later
//! The encrypted page, with a certificate made by root's own helper (`web-certificate.sh`).

use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{
    TlsConnector,
    rustls::{
        ClientConfig, RootCertStore,
        pki_types::{CertificateDer, ServerName, pem::PemObject},
    },
};

/// Runs the helper on a folder of the test. False where the machine has no openssl.
fn helper(dir: &std::path::Path, what: &[&str]) -> bool {
    if std::process::Command::new("openssl")
        .arg("version")
        .output()
        .is_err()
    {
        eprintln!("no openssl here: not tested");
        return false;
    }
    std::fs::write(dir.join("names"), "box.example.org\n").unwrap();
    let group = std::process::Command::new("id")
        .arg("-gn")
        .output()
        .unwrap();
    let out = std::process::Command::new("bash")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../web-certificate.sh"
        ))
        .args(what)
        .env("LLM_BOX_HTTPS_DIR", dir.join("https"))
        .env("LLM_BOX_NAMES", dir.join("names"))
        .env(
            "LLM_BOX_HTTPS_GROUP",
            String::from_utf8(group.stdout).unwrap().trim(),
        )
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    true
}

/// One request as a device that trusts the authority in `ca` makes it, asking for `name`.
async fn get_tls(at: std::net::SocketAddr, ca: &[u8], name: &str, req: &str) -> io::Result<String> {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_slice(ca).unwrap())
        .unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let tcp = tokio::net::TcpStream::connect(at).await?;
    let mut tls = TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from(name.to_string()).unwrap(), tcp)
        .await?;
    tls.write_all(req.as_bytes()).await?;
    let mut answer = String::new();
    // A server may close without saying goodbye.
    let _ = tls.read_to_string(&mut answer).await;
    Ok(answer)
}

#[tokio::test]
async fn the_page_is_served_encrypted_and_a_new_certificate_is_taken_up() {
    let e = env().await;
    let t = tempfile::tempdir().unwrap();
    if !helper(t.path(), &[]) {
        return;
    }
    let dir = t.path().join("https");
    let certificate = Arc::new(https::Certificate::load(&dir).unwrap());
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = tcp.local_addr().unwrap();
    let listener = https::Encrypted::new(tcp, certificate.clone()).unwrap();
    let router = https::on_encrypted(routes(e.app.clone()));
    tokio::spawn(axum::serve(listener, router).into_future());

    let ca = std::fs::read(dir.join("ca.crt")).unwrap();
    let body = "name=demo&password=secret-pass";
    let sign_in = format!(
        "POST /login HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    set_account(&e.app.store.state, "demo\nsecret-pass\n".as_bytes(), 1000).unwrap();
    // A device that opens a connection and says nothing keeps nobody out.
    let _silent = tokio::net::TcpStream::connect(at).await.unwrap();
    let answer = get_tls(at, &ca, "box.example.org", &sign_in).await.unwrap();
    assert!(answer.contains("SameSite=Strict"), "{answer}");
    assert!(answer.to_lowercase().contains("; secure\r\n"), "{answer}");
    // Another name is not in the certificate.
    assert!(get_tls(at, &ca, "example.org", &sign_in).await.is_err());

    // The authority made anew: the next connection has a certificate of the new one.
    helper(t.path(), &["new-authority"]);
    certificate.look_again();
    assert!(get_tls(at, &ca, "box.example.org", &sign_in).await.is_err());
    let ca = std::fs::read(dir.join("ca.crt")).unwrap();
    assert!(get_tls(at, &ca, "box.example.org", &sign_in).await.is_ok());

    // A broken one is not taken.
    std::fs::write(dir.join("cert.pem"), "nothing").unwrap();
    certificate.look_again();
    assert!(get_tls(at, &ca, "box.example.org", &sign_in).await.is_ok());
}

#[tokio::test]
async fn unencrypted_the_page_is_for_this_machine_only() {
    let e = env().await;
    let t = tempfile::tempdir().unwrap();
    if !helper(t.path(), &[]) {
        return;
    }
    let certificate = Arc::new(https::Certificate::load(&t.path().join("https")).unwrap());
    let plain = https::on_plain(
        routes(e.app.clone()),
        e.app.clone(),
        certificate.clone(),
        443,
    );
    let ask = async |method: &str, host: &str, path: &str| {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", host)
            .header("authorization", format!("Bearer {}", e.key))
            .body(Body::empty())
            .unwrap();
        let r = plain.clone().oneshot(req).await.unwrap();
        let status = r.status();
        let bytes = r.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    };
    for host in ["127.0.0.1:9932", "localhost:9932", "[::1]:9932"] {
        assert_eq!(ask("GET", host, "/api/projects").await.0, StatusCode::OK);
    }
    let (s, page) = ask("GET", "192.168.1.20", "/").await;
    assert_eq!(s, StatusCode::OK);
    assert!(page.contains("href=\"https://192.168.1.20/\"") && !page.contains("password"));
    assert!(
        ask("GET", "192.168.1.20", "/llm-box-ca.crt")
            .await
            .1
            .starts_with("-----BEGIN CERT")
    );
    for (method, path) in [
        ("GET", "/api/projects"),
        ("POST", "/login"),
        ("POST", "/api/projects"),
    ] {
        assert_eq!(
            ask(method, "192.168.1.20", path).await.0,
            StatusCode::FORBIDDEN
        );
    }
    let (_, page) = ask("GET", "evil.example", "/").await;
    assert!(page.contains("/etc/llm-box/names") && !page.contains("ca.crt"));

    // With a certificate that devices know, straight on, and nothing to download.
    std::fs::remove_file(t.path().join("https/ca.crt")).unwrap();
    assert_eq!(
        ask("GET", "192.168.1.20", "/x").await.0,
        StatusCode::TEMPORARY_REDIRECT
    );
}
