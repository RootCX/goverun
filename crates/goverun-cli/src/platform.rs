use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn sha256(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes.as_ref()))
}

pub fn profile() -> Result<PathBuf> {
    let path = match env::var_os("GOVERUN_HOME").filter(|p| !p.is_empty()) {
        Some(dir) => std::path::absolute(dir)?,
        None => dirs::home_dir()
            .context("Set GOVERUN_HOME to a private folder.")?
            .join(".goverun"),
    };
    #[cfg(windows)]
    crate::windows::verify_windows(&path, false)?;
    Ok(path)
}

pub fn private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(path)?;
    Ok(())
}

pub fn private(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.mode() & 0o077 == 0 && meta.uid() == rustix::process::getuid().as_raw()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 == 0
    }
}

pub fn atomic_write(path: &Path, data: impl AsRef<[u8]>) -> Result<()> {
    let mut tmp =
        tempfile::NamedTempFile::new_in(path.parent().context("Missing parent directory.")?)?;
    tmp.write_all(data.as_ref())?;
    tmp.persist(path)?;
    Ok(())
}

// Compare full components. The same Windows directory can have differently
// cased spellings in a profile, a Git checkout and a Docker label.
pub fn within(root: &Path, path: &Path) -> bool {
    #[cfg(not(windows))]
    {
        path.starts_with(root)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
        let mut path = path.components();
        root.components().all(|base| {
            let Some(candidate) = path.next() else {
                return false;
            };
            let a: Vec<_> = base.as_os_str().encode_wide().collect();
            let b: Vec<_> = candidate.as_os_str().encode_wide().collect();
            // SAFETY: Both slices remain live for the call. Win32 path
            // components are shorter than i32::MAX UTF-16 code units.
            let order = unsafe {
                CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1)
            };
            // If Windows cannot compare the components, assume overlap.
            order == CSTR_EQUAL || order == 0
        })
    }
}

pub fn executable(name: &str) -> Result<PathBuf> {
    #[cfg(not(windows))]
    return Ok(name.into());
    #[cfg(windows)]
    {
        let cwd = dunce::canonicalize(".")?;
        for dir in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
            if !dir.is_absolute() {
                continue;
            }
            let path = dir.join(format!("{name}.exe"));
            if path.is_file() && !within(&cwd, &dunce::canonicalize(&path)?) {
                return Ok(path);
            }
        }
        anyhow::bail!("Install {name} outside the app directory and add it to PATH.")
    }
}

pub fn client_command(name: &str) -> Result<Command> {
    let mut cmd = Command::new(executable(name)?);
    cmd.env_clear();
    for key in [
        "PATH",
        "HOME",
        "DOCKER_CONFIG",
        #[cfg(windows)]
        "SystemRoot",
        #[cfg(windows)]
        "USERPROFILE",
        #[cfg(windows)]
        "APPDATA",
        #[cfg(windows)]
        "LOCALAPPDATA",
        #[cfg(windows)]
        "ProgramFiles",
        #[cfg(windows)]
        "ProgramData",
        #[cfg(windows)]
        "TEMP",
        #[cfg(windows)]
        "TMP",
        #[cfg(windows)]
        "PATHEXT",
    ] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    #[cfg(windows)]
    cmd.env("NoDefaultCurrentDirectoryInExePath", "1");
    Ok(cmd)
}

// Drain output concurrently with stdin. An oversized or stuck helper must not
// leave an inspection, build or credentials pipe open indefinitely.
pub fn capture(
    cmd: &mut Command,
    input: Option<Vec<u8>>,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<u8>> {
    capture_output(cmd.stderr(Stdio::null()), input, limit, timeout)
}

pub fn capture_output(
    cmd: &mut Command,
    input: Option<Vec<u8>>,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .spawn()?;
    let writer = input.map(|bytes| {
        let mut stdin = child.stdin.take().unwrap();
        thread::spawn(move || stdin.write_all(&bytes))
    });
    let stdout = child.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let deadline = Instant::now() + timeout;
    loop {
        if reader.is_finished()
            && writer.as_ref().is_none_or(|t| t.is_finished())
            && let Some(status) = child.try_wait()?
        {
            ensure!(status.success(), "Command failed ({status}).");
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("Command timed out.");
        }
        thread::sleep(Duration::from_millis(5));
    }
    if let Some(writer) = writer {
        writer.join().ok().context("Input failed.")??;
    }
    let bytes = reader.join().ok().context("Output failed.")??;
    ensure!(bytes.len() <= limit, "Command output too large.");
    Ok(bytes)
}

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("Cannot obtain secure randomness."))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn containment_compares_entire_path_components() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("Léa shop");
        assert!(within(&base, &base));
        assert!(within(&base, &base.join("private")));
        assert!(!within(&base, &temp.path().join("Léa shop2")));
        assert!(!within(&base, temp.path()));
        #[cfg(windows)]
        assert!(within(&temp.path().join("LÉA SHOP"), &base.join("private")));
    }
}
