use super::{
    Local,
    app::{App, next_steps},
    profile::regular,
    trial,
};
use crate::{
    accounts,
    api::{Core, safe},
    args::Args,
    prompts::{ask, choose, confirm, interactive, with_default},
    remote::web_link,
    templates, views,
};
use anyhow::{Context, Result, ensure};
use regex::Regex;
use std::{
    env,
    path::{Path, PathBuf},
};

const EXPENSES: &str = "expenses";
const ADMIN: &str = "Use a local administrator session for the guide.";

pub fn command(cmd: &str, raw: &[String]) -> Result<()> {
    ensure!(
        env::var_os("GOVERUN_SERVER").is_none()
            && env::var_os("GOVERUN_TOKEN").is_none_or(|s| s.is_empty())
            && !raw
                .iter()
                .any(|a| a == "--server" || a.starts_with("--server=")),
        "{ADMIN}"
    );
    let usage = "Use goverun guide or goverun example expenses.";
    if cmd == "example" {
        ensure!(raw == [EXPENSES], "{usage}");
        return example();
    }
    let args = Args::parse(raw, &[], &["no-browser"])?;
    if let Some(value) = args.positional.first() {
        // Keep the familiar diagnostic for app names without echoing arbitrary input.
        ensure!(crate::project::app_id(value, false).is_ok(), "{usage}");
        anyhow::bail!(
            "Unexpected argument '{value}'. This command does not take positional arguments"
        );
    }
    if !interactive() {
        println!(
            "Explore governance with goverun example expenses. Run goverun guide in a terminal for more options."
        );
        return Ok(());
    }
    menu(&args)
}

fn local_admin(local: &Local) -> Result<()> {
    ensure!(!local.fixture, "{ADMIN}");
    ensure!(
        local.read_accounts()?.is_some(),
        "Set up your local organization with goverun up first."
    );
    Ok(())
}

fn deployed(local: &Local, id: &str) -> Result<bool> {
    regular(&local.state.join(id).join("app.yaml"))
}

fn app_args(dir: &Path) -> Result<Args> {
    Ok(Args {
        positional: vec![dir.to_str().context("Use a UTF-8 directory name.")?.into()],
        ..Args::default()
    })
}

fn example() -> Result<()> {
    let dir = env::current_dir()?.join(EXPENSES);
    let local = Local::current()?;
    let exists =
        "This server already has an Expenses deployment. Check it with goverun describe expenses.";
    ensure!(!deployed(&local, EXPENSES)?, "{exists}");
    ensure!(
        !dir.try_exists()?,
        "The expenses directory already exists. Run goverun example expenses in a new directory."
    );
    local_admin(&local)?;
    {
        let install = local.open()?;
        ensure!(!deployed(&install.local, EXPENSES)?, "{exists}");
        let admin = install.administrator()?;
        templates::expenses(&dir)?;
        let app = App::load(&app_args(&dir)?, &install.local, false)?;
        install.start(true, false)?;
        print!("{}", install.deploy_running(&app, admin)?);
        next_steps(EXPENSES);
    }
    if interactive() {
        explore(&Args::default())?
    }
    Ok(())
}

pub(super) fn menu(args: &Args) -> Result<()> {
    let choice = choose(
        "Goverun is running locally. What would you like to do?",
        &[
            (
                "Try a demo app",
                "Test permissions and view the audit log in an expense tracker.",
            ),
            (
                "Deploy my app",
                "Choose a project folder. Open your app with your Goverun account.",
            ),
            ("Finish setup", "Leave Goverun running on this computer."),
        ],
    )?;
    let Some(choice @ (0 | 1)) = choice else {
        return Ok(());
    };
    let local = Local::current()?;
    local_admin(&local)?;
    if choice == 0 {
        println!(
            "\nExpenses\nEmployees log work expenses like train tickets and taxi rides.\nYou’ll change a teammate’s permissions and check the audit log."
        );
    }
    if Core::signed_in(&local.origin())?.is_none() {
        println!("Sign in as a local administrator to continue.");
        let flags = if args.has("totp") {
            vec!["--totp".into()]
        } else if args.has("no-browser") {
            vec!["--no-browser".into()]
        } else {
            vec![]
        };
        accounts::command("login", &flags)?;
    }
    if choice == 1 {
        return developer(args);
    }
    if deployed(&local, EXPENSES)? {
        if !confirm(
            "An app named expenses already exists. Open it without redeploying?",
            true,
        )? {
            return Ok(());
        }
    } else {
        // Compose runs the built image. The guided sample needs no permanent
        // source directory and never touches an existing local expenses folder.
        let temp = tempfile::Builder::new()
            .prefix("goverun-example-")
            .tempdir()?;
        let dir = temp.path().join(EXPENSES);
        templates::expenses(&dir)?;
        if guided_deploy(&app_args(&dir)?, true)?.is_none() {
            return Ok(());
        }
    }
    explore(args)
}

