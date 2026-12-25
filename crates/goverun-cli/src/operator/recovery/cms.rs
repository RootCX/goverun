//! Stream the export to OpenSSL and publish only after both programs succeed.
//! No cleartext audit file and no unbounded copy of the query result in RAM.
use crate::platform::{capture, client_command, sha256};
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

fn encoder(cert: &Path) -> Result<Command> {
    ensure!(cert.is_file(), "Choose a recipient certificate.");
    let mut cmd = client_command("openssl")?;
    cmd.args([
        "cms",
        "-encrypt",
        "-binary",
        "-stream",
        "-outform",
        "DER",
        "-aes-256-gcm",
    ])
    .arg(std::path::absolute(cert)?);
    Ok(cmd)
}

fn encode(data: Vec<u8>, cert: &Path) -> Result<Vec<u8>> {
    let encrypted = capture(
        &mut encoder(cert)?,
        Some(data),
        64 * 1024 * 1024,
        Duration::from_secs(60),
    )
    .context("Check the recipient certificate and OpenSSL CMS support.")?;
    ensure!(!encrypted.is_empty(), "Missing encrypted manifest.");
    Ok(encrypted)
}

pub(super) fn preflight(cert: &Path) -> Result<()> {
    // Refuse an unusable certificate before pausing service.
    encode(b"{}".to_vec(), cert)?;
    Ok(())
}

pub(super) fn manifest(dir: &Path, cert: &Path, data: &serde_json::Value) -> Result<Receipt> {
    let bytes = encode(serde_json::to_vec(data)?, cert)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(dir.join("manifest.cms"))?;
    Ok(Receipt {
        bytes: bytes.len() as u64,
        sha256: sha256(&bytes),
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
    let mut file =
        tempfile::NamedTempFile::new_in(dest.parent().context("Choose an output file.")?)?;
    let mut encrypt = encoder(cert)?;
    encrypt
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

// Open the archive once for both the digest and the decrypt operation.
// OpenSSL may write plaintext *before* it authenticates the last block.
// Hold it in a private anonymous file until the final exit code is known.
pub(super) fn decrypt(
    path: &Path,
    cert: &Path,
    key: &Path,
    expected: Option<&str>,
) -> Result<File> {
    let mut source = File::open(path)?;
    ensure!(
        source.metadata()?.is_file(),
        "Expected a regular encrypted archive."
    );
    if let Some(expected) = expected {
        ensure!(
            crate::api::hash(expected) && digest(&mut source)?.sha256 == expected,
            "Archive digest mismatch."
        );
        source.rewind()?;
    }
    let mut clear = tempfile::tempfile()?;
    let mut cmd = client_command("openssl")?;
    cmd.args(["cms", "-decrypt", "-binary", "-inform", "DER", "-recip"])
        .arg(std::path::absolute(cert)?)
        .arg("-inkey")
        .arg(std::path::absolute(key)?)
        .stdin(source)
        .stdout(clear.try_clone()?)
        .stderr(Stdio::null());
    let child = Running(cmd.spawn()?);
    drop(cmd);
    wait(&mut [child], Instant::now() + Duration::from_secs(6 * 3600))
        .context("Cannot authenticate the encrypted archive.")?;
    clear.rewind()?;
    Ok(clear)
}

pub(super) fn restore(mut cmd: Command, input: File) -> Result<()> {
    let child = Running(
        cmd.stdin(input)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
    );
    drop(cmd);
    wait(&mut [child], Instant::now() + Duration::from_secs(6 * 3600))
        .context("Restore failed. Inspect the recovery namespace before retrying.")?;
    Ok(())
}
