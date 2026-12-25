use anyhow::{Context, Result, anyhow, bail, ensure};
use std::collections::BTreeMap;

#[derive(Default)]
pub struct Args {
    pub positional: Vec<String>,
    pub options: BTreeMap<String, String>,
}

// Only the console and local teardown have short options. In particular,
// the account commands require the explicit long form of --all.
const ALIASES: [(char, &str); 6] = [
    ('a', "all"),
    ('f', "follow"),
    ('v', "volumes"),
    ('y', "yes"),
    ('n', "tail"),
    ('n', "limit"),
];

fn option_label(key: &str) -> String {
    match ALIASES.iter().find(|(_, name)| *name == key) {
        Some((short, _)) => format!("-{short}, --{key}"),
        None => format!("--{key}"),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Standard,
    OptionsOnly,
    Unique,
}

fn unknown(name: &str, mode: Mode) -> anyhow::Error {
    // Never echo attached values, long inputs or terminal controls.
    if name.len() > 64 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return anyhow!("Unknown option. Run goverun --help.");
    }
    if mode != Mode::Standard {
        return anyhow!("Unknown option '{name}'");
    }
    anyhow!(
        "Unknown option '{name}'. To specify a positional argument starting with a '-', place it at the end of the command after '--', as in '-- \"{name}\""
    )
}

fn argument<'a>(key: &str, short: Option<char>, value: Option<&'a String>) -> Result<&'a str> {
    let value = value
        .with_context(|| format!("Option '{} <value>' argument missing", option_label(key)))?;
    if value.starts_with('-') && value != "-" {
        let (option, also) = match short {
            Some(c) => (format!("-{c}"), format!(" or '-{c}-XYZ'")),
            None => (format!("--{key}"), String::new()),
        };
        bail!(
            "Option '{option}' argument is ambiguous.\nDid you forget to specify the option argument for '{option}'?\nTo specify an option argument starting with a dash use '--{key}=-XYZ'{also}."
        );
    }
    Ok(value)
}

impl Args {
    pub fn parse(raw: &[String], strings: &[&str], flags: &[&str]) -> Result<Self> {
        Self::parse_inner(raw, strings, flags, Mode::Standard)
    }
    // The original application commands share an option vocabulary with
    // inspect. Recognize these fields for diagnostics, but never pass them
    // (especially a local sample path) on to a deployment.
    pub fn application(raw: &[String], strings: &[&str], flags: &[&str]) -> Result<Self> {
        let args = Self::parse(
            raw,
            &[strings, &["compose", "sample"]].concat(),
            &[flags, &["catalog"]].concat(),
        )?;
        if args.has("sample") || args.has("compose") || args.has("catalog") {
            ensure!(
                !args.has("local"),
                "Use goverun deploy --local without a server or remote options."
            );
            ensure!(
                !args.has("trial") && !args.has("probe"),
                "Run goverun check --trial [--app ID] [--probe PATH] from the app directory."
            );
            bail!("These options require goverun inspect.");
        }
        Ok(args)
    }