fn guided_deploy(args: &Args, sample: bool) -> Result<Option<String>> {
    let local = Local::current()?;
    local_admin(&local)?;
    let app = App::load(args, &local, false)?;
    let install = local.open()?;
    let token = install.administrator()?;
    let exists = deployed(&install.local, &app.id)?;
    if !sample {
        println!(
            "\n  {} → {} on this computer",
            safe(&app.dir.to_string_lossy()),
            app.id
        );
    }
    let name = if sample { "Expenses" } else { &app.id };
    let question = if exists {
        format!("Replace the local deployment of {name}?")
    } else {
        format!("Deploy {name} locally?")
    };
    if !confirm(&question, sample && !exists)? {
        return Ok(None);
    }
    print!("{}", install.deploy_running(&app, token)?);
    Ok(Some(app.id))
}

fn project(input: &str) -> Result<PathBuf> {
    let value = ['"', '\'']
        .into_iter()
        .find_map(|q| input.strip_prefix(q)?.strip_suffix(q))
        .unwrap_or(input);
    let dir = match value.strip_prefix("~/") {
        Some(relative) => dirs::home_dir()
            .context("Missing home directory.")?
            .join(relative),
        None => PathBuf::from(value),
    };
    Ok(std::path::absolute(dir)?)
}

fn developer(options: &Args) -> Result<()> {
    println!(
        "\nDeploy your app on this computer\nChoose a folder with a Dockerfile. Your app must listen on 0.0.0.0:8080.\nDocker will run the code locally. Only use a project you trust."
    );
    let dir = loop {
        let input = if Path::new("Dockerfile").is_file() {
            with_default("App directory", ".")?
        } else {
            ask("App directory (Enter to cancel)", false)?
        };
        if input.is_empty() {
            return Ok(());
        }
        let dir = project(&input)?;
        if dir.join("Dockerfile").is_file() {
            break dir;
        }
        eprintln!(
            "No Dockerfile in {}. Choose the folder that contains it.",
            safe(&dir.to_string_lossy())
        );
    };
    let args = app_args(&dir)?;
    if dir.join("governance.json").try_exists()? {
        let probe = with_default("Page that reads from PostgreSQL without changing data", "/")?;
        if !confirm(
            "Check database access in a temporary Docker project first?",
            false,
        )? {
            return Ok(());
        }
        trial::validate(&probe)?;
        let base = Local::current()?;
        let mut check = app_args(&dir)?;
        check.options.insert("trial".into(), String::new());
        let app = App::load(&check, &base, true)?;
        trial::run(base, app, &probe)?;
    }
    if let Some(id) = guided_deploy(&args, false)? {
        open(&id, options)?;
    }
    Ok(())
}

fn open(id: &str, options: &Args) -> Result<Core> {
    let local = Local::current()?;
    let api = Core::authenticated(&local.origin(), &Args::default())?;
    println!(
        "\n{id} is running locally\nhttp://{}.localhost:{}",
        id.replace('_', "-"),
        local.web
    );
    let url = web_link(&api, id)?;
    if options.has("no-browser") || !accounts::browser::open_app(&url) {
        println!("Open this private link within 90 seconds. It works once.\n{url}");
    }
    Ok(api)
}

fn explore(options: &Args) -> Result<()> {
    let admin = open(EXPENSES, options)?;
    println!("\n1. Add an expense\nAdd a train ticket for €42 in Expenses. Keep the tab open.");
    println!(
        "\n2. See what another employee can do\nUse a second email address you control. The account will stay in your local organization.\nYou stay signed in as administrator in this terminal."
    );
    let valid = Regex::new(r"^[a-z0-9][a-z0-9._+-]*@[a-z0-9.-]+$")?;
    let email = loop {
        let email = ask("Second email (Enter to skip)", false)?.to_ascii_lowercase();
        if email.is_empty() {
            return Ok(());
        }
        if valid.is_match(&email) {
            break email;
        }
        eprintln!("Enter a valid email address.");
    };
    if !confirm(
        &format!("Create {email} and grant read access to Expenses?"),
        false,
    )? {
        return Ok(());
    }
    let member = accounts::activate_member(&admin, &email, options)?;
    let grant =
        |role: &str| accounts::command("access", &[EXPENSES.into(), role.into(), email.clone()]);
    grant("viewer")?;
    println!(
        "\nOpen this link in a private window. The train ticket should be hidden.\nTry to add a taxi receipt for €15.50. The database should refuse the write."
    );
    println!(
        "Open this one-time link privately within 90 seconds.\n{}",
        web_link(&member, EXPENSES)?
    );
    if confirm(&format!("Allow {email} to save their own expenses?"), false)? {
        grant("editor")?;
        println!("Try the same receipt again in the private window. No redeploy needed.");
    }
    if confirm(&format!("Revoke access to Expenses for {email}?"), false)? {
        grant("none")?;
        ask(
            "Refresh the private window. Expect access denied. Press Enter to inspect the audit log",
            false,
        )?;
    } else {
        println!("Access remains active. To revoke it, run goverun access expenses none {email}");
    }
    println!("\n3. Review activity in the audit log\n{email}");
    views::command("audit", &[EXPENSES.into(), "--user".into(), email])
}
