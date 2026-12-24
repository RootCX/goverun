//! Native release tooling, never included in the installed executable.
//! Run stage on the target OS. Assemble only matching, tested artifacts.
#[path = "../src/bundle.rs"]
mod bundle;
use anyhow::{Context, Result, bail, ensure};
use bundle::{CHARTS, IMAGES};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, File},
    io::{self, Write},
    path::Path,
    process::Command,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const PLATFORMS: [(&str, &str); 6] = [
    ("linux", "aarch64"),
    ("linux", "x86_64"),
    ("macos", "aarch64"),
    ("macos", "x86_64"),
    ("windows", "aarch64"),
    ("windows", "x86_64"),
];

fn asset(os: &str, arch: &str) -> String {
    let suffix = if os == "windows" { ".exe" } else { "" };
    format!("goverun-{os}-{arch}{suffix}")
}

fn charts() -> impl Iterator<Item = (String, &'static [u8])> {
    CHARTS
        .into_iter()
        .map(|(name, data)| (format!("{name}-{VERSION}.tgz"), data))
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn hash(path: &Path) -> Result<String> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "Not a regular asset: {}",
        path.display()
    );
    let mut sha = Sha256::new();
    let size = io::copy(&mut File::open(path)?, &mut sha)?;
    ensure!(size > 0, "Empty asset: {}", path.display());
    Ok(hex::encode(sha.finalize()))
}

fn receipt(name: &str, sha: &str) -> Value {
    let tgz: BTreeMap<_, _> = charts().map(|(name, data)| (name, digest(data))).collect();
    json!({"version":VERSION,"asset":name,"sha256":sha,"images":digest(IMAGES.as_bytes()),"charts":tgz})
}

fn write(dir: &Path, name: &str, data: impl AsRef<[u8]>) -> Result<()> {
    File::create_new(dir.join(name))?.write_all(data.as_ref())?;
    Ok(())
}

fn stage(binary: &Path, out: &Path) -> Result<()> {
    use env::consts::{ARCH, OS};
    ensure!(
        PLATFORMS.contains(&(OS, ARCH)),
        "Unsupported release target"
    );
    let name = asset(OS, ARCH);
    let sha = hash(binary)?;
    let tmp = tempfile::tempdir()?;
    let run = |args: &[&str]| -> Result<String> {
        let result = Command::new(binary.canonicalize()?)
            .env("GOVERUN_HOME", tmp.path().join("home"))
            .env_remove("GOVERUN_TOKEN")
            .env_remove("GOVERUN_SERVER")
            .env("PATH", "")
            .current_dir(tmp.path())
            .args(args)
            .output()?;
        ensure!(result.status.success(), "Candidate failed {args:?}");
        Ok(String::from_utf8(result.stdout)?)
    };
    ensure!(
        run(&["--version"])?.trim() == VERSION,
        "Unexpected candidate version"
    );
    run(&["resources", "bundle"])?;
    let resources = tmp.path().join("bundle");
    ensure!(
        fs::read(resources.join("images.json"))? == IMAGES.as_bytes(),
        "Unexpected image pins"
    );
    for (file, bytes) in charts() {
        ensure!(
            fs::read(resources.join(&file))? == bytes,
            "Unexpected chart {file}"
        );
    }
    fs::create_dir(out)?;
    fs::copy(binary, out.join(&name))?;
    ensure!(
        hash(&out.join(&name))? == sha,
        "Candidate changed during verification"
    );
    write(
        out,
        &format!("{name}.json"),
        serde_json::to_vec_pretty(&receipt(&name, &sha))?,
    )
}

fn installers(sums: &BTreeMap<String, String>) -> Result<[(&'static str, String); 2]> {
    let mut sh = include_str!("../../../scripts/install.sh.in")
        .replace("\r\n", "\n")
        .replace("@VERSION@", VERSION);
    let mut ps = include_str!("../../../scripts/install.ps1.in")
        .replace("\r\n", "\n")
        .replace("@VERSION@", VERSION);
    for (os, arch) in PLATFORMS {
        let marker = format!("@{os}_{arch}@").to_ascii_uppercase();
        let data = if os == "windows" { &mut ps } else { &mut sh };
        ensure!(
            data.matches(&marker).count() == 1,
            "Missing or repeated {marker}"
        );
        *data = data.replace(
            &marker,
            sums.get(&asset(os, arch)).context("Missing candidate")?,
        );
    }
    let marker = regex::Regex::new("@[A-Z_0-9]+@")?;
    ensure!(
        !marker.is_match(&ps) && !marker.is_match(&sh),
        "Unresolved installer variable"
    );
    Ok([("install.sh", sh), ("install.ps1", ps)])
}

fn sums_text(sums: &BTreeMap<String, String>) -> String {
    sums.iter()
        .map(|(name, sha)| format!("{sha}  {name}\n"))
        .collect()
}

fn candidates(dir: &Path, receipts: bool) -> Result<BTreeMap<String, String>> {
    let mut hashes = BTreeMap::new();
    let mut binaries = BTreeSet::new();
    for (os, arch) in PLATFORMS {
        let name = asset(os, arch);
        let sha = hash(&dir.join(&name)).with_context(|| format!("Reading {name}"))?;
        ensure!(
            binaries.insert(sha.clone()),
            "Duplicate platform binary for {name}"
        );
        if receipts {
            let path = dir.join(format!("{name}.json"));
            ensure!(
                path.symlink_metadata()?.is_file(),
                "Expected regular receipt for {name}"
            );
            let record: Value = serde_json::from_slice(&fs::read(path)?)?;
            ensure!(
                record == receipt(&name, &sha),
                "Candidate, chart or image mismatch for {name}"
            );
        }
        hashes.insert(name, sha);
    }
    Ok(hashes)
}

fn shared(sums: &BTreeMap<String, String>) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut files: BTreeMap<_, _> = charts()
        .map(|(name, bytes)| (name, bytes.to_owned()))
        .collect();
    files.insert("images.json".into(), IMAGES.as_bytes().to_owned());
    for (file, data) in installers(sums)? {
        files.insert(file.into(), data.into_bytes());
    }
    Ok(files)
}

