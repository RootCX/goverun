//! Build self-contained Helm packages with deterministic headers. The host
//! running Cargo needs neither Helm nor a JavaScript package manager.
use flate2::{Compression, write::GzEncoder};
use serde_json::Value;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};
use tar::{Builder, Header};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const DATABASE: &str = "goverun-database";
const TENANT: &str = "goverun";
const WORKLOAD: &str = "goverun-workload";
const CHARTS: [(&str, &str, &[&str]); 3] = [
    (
        DATABASE,
        "chart/charts/goverun-database",
        &["cluster.yaml", "network.yaml"],
    ),
    (
        TENANT,
        "chart",
        &[
            "NOTES.txt",
            "_helpers.tpl",
            "autoscaling.yaml",
            "bootstrap.yaml",
            "budget.yaml",
            "builder.yaml",
            "builds.yaml",
            "console.yaml",
            "core.yaml",
            "isolation.yaml",
            "kata.yaml",
            "network.yaml",
            "openshift.yaml",
            "postgres.yaml",
            "services.yaml",
            "storage.yaml",
            "web.yaml",
        ],
    ),
    (WORKLOAD, "workload", &["_helpers.tpl", "app.yaml"]),
];

fn read(path: &Path) -> String {
    println!("cargo:rerun-if-changed={}", path.display());
    assert!(
        path.symlink_metadata().is_ok_and(|m| m.is_file()),
        "Expected a regular file at {}",
        path.display()
    );
    fs::read_to_string(path).unwrap().replace("\r\n", "\n")
}

fn images(root: &Path) -> Value {
    println!("cargo:rerun-if-env-changed=GOVERUN_RELEASE_IMAGES");
    let Some(file) = env::var_os("GOVERUN_RELEASE_IMAGES") else {
        return Value::Null;
    };
    let input: Value =
        serde_json::from_str(&read(&root.join(file))).expect("Expected a JSON image manifest");
    let mut bundled = serde_json::json!({});
    for key in ["core", "sql", "connector", "builder"] {
        if key == "builder" && input[key].is_null() {
            continue;
        }
        let image = input[key].as_str().unwrap_or_default();
        let valid = image.split_once("@sha256:").is_some_and(|(name, digest)| {
            name.len() > 1
                && name.as_bytes()[0].is_ascii_alphanumeric()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._:/-".contains(&b))
                && digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
        assert!(valid, "{key} requires an immutable image reference");
        bundled[key] = image.into();
        println!(
            "cargo:rustc-env=GOVERUN_BUILD_{}_IMAGE={image}",
            key.to_ascii_uppercase()
        );
    }
    bundled
}

fn values(dir: &Path, chart: &str, images: &Value) -> String {
    let mut data = read(&dir.join("values.yaml"));
    if !images.is_null() {
        for (field, key) in [
            ("coreImage", "core"),
            ("connectorImage", "connector"),
            ("workerImage", "builder"),
        ] {
            let expected = match field {
                "connectorImage" => chart != DATABASE,
                _ => chart == TENANT,
            };
            let marker = format!("{field}: \"\"");
            assert_eq!(
                data.matches(&marker).count(),
                usize::from(expected),
                "Review {chart} image settings for {field}"
            );
            if let Some(image) = images[key].as_str() {
                data = data.replace(&marker, &format!("{field}: {image}"));
            }
        }
    }
    data
}

fn add(
    archive: &mut Builder<GzEncoder<Vec<u8>>>,
    name: &str,
    file: &str,
    bytes: &[u8],
) -> io::Result<()> {
    let mut header = Header::new_ustar();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o644);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    archive.append_data(&mut header, format!("{name}/{file}"), bytes)
}

fn main() -> io::Result<()> {
    let root = Path::new("../..");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let pins = images(root);
    fs::write(out.join("images.json"), format!("{pins:#}\n"))?;
    let mut database = Vec::new();
    for (name, folder, templates) in CHARTS {
        let dir = root.join("deploy/onprem").join(folder);
        let source = dir.join("templates");
        println!("cargo:rerun-if-changed={}", source.display());
        for entry in fs::read_dir(&source)? {
            let item = entry?;
            let file = item.file_name();
            let text = file.to_str().expect("Expected UTF-8 filenames");
            if [".yaml", ".yml", ".tpl", ".txt"]
                .iter()
                .any(|ext| text.ends_with(ext))
            {
                assert!(
                    templates.contains(&text),
                    "Review unlisted Helm template {folder}/{text}"
                );
            }
        }
        let mut archive = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
        let chart = read(&dir.join("Chart.yaml"));
        assert!(
            chart.lines().any(|line| line == format!("name: {name}"))
                && chart
                    .lines()
                    .any(|line| line == format!("version: {VERSION}")),
            "{folder}/Chart.yaml must match {name} {VERSION}"
        );
        add(&mut archive, name, "Chart.yaml", chart.as_bytes())?;
        add(
            &mut archive,
            name,
            "values.yaml",
            values(&dir, name, &pins).as_bytes(),
        )?;
        for file in templates {
            add(
                &mut archive,
                name,
                &format!("templates/{file}"),
                read(&source.join(file)).as_bytes(),
            )?;
        }
        if name == TENANT {
            assert!(
                chart
                    .lines()
                    .any(|s| s == format!("    version: {VERSION}")),
                "Update the database subchart dependency"
            );
            let file = "files/pg-entrypoint.sh";
            add(&mut archive, name, file, read(&dir.join(file)).as_bytes())?;
            add(
                &mut archive,
                name,
                &format!("charts/{DATABASE}-{VERSION}.tgz"),
                &database,
            )?;
        }
        let tgz = archive.into_inner()?.finish()?;
        fs::write(out.join(format!("{name}.tgz")), &tgz)?;
        if name == DATABASE {
            database = tgz
        }
    }
    Ok(())
}