    pub fn options_only(raw: &[String], strings: &[&str], flags: &[&str]) -> Result<Self> {
        Self::parse_inner(raw, strings, flags, Mode::OptionsOnly)
    }
    pub fn unique(raw: &[String], strings: &[&str], flags: &[&str]) -> Result<Self> {
        Self::parse_inner(raw, strings, flags, Mode::Unique)
    }
    fn parse_inner(raw: &[String], strings: &[&str], flags: &[&str], mode: Mode) -> Result<Self> {
        let unique = mode == Mode::Unique;
        let mut args = Self::default();
        let mut iter = raw.iter();
        while let Some(arg) = iter.next() {
            if arg == "--" {
                args.positional.extend(iter.cloned());
                break;
            }
            if let Some(name) = arg.strip_prefix("--") {
                let (key, inline) = name
                    .split_once('=')
                    .map_or((name, None), |(k, v)| (k, Some(v)));
                let value = if strings.contains(&key) {
                    let value = match inline {
                        Some(s) => s,
                        None => argument(key, None, iter.next())?,
                    };
                    ensure!(!unique || !value.is_empty(), "Invalid option.");
                    value
                } else if flags.contains(&key) {
                    ensure!(
                        inline.is_none(),
                        "Option '{}' does not take an argument",
                        option_label(key)
                    );
                    ""
                } else {
                    return Err(unknown(&format!("--{key}"), mode));
                };
                ensure!(!unique || !args.has(key), "Invalid option.");
                args.options.insert(key.to_owned(), value.to_owned());
            } else if let Some(group) = arg.strip_prefix('-').filter(|s| !s.is_empty()) {
                ensure!(!unique, "Unknown option.");
                // A value-taking option consumes the rest of the group, or
                // the following argument if it is last (e.g. -fn5, -fn 5).
                let mut letters = group.chars();
                while let Some(c) = letters.next() {
                    let (_, key) = ALIASES
                        .into_iter()
                        .find(|(letter, name)| {
                            *letter == c && (flags.contains(name) || strings.contains(name))
                        })
                        .ok_or_else(|| unknown(&format!("-{c}"), mode))?;
                    if strings.contains(&key) {
                        let value = match letters.as_str() {
                            "" => argument(key, Some(c), iter.next())?,
                            rest => rest,
                        };
                        args.options.insert(key.into(), value.to_owned());
                        break;
                    }
                    args.options.insert(key.into(), String::new());
                }
            } else {
                args.positional.push(arg.clone());
            }
        }
        if mode == Mode::OptionsOnly
            && let Some(value) = args.positional.first()
        {
            // Keep the familiar diagnostic for app names without echoing arbitrary input.
            ensure!(
                crate::project::app_id(value, false).is_ok(),
                "This command does not take positional arguments"
            );
            bail!("Unexpected argument '{value}'. This command does not take positional arguments");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_options_are_scoped_and_stop_at_values_or_the_separator() {
        for raw in [vec!["-fn42"], vec!["-ffn", "42"], vec!["-f", "--tail=42"]] {
            let args = Args::parse(
                &raw.into_iter().map(String::from).collect::<Vec<_>>(),
                &["tail"],
                &["follow"],
            )
            .unwrap();
            assert!(args.has("follow"));
            assert_eq!(args.get("tail"), Some("42"));
        }
        let args =
            Args::parse(&["-n2f".into(), "--".into(), "-n4".into()], &["limit"], &[]).unwrap();
        assert_eq!(args.get("limit"), Some("2f"));
        assert_eq!(args.positional, ["-n4"]);
        for group in ["-vy", "-yv"] {
            let args = Args::parse(&[group.into()], &[], &["volumes", "yes"]).unwrap();
            assert!(args.has("volumes") && args.has("yes"));
        }
        assert!(Args::parse(&["-vxy".into()], &[], &["volumes", "yes"]).is_err());
        assert!(Args::unique(&["-a".into()], &[], &["all"]).is_err());
        assert!(Args::unique(&["--all".into(), "--all".into()], &[], &["all"]).is_err());
    }

    #[test]
    fn option_diagnostics_preserve_usage_without_printing_values() {
        let error = |arg: &str| {
            Args::parse(&[arg.into()], &["server", "tail"], &["follow"])
                .err()
                .unwrap()
                .to_string()
        };
        assert_eq!(
            error("--server"),
            "Option '--server <value>' argument missing"
        );
        assert_eq!(error("-n"), "Option '-n, --tail <value>' argument missing");
        assert_eq!(
            error("--follow=private"),
            "Option '-f, --follow' does not take an argument"
        );
        assert_eq!(
            Args::options_only(&["--bad=private".into()], &[], &[])
                .err()
                .unwrap()
                .to_string(),
            "Unknown option '--bad'"
        );
        assert!(error("--bad=private").starts_with("Unknown option '--bad'."));
        assert!(!error("--bad=private").contains("private"));
        assert!(!error("--bad\u{1b}[1m").contains('\u{1b}'));
    }
}
