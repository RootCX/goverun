//! Canonicalize both legacy PAX and current gzip/tar archives before the
//! first volume write. Extract only a new archive made from checked names,
//! data and modes. No owner, extended headers or device metadata is copied.
use anyhow::{Context, Result, bail, ensure};
use flate2::read::GzDecoder;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek},
    path::{Component, Path, PathBuf},
};
use tar::{Archive, Builder, EntryType, Header};

const INVALID: &str = "Unsupported entry in volume archive.";

fn local(p: &Path) -> Result<PathBuf> {
    let mut name = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => (),
            Component::Normal(part) => name.push(part),
            _ => bail!(INVALID),
        }
    }
    ensure!(!name.starts_with("lost+found"), "{INVALID}");
    Ok(name)
}

// Links must resolve inside the new volume. Other members cannot use a link
// as a parent. Hard links must name a previously validated regular file.
fn check_link(
    dest: &Path,
    target: &Path,
    kind: EntryType,
    seen: &BTreeMap<PathBuf, EntryType>,
) -> Result<()> {
    ensure!(!target.as_os_str().is_empty(), "{INVALID}");
    if kind.is_hard_link() {
        ensure!(
            seen.get(&local(target)?).is_some_and(EntryType::is_file),
            "{INVALID}"
        );
        return Ok(());
    }
    let mut resolved = dest.parent().context(INVALID)?.to_path_buf();
    for c in target.components() {
        match c {
            Component::CurDir => (),
            Component::Normal(part) => resolved.push(part),
            Component::ParentDir => ensure!(resolved.pop(), "{INVALID}"),
            _ => bail!(INVALID),
        }
    }
    ensure!(!resolved.starts_with("lost+found"), "{INVALID}");
    Ok(())
}

pub(super) fn validated(input: File) -> Result<File> {
    let mut seen = BTreeMap::new();
    let mut archive = Archive::new(GzDecoder::new(input));
    let mut writer = Builder::new(tempfile::tempfile()?);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = local(&entry.path()?)?;
        let kind = entry.header().entry_type();
        if path.as_os_str().is_empty() && kind.is_dir() {
            continue;
        }
        ensure!(
            !path.as_os_str().is_empty()
                && (kind.is_file() || kind.is_dir() || kind.is_symlink() || kind.is_hard_link()),
            "{INVALID}"
        );
        for parent in path.ancestors().skip(1) {
            let item = seen
                .entry(parent.to_path_buf())
                .or_insert(EntryType::Directory);
            ensure!(item.is_dir(), "{INVALID}");
        }
        let prior = seen.insert(path.clone(), kind);
        ensure!(
            prior.is_none() || (kind.is_dir() && prior.is_some_and(|k| k.is_dir())),
            "{INVALID}"
        );
        ensure!(kind.is_file() || entry.size() == 0, "{INVALID}");
        let mut header = Header::new_gnu();
        header.set_entry_type(kind);
        header.set_mode(entry.header().mode()? & 0o777);
        header.set_size(entry.size());
        header.set_mtime(entry.header().mtime()?);
        if kind.is_symlink() || kind.is_hard_link() {
            let target = entry.link_name()?.context(INVALID)?;
            check_link(&path, &target, kind, &seen)?;
            writer.append_link(&mut header, &path, &target)?;
        } else {
            writer.append_data(&mut header, &path, &mut entry)?;
        }
    }
    // Consume the remainder to verify the compressed stream's checksum.
    let mut decoder = archive.into_inner();
    let mut block = [0u8; 8192];
    loop {
        let n = decoder.read(&mut block)?;
        if n == 0 {
            break;
        }
        ensure!(block[..n].iter().all(|v| *v == 0), "{INVALID}");
    }
    let mut result = writer.into_inner()?;
    result.rewind()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};

    #[test]
    fn archived_names_and_links_stay_in_volume() {
        for name in ["../path", "/path", "a/../../path", "./lost+found/x"] {
            assert!(local(Path::new(name)).is_err());
        }
        let seen = BTreeMap::from([(PathBuf::from("file"), EntryType::Regular)]);
        for (target, kind, ok) in [
            ("../file", EntryType::Symlink, true),
            ("../../file", EntryType::Symlink, false),
            ("file", EntryType::Link, true),
            ("missing", EntryType::Link, false),
        ] {
            assert_eq!(
                check_link(Path::new("sub/link"), Path::new(target), kind, &seen).is_ok(),
                ok
            );
        }
    }

    #[test]
    fn canonical_archive_strips_privileged_bits_and_preserves_bytes() -> Result<()> {
        let mut out = Builder::new(GzEncoder::new(tempfile::tempfile()?, Compression::fast()));
        let mut header = Header::new_gnu();
        header.set_mode(0o4600);
        header.set_mtime(1);
        header.set_size(4);
        out.append_data(&mut header, "./pgdata/a", &b"data"[..])?;
        let mut file = out.into_inner()?.finish()?;
        file.rewind()?;
        let mut copy = Archive::new(validated(file)?);
        let mut entries = copy.entries()?;
        let mut entry = entries.next().unwrap()?;
        assert_eq!(entry.path()?.as_ref(), Path::new("pgdata/a"));
        assert_eq!(entry.header().mode()?, 0o600);
        let mut data = String::new();
        entry.read_to_string(&mut data)?;
        assert_eq!(data, "data");
        Ok(())
    }
}
