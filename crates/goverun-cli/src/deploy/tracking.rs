//! A receipt tracks a single submission, scoped to one checkout and target.
//! Neither source, credentials nor database policy belong in these files.
use crate::{
    api::{hash, uuid},
    platform::private,
    project::{Target, delivery_path},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const INVALID: &str = "Invalid deployment record. Check the original request with your platform team before retrying.";
const PRIVATE: &str = "Keep deployment records private. Check your Goverun home directory.";
const CHANGED: &str = "Deployment tracking changed in another terminal. Check goverun deploy.";

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Receipt {
    pub request_id: String,
    pub commit: String,
    #[serde(default)]
    pub review: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deployment_id: Option<String>,
}

impl Receipt {
    fn validate(&self) -> Result<()> {
        let fingerprint = match (&self.build_id, &self.hash) {
            (Some(id), Some(digest)) => uuid(id) && hash(digest),
            (None, None) => true,
            _ => false,
        };
        ensure!(
            uuid(&self.request_id)
                && matches!(self.commit.len(), 40 | 64)
                && self
                    .commit
                    .bytes()
                    .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
                && fingerprint
                && self.deployment_id.as_deref().is_none_or(uuid),
            "{INVALID}"
        );
        Ok(())
    }
}

fn regular(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(meta.is_file() && private(&meta), "{PRIVATE}");
            #[cfg(windows)]
            crate::windows::verify_windows(path, true)?;
            ensure!(meta.len() <= 4096, "{INVALID}");
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn load(file: &Path) -> Result<Option<Receipt>> {
    if !regular(file)? {
        return Ok(None);
    }
    let receipt: Receipt = serde_json::from_slice(&fs::read(file)?).context(INVALID)?;
    receipt.validate()?;
    Ok(Some(receipt))
}

pub(super) struct Tracking {
    file: PathBuf,
    pub saved: Option<Receipt>,
    lock: Option<File>,
}

impl Tracking {
    pub fn open(target: &Target) -> Result<Self> {
        let file = delivery_path(target)?;
        let saved = load(&file)?;
        let mut tracking = Self {
            file,
            saved,
            lock: None,
        };
        if tracking.saved.is_some() {
            tracking.lock()?
        }
        Ok(tracking)
    }

    fn lock(&mut self) -> Result<()> {
        // A separate lock survives atomic replacement of the receipt. Keep
        // it in the private project directory, never in the Git checkout.
        let path = self.file.with_extension("request.lock");
        regular(&path)?;
        let mut options = File::options();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)?;
        lock.try_lock().context(CHANGED)?;
        ensure!(load(&self.file)? == self.saved, "{CHANGED}");
        self.lock = Some(lock);
        Ok(())
    }

    pub fn begin(&mut self, target: &Target, commit: String, review: bool) -> Result<()> {
        ensure!(self.saved.is_none(), "{CHANGED}");
        self.lock()?;
        ensure!(
            delivery_path(target)? == self.file,
            "The deployment target changed. Check goverun link before sending."
        );
        self.save(Receipt {
            request_id: Uuid::new_v4().to_string(),
            commit,
            review,
            build_id: None,
            hash: None,
            deployment_id: None,
        })
    }

    fn save(&mut self, receipt: Receipt) -> Result<()> {
        receipt.validate()?;
        let mut tmp = tempfile::NamedTempFile::new_in(self.file.parent().context(PRIVATE)?)?;
        tmp.write_all(&serde_json::to_vec(&receipt)?)?;
        tmp.as_file().sync_all()?;
        ensure!(load(&self.file)? == self.saved, "{CHANGED}");
        if self.saved.is_none() {
            tmp.persist_noclobber(&self.file)?;
        } else {
            tmp.persist(&self.file)?;
        }
        self.saved = Some(receipt);
        Ok(())
    }

    pub fn build(&mut self, id: &str, digest: &str) -> Result<()> {
        let mut next = self.saved.clone().context(CHANGED)?;
        next.build_id = Some(id.into());
        next.hash = Some(digest.into());
        self.save(next)
    }

    pub fn deployment(&mut self, id: &str) -> Result<()> {
        let mut next = self.saved.clone().context(CHANGED)?;
        next.deployment_id = Some(id.into());
        self.save(next)
    }

    pub fn clear(&mut self) -> Result<()> {
        ensure!(
            self.saved.is_some() && load(&self.file)? == self.saved,
            "{CHANGED}"
        );
        fs::remove_file(&self.file)?;
        self.saved = None;
        Ok(())
    }
}
