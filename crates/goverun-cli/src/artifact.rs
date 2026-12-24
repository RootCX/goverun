use crate::platform::{capture, client_command, sha256};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde::Serialize;
use std::{path::Path, time::Duration};

const LIMIT: usize = 16 * 1024 * 1024;

struct Checkout<'a>(&'a Path);

impl Checkout<'_> {
    fn run(&self, command: &str, args: &[&str], input: Option<Vec<u8>>) -> Result<Vec<u8>> {
        let mut cmd = client_command(command)?;
        cmd.current_dir(self.0)
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1");
        capture(&mut cmd, input, LIMIT, Duration::from_secs(30))
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        let mut options = vec!["-c", "core.fsmonitor=false"];
        options.extend(args);
        let output = self
            .run("git", &options, None)
            .context("Deploy from a Git checkout with a commit.")?;
        Ok(String::from_utf8(output)?.trim().to_owned())
    }

    fn head(&self) -> Result<String> {
        self.git(&["rev-parse", "--verify", "HEAD"])
    }

    // Only read immutable regular blobs from the selected commit. Using an
    // archive or the filesystem here changes the approval hash and file set.
    fn source(&self, commit: &str) -> Result<(Vec<u8>, Vec<String>)> {
        let tree = self
            .run(
                "git",
                &["ls-tree", "-r", "-z", "-l", commit, "--", "."],
                None,
            )
            .context("Cannot read the project tree.")?;
        let tree =
            std::str::from_utf8(&tree).context("Use UTF-8 filenames in the build context.")?;
        let line =
            Regex::new(r"^(100644|100755) blob ([a-f0-9]{40,64}) +([0-9]+)\t([^\x00-\x1f\\]+)$")?;
        let sensitive = Regex::new(
            r"(?i)^(?:\.{0,2}|\.git|\.goverun|\.ssh|\.aws|\.docker|\.npmrc|\.netrc|\.pypirc|\.env(?:\..*)?|id_rsa|id_ed25519|.*\.(?:pem|key|p12|pfx))$",
        )?;
        let example = Regex::new(r"(?i)^\.env\.(example|sample|template)$")?;
        let mut entries = Vec::new();
        let mut query = Vec::new();
        let mut size = 0;
        for record in tree.split_terminator('\0') {
            ensure!(
                entries.len() < 4096,
                "Use at most 4096 files in the build context."
            );
            let captures=line.captures(record).context("Goverun builds accept regular files only. Remove symlinks, submodules and invalid paths.")?;
            let (_, [mode, oid, bytes, name]) = captures.extract();
            ensure!(
                !name
                    .split('/')
                    .any(|p| sensitive.is_match(p) && !example.is_match(p)),
                "Refusing to upload a sensitive tracked path. Remove secrets from Git before deploying."
            );
            let bytes = bytes.parse::<usize>()?;
            ensure!(
                bytes <= LIMIT * 3 / 4 - size,
                "Use a smaller build context (16 MiB encoded)."
            );
            size += bytes;
            entries.push((mode == "100755", oid, bytes, name));
            query.extend_from_slice(oid.as_bytes());
            query.push(b'\n');
        }
        ensure!(
            entries.iter().any(|e| e.3 == "Dockerfile"),
            "Commit a Dockerfile at the root of your app."
        );
        let blobs = self
            .run("git", &["cat-file", "--batch"], Some(query))
            .context("Cannot read the committed files.")?;
        let mut remaining = blobs.as_slice();
        let key = regex::bytes::Regex::new(r"(?-u)-----BEGIN [^\n-]*PRIVATE KEY-----")?;
        let mut files = Vec::new();
        for (executable, oid, bytes, name) in entries {
            remaining = remaining
                .strip_prefix(format!("{oid} blob {bytes}\n").as_bytes())
                .context("Invalid Git object.")?;
            let (data, tail) = remaining
                .split_at_checked(bytes)
                .context("Invalid Git object.")?;
            ensure!(
                !key.is_match(data),
                "Unreadable file or private key in the build context."
            );
            remaining = tail.strip_prefix(b"\n").context("Invalid Git object.")?;
            files.push((name, executable, STANDARD.encode(data)));
        }
        #[derive(Serialize)]
        struct Source<'a> {
            commit: &'a str,
            files: Vec<(&'a str, bool, String)>,
        }
        let names = files.iter().map(|(name, _, _)| name.to_string()).collect();
        let body = serde_json::to_vec(&Source { commit, files })?;
        ensure!(
            body.len() <= LIMIT,
            "Use a smaller build context (16 MiB encoded)."
        );
        Ok((body, names))
    }
}

pub enum Artifact {
    Source(Vec<u8>),
    Image(String),
}

pub fn in_checkout(project: &Path) -> bool {
    Checkout(project)
        .git(&["rev-parse", "--is-inside-work-tree"])
        .is_ok_and(|s| s == "true")
}

pub struct Commit {
    pub artifact: Artifact,
    pub commit: String,
    pub files: Vec<String>,
}

pub fn prepare(project: &Path, repository: Option<&str>) -> Result<Commit> {
    let git = Checkout(project);
    let commit = git.head()?;
    ensure!(
        matches!(commit.len(), 40 | 64)
            && commit.bytes().all(|c| c.is_ascii_hexdigit())
            && git
                .git(&["status", "--porcelain", "--untracked-files=normal"])?
                .is_empty(),
        "Commit or set aside local changes first. Company deployments use the current Git commit."
    );
    let (artifact, files) = if let Some(repo) = repository {
        let tag = format!("{repo}:{commit}");
        let bytes=git.run("docker",&["buildx","imagetools","inspect",&tag,"--format","{{json .Manifest}}"],None)
            .with_context(||format!("Could not resolve {tag}. Check the CI build, your registry login and Docker Buildx."))?;
        let data = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or_default();
        let image = data["digest"]
            .as_str()
            .filter(|s| s.strip_prefix("sha256:").is_some_and(crate::api::hash))
            .context("Expected an immutable image digest from the registry.")?;
        (Artifact::Image(image.into()), Vec::new())
    } else {
        let (source, names) = git.source(&commit)?;
        (Artifact::Source(source), names)
    };
    ensure!(
        commit == git.head()?,
        "The commit changed. Run goverun deploy again."
    );
    Ok(Commit {
        artifact,
        commit,
        files,
    })
}

pub fn commit_artifact(project: &Path, repository: Option<&str>) -> Result<Artifact> {
    let Commit {
        artifact, commit, ..
    } = prepare(project, repository)?;
    match &artifact {
        Artifact::Source(_) => eprintln!("Source commit {}", &commit[..12]),
        Artifact::Image(digest) => eprintln!("Commit {} · {digest}", &commit[..12]),
    };
    Ok(artifact)
}

pub fn source_hash(args: &[String]) -> Result<()> {
    ensure!(args.len() <= 1, "Use goverun source-hash [directory].");
    let dir = Path::new(args.first().map_or(".", String::as_str));
    let Artifact::Source(bytes) = commit_artifact(dir, None)? else {
        unreachable!()
    };
    println!("{}", sha256(bytes));
    Ok(())
}
