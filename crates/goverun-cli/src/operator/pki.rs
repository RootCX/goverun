//! The namespace marker also serializes CA, installation key and certificate
//! updates. Existing Python-era marker, key and certificate formats are retained.
use crate::platform::{capture, client_command, private, private_dir, random, sha256};
use anyhow::{Context, Result, bail, ensure};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const EC_KEY: [&str; 6] = [
    "-newkey",
    "ec",
    "-pkeyopt",
    "ec_paramgen_curve:P-256",
    "-pkeyopt",
    "ec_param_enc:named_curve",
];
const DIRECTORY: &str = "The PKI directory must be private and owned by this user.";
const KEY: &str = "Protect the installation key in the private PKI directory.";

fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(
                !meta.is_symlink(),
                "Refusing to follow a link in the PKI directory."
            );
            Ok(true)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn protected(path: &Path, file: bool) -> Result<()> {
    let meta = path.symlink_metadata()?;
    ensure!(
        private(&meta) && if file { meta.is_file() } else { meta.is_dir() },
        "{DIRECTORY}"
    );
    #[cfg(windows)]
    crate::windows::verify_windows(path, file)?;
    Ok(())
}

fn create(file: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(file.parent().context(DIRECTORY)?)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(file)?;
    Ok(())
}

fn staging(dir: &Path, prefix: &str) -> Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    Ok(builder.prefix(prefix).tempdir_in(dir)?)
}

fn openssl(dir: &Path, args: &[&str]) -> Result<()> {
    let mut cmd = client_command("openssl")?;
    cmd.current_dir(dir).args(args);
    capture(&mut cmd, None, 256 * 1024, Duration::from_secs(30))
        .context("OpenSSL failed. Check your installation and the tenant PKI.")?;
    Ok(())
}

pub(super) fn token() -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(random::<32>()?))
}

pub(super) struct Pki {
    root: PathBuf,
    lock: File,
}

impl Drop for Pki {
    fn drop(&mut self) {
        // A concurrent fork may briefly retain a duplicate descriptor before
        // exec. Release explicitly so reopening is safe as soon as we return.
        let _ = self.lock.unlock();
    }
}

impl Pki {
    pub fn open(root: &Path, uid: &str) -> Result<Self> {
        ensure!(!uid.is_empty(), "Missing Kubernetes namespace UID.");
        #[cfg(windows)]
        crate::windows::verify_windows(root, false)?;
        private_dir(root)?;
        protected(root, false).context(DIRECTORY)?;
        let marker = root.join("namespace");
        if !exists(&marker)? {
            ensure!(
                fs::read_dir(root)?.next().is_none(),
                "Use a fresh directory for this namespace."
            );
            create(&marker, uid.as_bytes())?;
        }
        protected(&marker, true)?;
        let mut lock = File::options().read(true).write(true).open(&marker)?;
        lock.try_lock()
            .context("Another operation is using this tenant PKI.")?;
        let mut marker_uid = String::new();
        lock.read_to_string(&mut marker_uid)?;
        ensure!(marker_uid == uid, "PKI belongs to a different namespace.");
        Ok(Self {
            root: dunce::canonicalize(root)?,
            lock,
        })
    }

    pub fn enrollment(&self) -> Result<(PathBuf, String)> {
        let file = self.root.join("installation-key");
        if !exists(&file).context(KEY)? {
            create(&file, format!("{}\n", token()?).as_bytes())?;
        }
        protected(&file, true).context(KEY)?;
        let text = fs::read_to_string(&file)?;
        let key = text.trim();
        ensure!(
            key.len() == 43
                && key
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'),
            "Invalid installation key."
        );
        Ok((file, sha256(key)))
    }

