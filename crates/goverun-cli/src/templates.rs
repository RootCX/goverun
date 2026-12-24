//! Ship only the files named here. Generated code, caches, environment files
//! and local credentials in a developer's checkout must stay out of the CLI.
use crate::{api::safe, args::Args, local, project::app_id, resources::directory};
use anyhow::{Context, Result, bail, ensure};
use std::{env, fs::File, io::Write, path::Path};

type Files = &'static [(&'static str, &'static str)];
macro_rules! files {
    ($root:literal, $($file:literal),+ $(,)?) => {
        &[$(($file,include_str!(concat!("../../../",$root,"/",$file)))),+]
    };
}

// Both task lists use the same locked server, manifest and CSS. Only the
// page renderer and its browser assets differ.
macro_rules! task_list {
    ($page:literal) => {
        &[
            (
                ".dockerignore",
                include_str!("../../../examples/tasks/.dockerignore"),
            ),
            (
                ".gitignore",
                include_str!("../../../examples/tasks/.gitignore"),
            ),
            (
                "Dockerfile",
                include_str!("../../../examples/tasks/Dockerfile"),
            ),
            (
                "Cargo.toml",
                include_str!("../../../examples/tasks/Cargo.toml"),
            ),
            (
                "Cargo.lock",
                include_str!("../../../examples/tasks/Cargo.lock"),
            ),
            (
                "manifest.json",
                include_str!("../../../examples/tasks/manifest.json"),
            ),
            (
                "src/main.rs",
                include_str!("../../../examples/tasks/src/main.rs"),
            ),
            (
                "src/style.css",
                include_str!("../../../examples/tasks/src/style.css"),
            ),
            (
                "src/page.rs",
                include_str!(concat!("../../../examples/", $page, "/page.rs")),
            ),
            (
                "src/index.html",
                include_str!(concat!("../../../examples/", $page, "/index.html")),
            ),
            (
                "src/browser.js",
                include_str!(concat!("../../../examples/", $page, "/browser.js")),
            ),
        ]
    };
}
const TASKS: Files = task_list!("tasks/src");
const STATIC: Files = task_list!("static");

const HELLO: Files = files!(
    "examples/hello-rust",
    ".dockerignore",
    ".gitignore",
    "Dockerfile",
    "Cargo.toml",
    "Cargo.lock",
    "src/main.rs"
);

// Optional application source only. The CLI never invokes the application's
// package manager, transpiler or runtime.
const NEXT: Files = files!(
    "next",
    ".dockerignore",
    "Dockerfile",
    "manifest.json",
    "next.config.mjs",
    "package.json",
    "package-lock.json",
    "postcss.config.mjs",
    "tsconfig.json",
    "app/Tasks.tsx",
    "app/actions.ts",
    "app/database.ts",
    "app/globals.css",
    "app/layout.tsx",
    "app/page.tsx"
);

const VITE: Files = files!(
    "starter",
    ".dockerignore",
    "Dockerfile",
    "index.html",
    "manifest.json",
    "package.json",
    "package-lock.json",
    "tsconfig.json",
    "vite.config.ts",
    "src/App.tsx",
    "src/globals.css",
    "src/main.tsx"
);

pub fn expenses(dir: &Path) -> Result<()> {
    let source = files!(
        "examples/expenses",
        "manifest.json",
        "app.py",
        "index.html",
        "Dockerfile",
        ".dockerignore"
    );
    create(dir, "expenses", source)
}

fn create(dir: &Path, id: &str, files: Files) -> Result<()> {
    directory(dir)?;
    let mut folder = Path::new("");
    for &(relative, contents) in files {
        let parent = Path::new(relative).parent().unwrap();
        if !parent.as_os_str().is_empty() && folder != parent {
            directory(&dir.join(parent))?;
            folder = parent;
        }
        let mut file = File::create_new(dir.join(relative))?;
        if relative == "manifest.json" || relative == "index.html" || relative == "src/index.html" {
            file.write_all(contents.replace("__APP_ID__", id).as_bytes())?;
        } else {
            file.write_all(contents.as_bytes())?;
        }
    }
    println!("Created {}", safe(&dir.to_string_lossy()));
    Ok(())
}

pub fn command(cmd: &str, raw: &[String]) -> Result<()> {
    let mut args = Args::application(raw, &["app", "template"], &[])?;
    ensure!(args.positional.len() <= 1, "Provide one directory.");
    ensure!(
        cmd != "init" || env::var_os("GOVERUN_SERVER").is_none(),
        "A company server is selected. Unset GOVERUN_SERVER for local use."
    );
    let (default, files) = match args.get("template").unwrap_or("tasks") {
        "tasks" => ("tasks", TASKS),
        "hello" => ("hello", HELLO),
        "static" if cmd == "create" => ("tasks", STATIC),
        "vite" if cmd == "create" => ("tasks", VITE),
        "next" if cmd == "create" => ("tasks", NEXT),
        "next" => bail!(
            "Use goverun create --template next to copy the optional Next.js application. Its container requires Node.js."
        ),
        _ => bail!("Choose tasks or hello. Use goverun create for static, vite or next."),
    };
    if args.positional.is_empty() {
        args.positional.push(default.into());
    }
    let dir = std::path::absolute(&args.positional[0])?;
    let name = dir
        .file_name()
        .and_then(|s| s.to_str())
        .context("Choose a new directory.")?;
    let id = app_id(args.get("app").unwrap_or(name), false)?;
    create(&dir, &id, files)?;
    if args.get("template") == Some("vite") {
        File::create_new(dir.join(".goverun-static"))?;
    }
    if cmd == "init" {
        args.options.insert("app".into(), id);
        local::deploy(&args)?;
    }
    Ok(())
}
