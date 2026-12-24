use anyhow::{Result, ensure};
use console::Term;
use std::{
    env,
    io::{self, IsTerminal, Write},
};

pub fn interactive() -> bool {
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && io::stderr().is_terminal()
        && env::var("TERM").as_deref() != Ok("dumb")
        && env::var_os("CI").is_none_or(|v| v.is_empty())
}

pub fn ask(label: &str, hidden: bool) -> Result<String> {
    ensure!(
        io::stdin().is_terminal() && io::stderr().is_terminal(),
        "Run this command in an interactive terminal or supply the enrollment JSON with --stdin."
    );
    let hint = if hidden { " [hidden]" } else { "" };
    eprint!("? {label}{hint}: ");
    io::stderr().flush()?;
    if hidden {
        return Ok(Term::stderr().read_secure_line()?);
    }
    let mut line = String::new();
    ensure!(io::stdin().read_line(&mut line)? > 0, "Input closed.");
    Ok(line.trim().into())
}

pub fn required(label: &str) -> Result<String> {
    loop {
        let reply = ask(label, false)?;
        if !reply.is_empty() {
            return Ok(reply);
        }
    }
}

pub struct PrivateScreen;
impl PrivateScreen {
    pub fn enter() -> Self {
        eprint!("\x1b[?1049h");
        Self
    }
}
impl Drop for PrivateScreen {
    fn drop(&mut self) {
        eprint!("\x1b[?1049l")
    }
}
