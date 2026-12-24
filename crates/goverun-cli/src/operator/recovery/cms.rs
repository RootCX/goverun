//! Stream the export to OpenSSL and publish only after both programs succeed.
//! No cleartext audit file and no unbounded copy of the query result in RAM.
use crate::platform::client_command;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Seek, Write},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(super) struct Receipt {
    pub sha256: String,
    pub bytes: u64,
}

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn wait(processes: &mut [Running], deadline: Instant) -> Result<()> {
    loop {
        let mut ready = true;
        for child in processes.iter_mut() {
            match child.0.try_wait()? {
                Some(status) => ensure!(
                    status.success(),
                    "Archive command failed. No export was published."
                ),
                None => ready = false,
            }
        }
        if ready {
            return Ok(());
        }
        ensure!(Instant::now() < deadline, "Archive command timed out.");
        thread::sleep(Duration::from_millis(25));
    }
}

pub(super) fn digest(file: &mut File) -> Result<Receipt> {
    file.rewind()?;
    let mut hash = Sha256::new();
    let bytes = io::copy(file, &mut hash)?;
    Ok(Receipt {
        sha256: format!("{:x}", hash.finalize()),
        bytes,
    })
}

pub(super) fn encrypt(
    path: &Path,
    cert: &Path,
    mut source: Command,
    input: Option<Vec<u8>>,
) -> Result<Receipt> {
    let dest = std::path::absolute(path)?;
    ensure!(!dest.try_exists()?, "The export already exists.");
    ensure!(cert.is_file(), "Choose a recipient certificate.");
    let mut file =
        tempfile::NamedTempFile::new_in(dest.parent().context("Choose an output file.")?)?;
    let mut encrypt = client_command("openssl")?;
    encrypt
        .args([
            "cms",
            "-encrypt",
            "-binary",
            "-stream",
            "-outform",
            "DER",
            "-aes-256-gcm",
        ])
        .arg(std::path::absolute(cert)?)
        .stdout(file.as_file().try_clone()?)
        .stderr(Stdio::null());
    let mut producer = Running(
        source
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let mut pipe = producer.0.stdin.take();
    let output = producer
        .0
        .stdout
        .take()
        .context("Missing archive stream.")?;
    let consumer = Running(encrypt.stdin(output).spawn()?);
    // Drop the parent's duplicate pipe ends before waiting for a failed writer.
    drop(encrypt);
    drop(source);
    if let Some(bytes) = input {
        pipe.take()
            .context("Missing query pipe.")?
            .write_all(&bytes)?;
    }
    wait(
        &mut [producer, consumer],
        Instant::now() + Duration::from_secs(6 * 3600),
    )?;
    file.as_file().sync_all()?;
    let receipt = digest(file.as_file_mut())?;
    ensure!(receipt.bytes > 0, "Empty encrypted archive.");
    file.persist_noclobber(dest)?;
    Ok(receipt)
}
