use crate::platform::profile;
use anyhow::{Result, ensure};
use regex::Regex;
use std::env;

pub fn project_name() -> String {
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
            && !profile()?.join(".goverun/accounts.json").try_exists()?,
        "Use an isolated GOVERUN_HOME and a gvrtest project for test fixtures."
    );
    Ok(true)
}
