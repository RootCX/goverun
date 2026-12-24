mod accounts;
mod api;
mod args;
mod artifact;
mod audit;
mod bundle;
mod checkout;
mod deploy;
mod docker;
mod inspect;
mod local;
mod operator;
mod platform;
mod project;
mod prompts;
mod ready;
mod remote;
mod resources;
mod templates;
mod views;
#[cfg(windows)]
mod windows;
use anyhow::{Result, bail};
use std::process::ExitCode;

#[derive(Debug)]
struct Failed;
impl std::fmt::Display for Failed {
    fn fmt(&self, _: &mut std::fmt::Formatter) -> std::fmt::Result {
        Ok(())
    }
}
impl std::error::Error for Failed {}

const VERSION: &str = env!("CARGO_PKG_VERSION");
const HELP: &str = include_str!("help.txt");

fn full_help() -> String {
    format!(
        "Goverun {VERSION}\n\n{}",
        HELP.replace("\r\n", "\n").trim_end()
    )
}

fn help(command: &str) {
    if let Some(guide) = views::help(command) {
        println!("{guide}");
        return;
    }
    let prefix = format!("  goverun {command} ");
    let entries: Vec<_> = HELP.lines().filter(|s| s.starts_with(&prefix)).collect();
    if command.is_empty() || entries.is_empty() || matches!(command, "inspect" | "check") {
        println!("{}", full_help());
    } else {
        println!("{}", entries.join("\n"));
    }
}

fn run(args: &[String]) -> Result<()> {
    let Some((cmd, args)) = args.split_first() else {
        if prompts::interactive() {
            return local::welcome(&args::Args::default(), true);
        }
        print!("Goverun {VERSION}\n\n{}", include_str!("usage.txt"));
        return Ok(());
    };
    match cmd.as_str() {
        #[cfg(feature = "checkout")]
        "--source-checkout" if checkout::root().is_none() => checkout::run(args)?,
        "-v" | "--version" => println!("{VERSION}"),
        "operator" => operator::command(args)?,
        "help" if args == ["operator"] => operator::command(&["--help".into()])?,
        "help" if args.len() == 1 => help(&args[0]),
        "help" | "--help" | "-h" => help(""),
        cmd if args.iter().any(|a| a == "--help" || a == "-h") => help(cmd),
        "--internal-read-catalog" if args.is_empty() => inspect::postgres::worker()?,
        "up" | "stop" | "down" => local::lifecycle(cmd, args)?,
        "guide" | "example" => local::guide(cmd, args)?,
        "create" | "init" => templates::command(cmd, args)?,
        "check" => local::check(args)?,
        "ready" => ready::command(args)?,
        "resources" | "skill" => resources::command(cmd, args)?,
        "deploy" => deploy::command(args)?,
        "seed" => local::fixture(cmd, args)?,
        "login" | "link-user" | "unlink-user" if local::fixture_selected(args)? => {
            local::fixture(cmd, args)?
        }
        "audit" if args.iter().any(|a| a == "--raw") => local::fixture(cmd, args)?,
        "inspect" => inspect::command(args)?,
        "link" | "unlink" => project::link(cmd, args)?,
        "source-hash" => artifact::source_hash(args)?,
        "login" | "logout" | "whoami" | "setup" | "activate" | "recover" | "passkey" | "auth"
        | "users" | "roles" | "connections" | "approvals" => accounts::command(cmd, args)?,
        "audit" if args.iter().any(|a| a == "--app" || a.starts_with("--app=")) => {
            audit::evidence(args)?
        }
        "ps" | "ls" | "describe" | "access" | "audit" | "logs" => views::command(cmd, args)?,
        "action" | "status" | "review" | "approve" | "reject" | "import" | "link-user"
        | "unlink-user" => remote::command(cmd, args)?,
        _ => bail!("{}", full_help()),
    }
    Ok(())
}

fn main() -> ExitCode {
    if let Err(e) = run(&std::env::args().skip(1).collect::<Vec<_>>()) {
        if !e.is::<Failed>() {
            eprintln!("{e}");
        }
        return if e.is::<operator::Usage>() {
            ExitCode::from(2)
        } else {
            ExitCode::FAILURE
        };
    }
    ExitCode::SUCCESS
}
