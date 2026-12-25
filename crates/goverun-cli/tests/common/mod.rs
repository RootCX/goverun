use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};
use tempfile::{TempDir, tempdir};

pub struct Fixture {
    pub root: TempDir,
    pub origin: String,
    listener: TcpListener,
}

pub struct Call {
    pub route: String,
    pub authorization: String,
    pub bytes: Vec<u8>,
}

impl Call {
    pub fn body(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap()
    }
}

impl Fixture {
    pub fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let root = tempdir().unwrap();
        let home = root.path().join("home");
        let fixture = Self {
            root,
            origin,
            listener,
        };
        // The CLI initializes a private profile on Windows.
        #[cfg(windows)]
        {
            fs::create_dir(fixture.root.path().join("project")).unwrap();
            let status = fixture
                .cli()
                .current_dir(fixture.root.path().join("project"))
                .arg("link")
                .status()
                .unwrap();
            assert!(status.success());
        }
        let dir = home.join("sessions");
        fs::create_dir_all(&dir).unwrap();
        let session = dir.join(format!("{:x}", Sha256::digest(&fixture.origin)));
        fs::write(&session, "private-test-session").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(session, fs::Permissions::from_mode(0o600)).unwrap();
        }
        fixture
    }

    pub fn cli(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_goverun"));
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GOVERUN_")
            {
                cmd.env_remove(k);
            }
        }
        cmd.env("GOVERUN_HOME", self.root.path().join("home"))
            .current_dir(self.root.path());
        cmd
    }

    pub fn invoke(&self, args: &[&str], replies: Vec<(u16, String)>) -> (Output, Vec<Call>) {
        let mut cmd = self.cli();
        cmd.args(args).args(["--server", &self.origin]);
        self.serve(cmd, move |i, _| {
            replies.get(i).cloned().expect("unexpected request")
        })
    }

    pub fn serve(
        &self,
        mut cmd: Command,
        reply: impl FnMut(usize, &Call) -> (u16, String),
    ) -> (Output, Vec<Call>) {
        self.serve_with(move || cmd.output().unwrap(), reply)
    }

    pub fn serve_with<T: Send + 'static>(
        &self,
        run: impl FnOnce() -> T + Send + 'static,
        mut reply: impl FnMut(usize, &Call) -> (u16, String),
    ) -> (T, Vec<Call>) {
        let runner = thread::spawn(run);
        let mut calls = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !runner.is_finished() {
            assert!(Instant::now() < deadline, "test request timed out");
            let (mut socket, _) = match self.listener.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut route = String::new();
            reader.read_line(&mut route).unwrap();
            let mut authorization = String::new();
            let mut size = 0;
            for header in reader.by_ref().lines() {
                let header = header.unwrap();
                if header.is_empty() {
                    break;
                }
                let (name, value) = header.split_once(':').unwrap();
                match name.to_ascii_lowercase().as_str() {
                    "content-length" => size = value.trim().parse().unwrap(),
                    "authorization" => authorization = value.trim().into(),
                    _ => (),
                }
            }
            let mut bytes = vec![0; size];
            reader.read_exact(&mut bytes).unwrap();
            let call = Call {
                route: route.split(" HTTP/").next().unwrap().into(),
                bytes,
                authorization,
            };
            let (code, body) = reply(calls.len(), &call);
            calls.push(call);
            write!(socket,"HTTP/1.1 {code} Test\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\nX-RootCX-Trace: aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee\r\nLocation: /other\r\n\r\n{body}",body.len()).unwrap();
        }
        (runner.join().unwrap(), calls)
    }
}
