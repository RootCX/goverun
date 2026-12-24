//! Test the public command and release renderer with a real curl. Only the
//! download origin changes. Trust is scoped to the disposable client process.
use super::*;
use rustls::{
    ServerConfig, ServerConnection, StreamOwned,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use std::{
    env::consts::{ARCH, OS},
    io::{BufRead, BufReader},
    net::TcpListener,
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

fn certificate(root: &Path) -> Result<Arc<ServerConfig>> {
    fs::write(
        root.join("test.cnf"),
        "[req]\nprompt=no\ndistinguished_name=dn\nx509_extensions=ext\n[dn]\nCN=127.0.0.1\n[ext]\nsubjectAltName=IP:127.0.0.1\n",
    )?;
    let result = Command::new("openssl")
        .current_dir(root)
        .args([
            "req", "-newkey", "rsa:2048", "-nodes", "-x509", "-days", "1", "-config", "test.cnf",
            "-keyout", "key.pem", "-out", "cert.pem",
        ])
        .output()?;
    ensure!(result.status.success(), "{result:?}");
    let cert = CertificateDer::from_pem_file(root.join("cert.pem"))?;
    let key = PrivateKeyDer::from_pem_file(root.join("key.pem"))?;
    #[expect(
        deprecated,
        reason = "Use the same explicit ring provider as the native client"
    )]
    let provider = rustls::crypto::ring::default_provider();
    Ok(Arc::new(
        ServerConfig::builder_with_provider(provider.into())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)?,
    ))
}

enum Reply<'a> {
    Redirect(&'a str),
    Bytes(&'a [u8]),
    Truncated,
}

#[test]
#[ignore = "set GOVERUN_TEST_BINARY to a native executable and provide OpenSSL and curl"]
fn real_https_install_and_upgrade() -> Result<()> {
    let candidate = fs::read(env::var("GOVERUN_TEST_BINARY")?)?;
    let name = asset(OS, ARCH);
    let mut sums: BTreeMap<_, _> = PLATFORMS
        .into_iter()
        .map(|(os, arch)| (asset(os, arch), "0".repeat(64)))
        .collect();
    sums.insert(name.clone(), digest(&candidate));
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let config = certificate(root)?;
    let server = TcpListener::bind("127.0.0.1:0")?;
    server.set_nonblocking(true)?;
    let origin = format!("https://{}", server.local_addr()?);
    let script = installers(&sums)?[0]
        .1
        .replace("https://github.com", &origin);
    let command = include_str!("../../../../README.md")
        .lines()
        .find(|l| l.starts_with("goverun_install=$(curl "))
        .unwrap()
        .replace("https://github.com", &origin);
    let tools = root.join("tools");
    fs::create_dir(&tools)?;
    let prepare = Command::new("sh")
        .current_dir(&tools)
        .arg("-ec")
        .arg(
            r#"
        for tool in curl sh uname mkdir rmdir mktemp rm mv chmod shasum sha256sum; do
            if program=$(command -v "$tool"); then ln -s "$program" "$tool"; fi
        done
    "#,
        )
        .status()?;
    ensure!(prepare.success(), "Cannot prepare client tools");
    let home = root.join("user home");
    fs::create_dir(&home)?;
    let installed = home.join(".local/bin/goverun");
    let latest = "/RootCX/goverun/releases/latest/download/install.sh";
    let pinned = format!("/RootCX/goverun/releases/download/v{VERSION}/{name}");
    let attempt = |replies: Vec<(&str, Reply<'_>)>| -> Result<std::process::Output> {
        let mut child = Command::new("sh")
            .env_clear()
            .env("PATH", &tools)
            .env("HOME", &home)
            .env("CURL_CA_BUNDLE", root.join("cert.pem"))
            .current_dir(&home)
            .args(["-c", &command])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(45);
        let mut expected = replies.into_iter();
        while child.try_wait()?.is_none() {
            if Instant::now() > deadline {
                child.kill()?;
                child.wait()?;
                bail!("Installer timeout");
            }
            let (socket, _) = match server.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            socket.set_nonblocking(false)?;
            socket.set_read_timeout(Some(Duration::from_secs(10)))?;
            socket.set_write_timeout(Some(Duration::from_secs(10)))?;
            let mut connection = StreamOwned::new(ServerConnection::new(config.clone())?, socket);
            let mut headers = BufReader::new(&mut connection).lines();
            let request = headers.next().context("missing request")??;
            let (path, reply) = expected.next().context("unexpected curl request")?;
            assert_eq!(request, format!("GET {path} HTTP/1.1"));
            for line in headers {
                if line?.is_empty() {
                    break;
                }
            }
            match reply {
                Reply::Redirect(to) => write!(
                    connection,
                    "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )?,
                Reply::Bytes(bytes) => {
                    write!(
                        connection,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    )?;
                    connection.write_all(bytes)?;
                }
                Reply::Truncated => write!(
                    connection,
                    "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n: > incomplete\n"
                )?,
            }
            connection.conn.send_close_notify();
            connection.flush()?;
        }
        let output = child.wait_with_output()?;
        ensure!(
            expected.next().is_none(),
            "Incomplete request sequence: {output:?}"
        );
        Ok(output)
    };
    let stopped = attempt(vec![(latest, Reply::Truncated)])?;
    assert_eq!(stopped.status.code(), Some(18), "{stopped:?}");
    assert!(!home.join("incomplete").exists());
    let insecure = attempt(vec![(
        latest,
        Reply::Redirect("http://127.0.0.1:1/forbidden"),
    )])?;
    assert_eq!(insecure.status.code(), Some(1), "{insecure:?}");
    assert!(String::from_utf8_lossy(&insecure.stderr).contains("curl: (1)"));
    assert!(!installed.exists());
    for _ in 0..2 {
        let out = attempt(vec![
            (latest, Reply::Redirect("/installer")),
            ("/installer", Reply::Bytes(script.as_bytes())),
            (&pinned, Reply::Redirect("/payload")),
            ("/payload", Reply::Bytes(&candidate)),
        ])?;
        ensure!(out.status.success(), "{out:?}");
        assert_eq!(hash(&installed)?, sums[&name]);
    }
    let corrupt = attempt(vec![
        (latest, Reply::Bytes(script.as_bytes())),
        (&pinned, Reply::Bytes(b"corrupt")),
    ])?;
    assert!(
        !corrupt.status.success()
            && String::from_utf8_lossy(&corrupt.stderr).contains("checksum mismatch")
    );
    assert_eq!(hash(&installed)?, sums[&name]);
    assert_eq!(fs::read_dir(installed.parent().unwrap())?.count(), 1);
    Ok(())
}