fn assemble(input: &Path, out: &Path) -> Result<()> {
    let mut sums = candidates(input, true)?;
    let files = shared(&sums)?;
    fs::create_dir(out).context("Use a new distribution directory")?;
    for (name, sha) in &sums {
        fs::copy(input.join(name), out.join(name))?;
        ensure!(
            hash(&out.join(name))? == *sha,
            "Changed while assembling {name}"
        );
    }
    for (name, bytes) in files {
        write(out, &name, &bytes)?;
        sums.insert(name, digest(&bytes));
    }
    write(out, "SHA256SUMS", sums_text(&sums))?;
    verify(out)
}

fn verify(dir: &Path) -> Result<()> {
    let mut sums = candidates(dir, false)?;
    for (name, bytes) in shared(&sums)? {
        let sha = hash(&dir.join(&name))?;
        ensure!(sha == digest(&bytes), "Unexpected release asset {name}");
        sums.insert(name, sha);
    }
    let manifest = dir.join("SHA256SUMS");
    ensure!(
        manifest.symlink_metadata()?.is_file() && fs::read_to_string(manifest)? == sums_text(&sums),
        "Incomplete or incorrect SHA256SUMS"
    );
    ensure!(
        fs::read_dir(dir)?.count() == sums.len() + 1,
        "Unexpected files in release"
    );
    Ok(())
}

fn main() -> Result<()> {
    ensure!(
        IMAGES.trim() != "null",
        "Build with GOVERUN_RELEASE_IMAGES pointing to the release manifest"
    );
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [op, binary, out] if op == "stage" => stage(Path::new(binary), Path::new(out)),
        [op, input, out] if op == "assemble" => assemble(Path::new(input), Path::new(out)),
        [op, dir] if op == "verify" => verify(Path::new(dir)),
        _ => bail!("Use stage BINARY NEW_DIR, assemble CANDIDATES NEW_DIR, or verify DIST"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixtures(dir: &Path) -> Result<()> {
        for (os, arch) in PLATFORMS {
            let name = asset(os, arch);
            let sha = digest(name.as_bytes());
            write(dir, &name, &name)?;
            write(
                dir,
                &format!("{name}.json"),
                serde_json::to_vec(&receipt(&name, &sha))?,
            )?;
        }
        Ok(())
    }

    #[test]
    fn exact_release_only() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let out = root.join("bundle");
        fixtures(root)?;
        write(root, "developer-notes", b"ignored")?;
        assemble(root, &out)?;
        assert_eq!(fs::read_dir(&out)?.count(), 13);
        assert!(assemble(root, &out).is_err());
        let hashfile = out.join("SHA256SUMS");
        let text = fs::read_to_string(&hashfile)?;
        assert_eq!(text.lines().count(), 12);
        fs::write(
            &hashfile,
            text.lines().skip(1).collect::<Vec<_>>().join("\n"),
        )?;
        assert!(verify(&out).is_err());
        fs::write(&hashfile, text)?;
        for entry in fs::read_dir(&out)? {
            let file = entry?.path();
            let original = fs::read(&file)?;
            fs::write(&file, b"changed")?;
            assert!(
                verify(&out).is_err(),
                "Accepted a modified {}",
                file.display()
            );
            fs::write(file, original)?;
        }
        verify(&out)?;
        write(&out, "extra", b"unsafe")?;
        assert!(verify(&out).is_err());
        Ok(())
    }

    #[test]
    fn mixed_candidates_fail_before_output() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fixtures(root)?;
        let out = root.join("bundle");
        let path = root.join("goverun-linux-aarch64.json");
        let record: Value = serde_json::from_slice(&fs::read(&path)?)?;
        for key in ["asset", "version", "charts", "images", "sha256"] {
            let mut wrong = record.clone();
            wrong[key] = json!("different run");
            fs::write(&path, wrong.to_string())?;
            assert!(assemble(root, &out).is_err() && !out.exists());
        }
        fs::write(path, record.to_string())?;
        fs::copy(
            root.join("goverun-macos-aarch64"),
            root.join("goverun-linux-aarch64"),
        )?;
        assert!(assemble(root, &out).is_err() && !out.exists());
        fs::remove_file(root.join("goverun-macos-aarch64"))?;
        assert!(assemble(root, &out).is_err() && !out.exists());
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn offline_installer_tests_use_identical_bytes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fixtures(root)?;
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/render-installers.sh");
        ensure!(
            Command::new("sh")
                .arg(source)
                .arg(VERSION)
                .arg(root)
                .status()?
                .success(),
            "Render failed"
        );
        for (name, data) in installers(&candidates(root, true)?)? {
            assert_eq!(fs::read(root.join(name))?, data.as_bytes());
        }
        Ok(())
    }
}
