//! The source launcher keeps its original Compose project and .goverun
//! directory. The installed binary never selects a checkout from the cwd.
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

static ROOT: OnceLock<PathBuf> = OnceLock::new();

pub fn root() -> Option<&'static Path> {
    ROOT.get().map(PathBuf::as_path)
}

#[cfg(feature = "checkout")]
pub fn run(args: &[String]) -> anyhow::Result<()> {
    use anyhow::ensure;
    let root = dunce::canonicalize(".")?;
    ensure!(
        root == dunce::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))?,
        "Run the source launcher in its own checkout."
    );
    let args = expand(&root, args)?;
    ROOT.set(root).expect("Source launcher selected twice");
    super::run(&args)
}

#[cfg(any(test, feature = "checkout"))]
fn expand(root: &Path, args: &[String]) -> anyhow::Result<Vec<String>> {
    use anyhow::ensure;
    let mut result = args.to_owned();
    let [cmd, app, rest @ ..] = args else {
        return Ok(result);
    };
    if !matches!(cmd.as_str(), "deploy" | "inspect" | "create")
        || app.len() > 31
        || !crate::project::identifier(app)
    {
        return Ok(result);
    }
    let apps = root.join("apps");
    let project = apps.join(app);
    if cmd == "create" {
        crate::project::app_id(app, false)?;
        if apps.try_exists()? {
            ensure!(
                apps.symlink_metadata()?.is_dir(),
                "Choose a regular apps directory."
            );
        } else {
            crate::resources::directory(&apps)?;
        }
        if let [template] = rest
            && matches!(template.as_str(), "static" | "next")
        {
            result.insert(2, "--template".into());
        }
    } else if !project.try_exists()? {
        return Ok(result);
    }
    result[1] = format!("apps/{app}");
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_source_shorthands_select_apps() {
        let dir = tempfile::tempdir().unwrap();
        let launch = |raw: &str| {
            expand(
                dir.path(),
                &raw.split_whitespace().map(String::from).collect::<Vec<_>>(),
            )
            .unwrap()
        };
        assert_eq!(launch("deploy portal"), ["deploy", "portal"]);
        for name in ["next", "static"] {
            assert_eq!(
                launch(&format!("create portal {name}")),
                ["create", "apps/portal", "--template", name]
            );
        }
        assert_eq!(launch("create tasks"), ["create", "apps/tasks"]);
        std::fs::create_dir(dir.path().join("apps/portal")).unwrap();
        assert_eq!(
            launch("deploy portal --local"),
            ["deploy", "apps/portal", "--local"]
        );
        assert_eq!(
            launch("inspect portal --link"),
            ["inspect", "apps/portal", "--link"]
        );
        assert_eq!(launch("deploy ../portal"), ["deploy", "../portal"]);
        assert_eq!(launch("login portal"), ["login", "portal"]);
    }
}