    pub fn authority(&self, namespace: &str, direct: bool, existing: bool) -> Result<Authority> {
        let name = if direct { "api" } else { "workloads" };
        let dir = self.root.join(name);
        if !exists(&dir)? {
            if existing {
                bail!(
                    "Restore the original {name} CA for this tenant. Refusing to replace unmanaged credentials."
                )
            }
            let stage = staging(&self.root, "authority-")?;
            let mut args = vec!["req", "-x509", "-sha256"];
            args.extend(EC_KEY);
            let subject = format!("/CN={namespace}-{name}");
            args.extend([
                "-nodes",
                "-days",
                "3650",
                "-subj",
                &subject,
                "-addext",
                "basicConstraints=critical,CA:TRUE,pathlen:0",
                "-addext",
                "keyUsage=critical,keyCertSign,cRLSign",
                "-keyout",
                "ca.key",
                "-out",
                "ca.crt",
            ]);
            openssl(stage.path(), &args)?;
            protected(&stage.path().join("ca.key"), true).context("Missing or insecure CA key.")?;
            fs::rename(stage.path(), &dir)?;
        }
        // Older versions created these directories with mode 0700.
        protected(&dir, false).context(DIRECTORY)?;
        protected(&dir.join("ca.key"), true).context("Missing or insecure CA key.")?;
        let cert = dir.join("ca.crt");
        ensure!(
            cert.symlink_metadata()?.is_file(),
            "Missing CA certificate."
        );
        openssl(
            &dir,
            &[
                "x509",
                "-checkend",
                &(91 * 86400).to_string(),
                "-noout",
                "-in",
                "ca.crt",
            ],
        )
        .context("Check the tenant CA and its expiry before issuing certificates.")?;
        Ok(Authority {
            dir,
            cert: STANDARD.encode(fs::read(cert)?),
        })
    }
}

pub(super) struct Authority {
    dir: PathBuf,
    pub cert: String,
}

impl Authority {
    pub fn issue(&self, cn: &str, dns: &str, usage: &str, pkcs12: bool) -> Result<Value> {
        let tmp = staging(&self.dir, "issue-")?;
        let dir = tmp.path();
        let mut args = vec!["req", "-new", "-sha256"];
        args.extend(EC_KEY);
        let subject = format!("/CN={cn}");
        args.extend(["-nodes", "-subj", &subject, "-keyout", "key", "-out", "csr"]);
        openssl(dir, &args)?;
        fs::write(
            dir.join("ext"),
            format!(
                "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage={usage}\nsubjectAltName=DNS:{dns}\n"
            ),
        )?;
        let serial = format!("0x{}", hex::encode(random::<16>()?));
        openssl(
            dir,
            &[
                "x509",
                "-req",
                "-sha256",
                "-in",
                "csr",
                "-CA",
                "../ca.crt",
                "-CAkey",
                "../ca.key",
                "-set_serial",
                &serial,
                "-days",
                "90",
                "-extfile",
                "ext",
                "-out",
                "crt",
            ],
        )?;
        let mut data = json!({"ca.crt":self.cert});
        if pkcs12 {
            openssl(
                dir,
                &[
                    "pkcs12",
                    "-export",
                    "-in",
                    "crt",
                    "-inkey",
                    "key",
                    "-certpbe",
                    "AES-256-CBC",
                    "-keypbe",
                    "AES-256-CBC",
                    "-macalg",
                    "SHA256",
                    "-passout",
                    "pass:",
                    "-out",
                    "p12",
                ],
            )?;
            data["client.p12"] = STANDARD.encode(fs::read(dir.join("p12"))?).into();
        } else {
            data["tls.crt"] = STANDARD.encode(fs::read(dir.join("crt"))?).into();
            data["tls.key"] = STANDARD.encode(fs::read(dir.join("key"))?).into();
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tenant_lock_and_identity_survive_reopening() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("tenant");
        let pki = Pki::open(&root, "first")?;
        let key = pki.enrollment()?;
        let conflict = Pki::open(&root, "first").err().unwrap();
        assert!(conflict.to_string().contains("Another operation"));
        drop(pki);
        let mismatch = Pki::open(&root, "second").err().unwrap();
        assert!(mismatch.to_string().contains("different namespace"));
        assert_eq!(Pki::open(&root, "first")?.enrollment()?, key);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn linked_enrollment_is_rejected() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("tenant");
        let pki = Pki::open(&root, "first")?;
        let other = temp.path().join("foreign");
        std::os::unix::fs::symlink(&other, root.join("installation-key"))?;
        assert!(pki.enrollment().is_err());
        assert!(!other.exists());
        Ok(())
    }
}
