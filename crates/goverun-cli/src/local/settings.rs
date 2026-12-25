use crate::platform::profile;
use anyhow::{Result, ensure};
use regex::Regex;
use std::env;

pub fn state() -> Result<std::path::PathBuf> {
    if let Some(checkout) = crate::checkout::root() {
        let path = checkout.join(".goverun");
        #[cfg(windows)]
        crate::windows::verify_windows(&path, false)?;
        Ok(path)
    } else {
        Ok(profile()?.join(".goverun"))
    }
}

pub fn project_name() -> String {
    if crate::checkout::root().is_some() {
        return env::var("COMPOSE_PROJECT_NAME")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "goverun".into());
    }
    env::var("GOVERUN_PROJECT")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            if env::var("GOVERUN_TEST_FIXTURES").as_deref() == Ok("1") {
                env::var("COMPOSE_PROJECT_NAME")
                    .ok()
                    .filter(|p| p.starts_with("gvrtest"))
            } else {
                None
            }
        })
        .unwrap_or_else(|| "goverun-local".into())
}

pub fn fixtures(project: &str) -> Result<bool> {
    if env::var("GOVERUN_TEST_FIXTURES").as_deref() != Ok("1") {
        return Ok(false);
    }
    // Never switch a fixture invocation to the user's signed-in Core.
    ensure!(
        Regex::new("^gvrtest[a-z0-9_-]*$")?.is_match(project)
            && env::var_os("GOVERUN_HOME").is_some_and(|s| !s.is_empty())
            && !state()?.join("accounts.json").try_exists()?,
        "Use an isolated GOVERUN_HOME and a gvrtest project for test fixtures."
    );
    Ok(true)
}
