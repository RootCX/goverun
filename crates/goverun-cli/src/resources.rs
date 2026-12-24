//! Version-matched assets travel inside every native executable.
use crate::{VERSION, api::safe, args::Args};
use anyhow::{Context, Result, bail};
use std::{
    fs::{self, File},
    io::{ErrorKind, Write},
    path::Path,
};

const IMAGES: &str = include_str!(concat!(env!("OUT_DIR"), "/images.json"));
const CHARTS: [(&str, &[u8]); 3] = [
    (
        "goverun",
        include_bytes!(concat!(env!("OUT_DIR"), "/goverun.tgz")),
    ),
    (
        "goverun-database",
        include_bytes!(concat!(env!("OUT_DIR"), "/goverun-database.tgz")),
    ),
    (
        "goverun-workload",
        include_bytes!(concat!(env!("OUT_DIR"), "/goverun-workload.tgz")),
    ),
];

pub fn chart(name: &str) -> Result<tempfile::NamedTempFile> {
    let bytes = CHARTS
        .iter()
        .find(|(chart, _)| *chart == name)
        .context("Unknown Helm package.")?
        .1;
    let mut file = tempfile::Builder::new()
        .prefix("goverun-")
        .suffix(".tgz")
        .tempfile()?;
    file.write_all(bytes)?;
    file.flush()?;
    Ok(file)
}

pub fn directory(dir: &Path) -> Result<()> {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut private = builder;
        private.mode(0o700);
        private
    };
    if let Err(e) = builder.create(dir) {
        if e.kind() == ErrorKind::AlreadyExists {
            bail!(
                "Directory already exists. Choose a new directory. Existing files are never replaced."
            )
        }
        return Err(e.into());
    }
    Ok(())
}

fn write(dir: &Path, name: &str, data: &[u8]) -> Result<()> {
    File::create_new(dir.join(name))?.write_all(data)?;
    Ok(())
}

fn skill(dir: &Path) -> Result<()> {
    directory(dir)?;
    directory(&dir.join("agents"))?;
    directory(&dir.join("references"))?;
    macro_rules! copy {
        ($name:literal) => {
            write(
                dir,
                $name,
                include_bytes!(concat!("../../../skills/goverun/", $name)),
            )?
        };
    }
    copy!("SKILL.md");
    copy!("agents/openai.yaml");
    copy!("references/operations.md");
    copy!("references/postgresql.md");
    copy!("references/assistants.md");
    Ok(())
}

fn export(dir: &Path) -> Result<()> {
    directory(dir)?;
    for (name, data) in CHARTS {
        write(dir, &format!("{name}-{VERSION}.tgz"), data)?;
    }
    if IMAGES.trim() != "null" {
        write(dir, "images.json", IMAGES.as_bytes())?;
    } else {
        eprintln!("Development build. Set the image digests before installing the charts.");
    }
    write(dir, "NOTICE", include_bytes!("../../../NOTICE"))?;
    write(dir, "LICENSE.md", include_bytes!("../../../LICENSE.md"))?;
    directory(&dir.join("skills"))?;
    skill(&dir.join("skills/goverun"))
}

pub fn command(cmd: &str, raw: &[String]) -> Result<()> {
    let args = Args::parse(raw, &[], &[])?;
    let dir = match (cmd, args.positional.as_slice()) {
        ("resources", [destination]) => {
            let path = std::path::absolute(destination)?;
            export(&path)?;
            path
        }
        ("skill", [verb, rest @ ..]) if verb == "install" && rest.len() <= 1 => {
            let path = if let Some(destination) = rest.first() {
                std::path::absolute(destination)?
            } else {
                let base = dirs::home_dir()
                    .context("Specify the destination directory.")?
                    .join(".agents/skills");
                fs::create_dir_all(&base)?;
                base.join("goverun")
            };
            skill(&path)?;
            path
        }
        _ => bail!("Use goverun resources DIRECTORY or goverun skill install [DIRECTORY]."),
    };
    println!("Created {}", safe(&dir.to_string_lossy()));
    Ok(())
}
