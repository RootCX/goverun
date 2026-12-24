use crate::platform::{capture, client_command};
use anyhow::{Context, Result, ensure};
use std::{env, process::Command, time::Duration};

fn eligible(host: &str, windows: bool) -> bool {
    if host.contains(['\n', '\r', '\0']) {
        return false;
    }
    if windows {
        matches!(
            host.strip_prefix("npipe:////./pipe/"),
            Some("docker_engine" | "dockerDesktopLinuxEngine" | "docker_engine_linux")
        )
    } else {
        host.starts_with("unix:///")
    }
}

#[derive(Clone)]
pub struct Docker {
    pub host: String,
}

impl Docker {
    pub fn local() -> Result<Self> {
        let ctx = env::var("DOCKER_CONTEXT").ok().filter(|s| !s.is_empty());
        let host = env::var("DOCKER_HOST")
            .ok()
            .filter(|s| !s.is_empty() && ctx.is_none());
        let message =
            "Goverun requires a local Docker socket. Start Docker and select a local context.";
        let host = if let Some(h) = host {
            h
        } else {
            let mut cmd = client_command("docker").context(message)?;
            cmd.args(["context", "inspect"])
                .args(ctx)
                .args(["--format", "{{.Endpoints.docker.Host}}"]);
            String::from_utf8(
                capture(&mut cmd, None, 8192, Duration::from_secs(10)).context(message)?,
            )?
            .trim()
            .to_owned()
        };
        ensure!(eligible(&host, cfg!(windows)), "{message}");
        let docker = Self { host };
        #[cfg(windows)]
        {
            let message = "Start Docker Desktop and switch to Linux containers.";
            let bytes = docker
                .output(&["info", "--format", "{{.OSType}}"], None)
                .context(message)?;
            ensure!(
                String::from_utf8_lossy(&bytes).trim() == "linux",
                "{message}"
            );
        }
        Ok(docker)
    }
    pub fn command(&self) -> Result<Command> {
        let mut cmd = client_command("docker")?;
        cmd.env("DOCKER_HOST", &self.host);
        Ok(cmd)
    }
    pub fn output(&self, args: &[&str], input: Option<Vec<u8>>) -> Result<Vec<u8>> {
        capture(
            self.command()?.args(args),
            input,
            4194304,
            Duration::from_secs(20),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_desktop_linux_pipes_and_local_unix_sockets_are_allowed() {
        for name in [
            "docker_engine",
            "dockerDesktopLinuxEngine",
            "docker_engine_linux",
        ] {
            let pipe = format!("npipe:////./pipe/{name}");
            assert!(eligible(&pipe, true) && !eligible(&pipe, false));
        }
        for bad in [
            "npipe:////server/pipe/docker_engine",
            "npipe:////./pipe/custom",
            "npipe:////./pipe/dockerDesktopWindowsEngine",
            "npipe:////./pipe/docker_engine/other",
            "npipe:////./pipe/docker_engine\n",
            "ssh://remote",
            "tcp://127.0.0.1:2375",
            "unix:///tmp/docker.sock",
        ] {
            assert!(!eligible(bad, true));
        }
        assert!(eligible("unix:///tmp/docker.sock", false));
        assert!(!eligible("tcp://127.0.0.1:2375", false));
    }
}
