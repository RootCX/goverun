use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeMap;

#[derive(Default)]
pub struct Args {
    pub positional: Vec<String>,
    pub options: BTreeMap<String, String>,
}

impl Args {
    pub fn parse(raw: &[String], strings: &[&str], flags: &[&str]) -> Result<Self> {
        Self::parse_inner(raw, strings, flags, false)
    }
    pub fn unique(raw: &[String], strings: &[&str], flags: &[&str]) -> Result<Self> {
        Self::parse_inner(raw, strings, flags, true)
    }
    fn parse_inner(raw: &[String], strings: &[&str], flags: &[&str], unique: bool) -> Result<Self> {
        let mut args = Self::default();
        let mut iter = raw.iter();
        while let Some(arg) = iter.next() {
            if arg == "--" {
                args.positional.extend(iter.cloned());
                break;
            }
            let name = match arg.strip_prefix("--") {
                Some(name) => name,
                None if arg == "-a" && flags.contains(&"all") => "all",
                None if arg == "-f" && flags.contains(&"follow") => "follow",
                None if arg == "-v" && flags.contains(&"volumes") => "volumes",
                None if arg == "-y" && flags.contains(&"yes") => "yes",
                None if arg == "-n" && strings.contains(&"tail") => "tail",
                None if arg == "-n" && strings.contains(&"limit") => "limit",
                None if arg.starts_with('-') && arg != "-" => bail!("Unknown option."),
                None => {
                    args.positional.push(arg.clone());
                    continue;
                }
            };
            let (key, inline) = name
                .split_once('=')
                .map_or((name, None), |(k, v)| (k, Some(v)));
            let value = if strings.contains(&key) {
                match inline {
                    Some(s) => s.to_owned(),
                    None => iter
                        .next()
                        .filter(|v| !v.starts_with('-'))
                        .with_context(|| format!("Option --{key} requires a value."))?
                        .clone(),
                }
            } else {
                ensure!(
                    flags.contains(&key) && inline.is_none(),
                    "Unknown or invalid option. Run goverun --help."
                );
                String::new()
            };
            if unique {
                ensure!(
                    !args.has(key) && (!strings.contains(&key) || !value.is_empty()),
                    "Invalid option."
                );
            }
            args.options.insert(key.to_owned(), value);
        }
        Ok(args)
    }

    pub fn has(&self, key: &str) -> bool {
        self.options.contains_key(key)
    }
    pub fn get(&self, key: &str) -> Option<&str> {
        self.options.get(key).map(String::as_str)
    }
}
