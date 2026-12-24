//! Ship only the files named here. Generated code, caches, environment files
//! and local credentials in a developer's checkout must stay out of the CLI.
use crate::{api::safe, args::Args, local, project::app_id};
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    fs::{self, File},
    io::{ErrorKind, Write},
    path::Path,
};

type Files = &'static [(&'static str, &'static str)];
macro_rules! files {
    ($root:literal, $($file:literal),+ $(,)?) => {
        &[$(($file,include_str!(concat!("../../../",$root,"/",$file)))),+]
    };
}

const TASKS: Files = files!(
    "examples/tasks",
    ".dockerignore",
    ".gitignore",
    "Dockerfile",
    "Cargo.toml",
    "Cargo.lock",
    "manifest.json",
    "src/main.rs",
    "src/page.rs",
    "src/index.html",
    "src/style.css",
    "src/browser.js"
);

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
                "Directory already exists. Choose a new directory or run goverun deploy from your existing app."
            )
        }
        return Err(e.into());
    }
    let mut folder = Path::new("");
    for &(relative, contents) in files {
        let parent = Path::new(relative).parent().unwrap();
        if !parent.as_os_str().is_empty() && folder != parent {
            builder.create(dir.join(parent))?;
            folder = parent;
        }
        let mut file = File::create_new(dir.join(relative))?;
        if relative == "manifest.json" {
            file.write_all(contents.replace("__APP_ID__", id).as_bytes())?;
        } else {
            file.write_all(contents.as_bytes())?;
        }
    }
    println!("Created {}", safe(&dir.to_string_lossy()));
    Ok(())
}

pub fn command(cmd: &str, raw: &[String]) -> Result<()> {
    let mut args = Args::parse(raw, &["app", "template"], &[])?;
    ensure!(args.positional.len() <= 1, "Provide one directory.");
    ensure!(
        cmd != "init" || env::var_os("GOVERUN_SERVER").is_none(),
        "A company server is selected. Unset GOVERUN_SERVER for local use."
    );
    let (default, files) = match args.get("template").unwrap_or("tasks") {
        "tasks" => ("tasks", TASKS),
        "hello" => ("hello", HELLO),
        "next" if cmd == "create" => ("tasks", NEXT),
        "next" => bail!(
            "Use goverun create --template next to copy the optional Next.js application. Its container requires Node.js."
        ),
        _ => bail!(
            "Choose tasks or hello. Use goverun create --template next for the optional Next.js app."
        ),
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
    if cmd == "init" {
        args.options.insert("app".into(), id);
        local::deploy(&args)?;
    }
    Ok(())
}
