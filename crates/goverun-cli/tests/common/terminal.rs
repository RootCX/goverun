//! Drive the real native CLI under a private pseudo-terminal. The child sees
//! ordinary terminal input, including a separate non-echoing password prompt.
use std::{
    fs::File,
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    process::{Command, ExitStatus},
    ptr, thread,
    time::{Duration, Instant},
};

pub struct Terminal {
    cmd: Command,
    steps: Vec<(String, Input)>,
    timeout: Duration,
    dimensions: (u16, u16),
}

enum Input {
    Key(String),
    Interrupt,
    Action(Box<dyn FnOnce() + Send>),
    Line(Box<dyn FnOnce(&str) + Send>),
}

pub struct Transcript {
    pub text: String,
    pub status: ExitStatus,
}

impl Transcript {
    pub fn success(&self) {
        assert!(self.status.success(), "{}", diagnostic(&self.text))
    }
    pub fn failed(&self, reason: &str) {
        assert!(
            !self.status.success() && self.text.contains(reason),
            "{}",
            diagnostic(&self.text)
        )
    }
}

impl Terminal {
    pub fn new(mut cmd: Command) -> Self {
        cmd.env_remove("CI")
            .env("TERM", "xterm")
            .env("NO_COLOR", "1");
        Self {
            cmd,
            steps: vec![],
            timeout: Duration::from_secs(22),
            dimensions: (32, 120),
        }
    }

    pub fn display(mut self, term: &str, color: bool, rows: u16, cols: u16) -> Self {
        self.cmd.env("TERM", term);
        if color {
            self.cmd.env_remove("NO_COLOR");
        }
        self.dimensions = (rows, cols);
        self
    }

    pub fn answer(mut self, question: &str, answer: &str) -> Self {
        self.steps
            .push((question.into(), Input::Key(answer.into())));
        self
    }
    pub fn interrupt(mut self, question: &str) -> Self {
        self.steps.push((question.into(), Input::Interrupt));
        self
    }
    pub fn action(mut self, question: &str, action: impl FnOnce() + Send + 'static) -> Self {
        self.steps
            .push((question.into(), Input::Action(Box::new(action))));
        self
    }

    pub fn timeout(mut self, seconds: u64) -> Self {
        self.timeout = Duration::from_secs(seconds);
        self
    }

    pub fn line(mut self, prefix: &str, handler: impl FnOnce(&str) + Send + 'static) -> Self {
        self.steps
            .push((prefix.into(), Input::Line(Box::new(handler))));
        self
    }

    pub fn run(mut self) -> Transcript {
        let (mut master, slave) = pty(self.dimensions);
        let mut child = self
            .cmd
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave)
            .spawn()
            .unwrap();
        drop(self.cmd);
        let mut steps = self.steps.into_iter().peekable();
        let mut bytes = Vec::new();
        let mut text = String::new();
        let mut matched = 0;
        let deadline = Instant::now() + self.timeout;
        let mut buf = [0; 8192];
        loop {
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "Terminal timed out at {:?}. {}",
                    steps.peek().map(|(s, _)| s),
                    diagnostic(&text)
                );
            }
            let mut fd = libc::pollfd {
                fd: master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: fd is a valid single descriptor for the whole call.
            let n = unsafe { libc::poll(&mut fd, 1, 25) };
            // The last diagnostic can arrive between a poll timeout and waitpid.
            // Drain the terminal through EOF (or Linux EIO) even after exit.
            if n > 0 && fd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                match master.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        bytes.extend_from_slice(&buf[..n]);
                        text = String::from_utf8_lossy(&bytes).into_owned();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
                    Err(e) => panic!("{e}"),
                }
                while let Some((q, kind)) = steps.peek() {
                    let Some(offset) = text[matched..].find(q) else {
                        break;
                    };
                    let start = matched + offset;
                    if matches!(kind, Input::Line(_)) && !text[start..].contains('\n') {
                        break;
                    }
                    matched = start + q.len();
                    let (_, input) = steps.next().unwrap();
                    // Allow raw / hidden input mode to be set after drawing a prompt.
                    thread::sleep(Duration::from_millis(45));
                    match input {
                        Input::Key(value) => master.write_all(value.as_bytes()).unwrap(),
                        Input::Action(action) => action(),
                        Input::Line(handler) => {
                            let end = matched + text[matched..].find('\n').unwrap();
                            handler(text[start..end].trim_end());
                            matched = end + 1;
                        }
                        Input::Interrupt => {
                            // SAFETY: only the child spawned here is signaled. Its
                            // PID is reserved until the matching wait below.
                            assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
                        }
                    }
                }
            } else if n < 0 {
                assert_eq!(
                    std::io::Error::last_os_error().kind(),
                    std::io::ErrorKind::Interrupted
                );
            }
        }
        let status = child.wait().unwrap();
        assert!(
            steps.peek().is_none(),
            "Expected {:?}. {}",
            steps.peek().map(|(s, _)| s),
            diagnostic(&text)
        );
        Transcript { text, status }
    }
}

fn diagnostic(text: &str) -> String {
    regex::Regex::new(r"[a-zA-Z0-9_-]{24,}")
        .unwrap()
        .replace_all(text, "…")
        .into_owned()
}

fn pty((rows, cols): (u16, u16)) -> (File, File) {
    let (mut master, mut slave) = (-1, -1);
    let mut size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: openpty initializes both descriptors. No terminal name or
    // termios structure is requested. Files take sole ownership on success.
    unsafe {
        assert_eq!(
            libc::openpty(
                &mut master,
                &mut slave,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::addr_of_mut!(size)
            ),
            0
        );
        let files = (File::from_raw_fd(master), File::from_raw_fd(slave));
        for fd in [master, slave] {
            assert_eq!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC), 0);
        }
        files
    }
}
