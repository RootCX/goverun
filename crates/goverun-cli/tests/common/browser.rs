//! Exercise only a newly launched headless browser in a disposable profile.
//! Chromium's debugging pipe speaks null-delimited JSON on descriptors 3/4.
//! No listening port, existing browser session or JavaScript runner is needed.
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    io::{self, BufRead, BufReader, PipeWriter, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use tempfile::{TempDir, tempdir};

pub struct Browser {
    child: Child,
    _profile: TempDir,
    input: PipeWriter,
    replies: Receiver<Value>,
    seq: u64,
    session: String,
}

impl Browser {
    pub fn launch(executable: &OsStr) -> Self {
        let profile = tempdir().unwrap();
        let (reader, input) = io::pipe().unwrap();
        let (output, writer) = io::pipe().unwrap();
        let mut cmd = Command::new(executable);
        cmd.arg(format!("--user-data-dir={}", profile.path().display()))
            .args([
                "--headless",
                "--disable-background-networking",
                "--disable-component-update",
                "--no-default-browser-check",
                "--no-first-run",
                "--no-proxy-server",
                "--remote-debugging-pipe",
                "about:blank",
            ])
            .env("HOME", profile.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy().starts_with("GOVERUN_") {
                cmd.env_remove(k);
            }
        }
        let (read_fd, write_fd) = (reader.as_raw_fd(), writer.as_raw_fd());
        // SAFETY: the two live descriptors are inherited across fork. Copy
        // both above 4 before replacing either descriptor in the child.
        unsafe {
            cmd.pre_exec(move || {
                let r = libc::fcntl(read_fd, libc::F_DUPFD_CLOEXEC, 5);
                let w = libc::fcntl(write_fd, libc::F_DUPFD_CLOEXEC, 5);
                if r < 0 || w < 0 || libc::dup2(r, 3) < 0 || libc::dup2(w, 4) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().expect("Launch a local Chromium executable");
        drop((reader, writer));
        let (tx, replies) = mpsc::channel();
        thread::spawn(move || {
            for msg in BufReader::new(output).split(0) {
                let Ok(data) = msg else { break };
                let Ok(value) = serde_json::from_slice::<Value>(&data) else {
                    break;
                };
                if value["id"].is_number() && tx.send(value).is_err() {
                    break;
                }
            }
        });
        let mut b = Self {
            child,
            _profile: profile,
            input,
            replies,
            seq: 0,
            session: String::new(),
        };
        let target = b.call("Target.createTarget", json!({"url":"about:blank"}));
        let attached = b.call(
            "Target.attachToTarget",
            json!({"targetId":target["targetId"],"flatten":true}),
        );
        b.session = attached["sessionId"].as_str().unwrap().into();
        b
    }

    pub fn call(&mut self, method: &str, params: Value) -> Value {
        self.seq += 1;
        let mut msg = json!({"id":self.seq,"method":method,"params":params});
        if !self.session.is_empty() {
            msg["sessionId"] = self.session.clone().into()
        }
        let mut bytes = serde_json::to_vec(&msg).unwrap();
        bytes.push(0);
        self.input.write_all(&bytes).unwrap();
        let reply = self
            .replies
            .recv_timeout(Duration::from_secs(15))
            .expect("Chromium did not answer");
        assert!(
            reply["id"] == self.seq && reply["error"].is_null(),
            "Chromium failed to run {method}"
        );
        reply["result"].clone()
    }

    pub fn wait(&mut self, condition: &str) {
        let start = Instant::now();
        loop {
            let r = self.call(
                "Runtime.evaluate",
                json!({"expression":format!("Boolean({condition})"),"returnByValue":true}),
            );
            if r["result"]["value"] == true {
                return;
            }
            if start.elapsed() >= Duration::from_secs(10) {
                let info=self.call("Runtime.evaluate",json!({
                    "expression":"({host:location.hostname,status:performance.getEntriesByType('navigation')[0]?.responseStatus,rows:document.querySelectorAll('.row').length,login:location.pathname==='/.goverun/login',expired:document.body?.innerText.includes('expired')})","returnByValue":true
                }));
                panic!(
                    "Browser check timed out for {condition} ({})",
                    info["result"]["value"]
                );
            }
            thread::sleep(Duration::from_millis(60));
        }
    }

    pub fn run(&mut self, script: &str) {
        let response = self.call(
            "Runtime.evaluate",
            json!({"expression":script,"awaitPromise":true,"userGesture":true}),
        );
        assert!(
            response["exceptionDetails"].is_null(),
            "Browser action failed"
        );
    }
}
impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
