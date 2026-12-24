use super::{random, save};
use crate::api::Core;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    env,
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use url::{Url, form_urlencoded};
use uuid::Uuid;

pub fn launch(url: &str) -> io::Result<Child> {
    #[cfg(target_os = "macos")]
    let mut cmd = Command::new("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = Command::new("xdg-open");
    #[cfg(windows)]
    let mut cmd = {
        let root = env::var_os("SystemRoot").ok_or(io::ErrorKind::NotFound)?;
        let mut cmd = Command::new(std::path::PathBuf::from(root).join("System32/rundll32.exe"));
        cmd.arg("url.dll,FileProtocolHandler");
        cmd
    };
    for (name, _) in env::vars_os() {
        let key = name.to_string_lossy().to_ascii_uppercase();
        if key.starts_with("GOVERUN_") || key.starts_with("ROOTCX_") {
            cmd.env_remove(name);
        }
    }
    cmd.arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

pub fn open_app(url: &str) -> bool {
    let Ok(mut child) = launch(url) else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Err(_) => return false,
            Ok(None) if Instant::now() >= deadline => {
                thread::spawn(move || {
                    let _ = child.wait();
                });
                return true;
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn token(text: &str) -> bool {
    text.len() == 43
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

enum Flow {
    Passkey,
    Oidc,
}

struct Callback {
    listener: TcpListener,
    host: String,
    path: String,
    flow: Flow,
}

impl Callback {
    fn new(flow: Flow) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let host = listener.local_addr()?.to_string();
        let path = match flow {
            Flow::Passkey => format!("/{}", URL_SAFE_NO_PAD.encode(random::<32>()?)),
            Flow::Oidc => format!("/callback/{}", Uuid::new_v4()),
        };
        Ok(Self {
            listener,
            host,
            path,
            flow,
        })
    }

    fn read(&self, stream: &mut TcpStream, deadline: Instant) -> Option<String> {
        let mut buffer = [0; 16384];
        let mut offset = 0;
        let deadline = deadline.min(Instant::now() + Duration::from_secs(3));
        loop {
            let time = deadline.checked_duration_since(Instant::now())?;
            stream.set_read_timeout(Some(time)).ok()?;
            let n = stream.read(&mut buffer[offset..]).ok()?;
            if n == 0 {
                return None;
            }
            offset += n;
            let mut headers = [httparse::EMPTY_HEADER; 64];
            let mut req = httparse::Request::new(&mut headers);
            if req.parse(&buffer[..offset]).ok()?.is_partial() {
                continue;
            }
            let mut hosts = req
                .headers
                .iter()
                .filter(|h| h.name.eq_ignore_ascii_case("host"));
            let (path, params) = req.path?.split_once('?')?;
            if req.method != Some("GET")
                || path != self.path
                || hosts.next()?.value != self.host.as_bytes()
                || hosts.next().is_some()
            {
                return None;
            }
            let find = |key: &str| {
                form_urlencoded::parse(params.as_bytes())
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.into_owned())
            };
            return match self.flow {
                Flow::Oidc => find("auth_nonce").filter(|s| !s.is_empty()),
                Flow::Passkey => match find("code") {
                    Some(s) if token(&s) => Some(s),
                    None if find("cancel").as_deref() == Some("1") => Some(String::new()),
                    _ => None,
                },
            };
        }
    }

    fn wait(&self, mut child: Option<Child>, url: &str) -> Result<(TcpStream, String)> {
        let (seconds, message) = match self.flow {
            Flow::Passkey => (180, "Passkey request expired. Run the command again."),
            Flow::Oidc => (120, "Sign-in timed out."),
        };
        let deadline = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < deadline {
            if let Some(proc) = child.as_mut()
                && let Some(status) = proc.try_wait()?
            {
                if !status.success() {
                    show(url)
                }
                child = None;
            }
            let mut stream = match self.listener.accept() {
                Ok((s, _)) => s,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(15));
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            stream.set_nonblocking(false)?;
            stream.set_write_timeout(Some(Duration::from_secs(2)))?;
            if let Some(code) = self.read(&mut stream, deadline) {
                if let Some(mut pending) = child {
                    thread::spawn(move || {
                        let _ = pending.wait();
                    });
                }
                return Ok((stream, code));
            }
            page(stream, "400 Bad Request", "Invalid callback.");
        }
        bail!("{message}")
    }
}

fn show(url: &str) {
    eprintln!("Open this private link on this computer within three minutes.\n{url}");
}

fn page(mut stream: TcpStream, status: &str, message: &str) {
    let body = format!(
        "<!doctype html><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>Goverun</title><body style=\"font:16px system-ui;color:#141b2a;text-align:center;padding:18vh 5vw\"><b style=\"color:#145ee6\">[ &nbsp; ]</b> <b>Goverun</b><h1>{message}</h1>Return to your terminal. You can close this tab."
    );
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
}

fn exchange(api: &Core, start: &Value, manual: bool) -> Result<Value> {
    let mut expected = Url::parse(&api.server)?;
    if expected.scheme() == "http" {
        expected.set_host(Some("localhost"))?
    }
    let origin = expected.origin().ascii_serialization();
    let msg = "Check the passkey origin configured on Core. It must match your server.";
    let ticket = start["ticket"].as_str().filter(|s| token(s)).context(msg)?;
    let verifier = start["verifier"]
        .as_str()
        .filter(|s| token(s))
        .context(msg)?;
    ensure!(start["origin"] == origin, "{msg}");
    let callback = Callback::new(Flow::Passkey)?;
    let url = format!(
        "{origin}/api/v1/auth/native/passkey#{ticket}.{}.{}",
        callback.listener.local_addr()?.port(),
        &callback.path[1..]
    );
    let child = if manual {
        None
    } else {
        eprintln!("Continue in your browser. If it does not open, retry with --no-browser.");
        launch(&url).ok()
    };
    if child.is_none() {
        show(&url)
    }
    let (stream, code) = callback.wait(child, &url)?;
    drop(callback);
    if code.is_empty() {
        page(stream, "200 OK", "Request cancelled");
        bail!("Passkey request cancelled.")
    }
    let result = api.post(
        "auth/native/passkey/finish",
        &json!({"verifier":verifier,"code":code}),
    );
    page(
        stream,
        "200 OK",
        match &result {
            Ok(v) if v["ticket"].is_string() => "Identity verified",
            Ok(_) => "You’re signed in",
            Err(_) => "Could not complete the request",
        },
    );
    result
}

pub fn passkey(api: &Core, data: &Value, manual: bool) -> Result<Value> {
    let endpoint = if data["addPasskey"] == true {
        "auth/native/login"
    } else {
        "auth/native/passkey/start"
    };
    let start = api.post(endpoint, data)?;
    let result = exchange(api, &start, manual)?;
    if !result["ticket"].is_string() {
        return Ok(result);
    }
    eprintln!("Now choose another authenticator to save your backup passkey.");
    exchange(api, &result, manual)
}

pub fn oidc(api: &Core, provider: Option<&str>) -> Result<()> {
    let provider = provider.filter(|v| !v.is_empty()).unwrap_or("rootcx");
    ensure!(
        provider
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
        "Invalid OIDC provider."
    );
    let callback = Callback::new(Flow::Oidc)?;
    let mut url = Url::parse(&format!(
        "{}/api/v1/auth/oidc/{provider}/authorize",
        api.server
    ))?;
    url.query_pairs_mut()
        .append_pair(
            "redirect_uri",
            &format!("http://{}{}", callback.host, callback.path),
        )
        .append_pair("token_delivery", "nonce");
    eprintln!("Open this link to sign in within two minutes:\n{url}");
    let (stream, nonce) = callback.wait(None, "")?;
    drop(callback);
    page(stream, "200 OK", "Return to the terminal to check sign-in.");
    let response = api.request(
        Method::POST,
        "auth/nonce-exchange",
        Some(serde_json::to_vec(&json!({"nonce":nonce}))?),
        15,
    )?;
    ensure!(
        response.status().is_success(),
        "Sign-in failed with HTTP {}",
        response.status().as_u16()
    );
    let file = save(api, &response.json().context("Invalid reply from Core.")?)?;
    eprintln!("Signed in to {}", api.server);
    println!("{}", file.display());
    Ok(())
}
