use anyhow::{Result, ensure};
use console::Term;
use std::{
    env,
    io::{self, IsTerminal, Write},
};

pub fn interactive() -> bool {
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && io::stderr().is_terminal()
        && env::var("TERM").as_deref() != Ok("dumb")
        && env::var_os("CI").is_none_or(|v| v.is_empty())
}

pub fn ask(label: &str, hidden: bool) -> Result<String> {
    ensure!(
        io::stdin().is_terminal() && io::stderr().is_terminal(),
        "Run this command in an interactive terminal or supply the enrollment JSON with --stdin."
    );
    let hint = if hidden { " [hidden]" } else { "" };
    eprint!("? {label}{hint}: ");
    io::stderr().flush()?;
    if hidden {
        return Ok(Term::stderr().read_secure_line()?);
    }
    let mut line = String::new();
    ensure!(io::stdin().read_line(&mut line)? > 0, "Input closed.");
    Ok(line.trim().into())
}

pub fn required(label: &str) -> Result<String> {
    loop {
        let reply = ask(label, false)?;
        if !reply.is_empty() {
            return Ok(reply);
        }
    }
}

pub struct PrivateScreen;
impl PrivateScreen {
    pub fn enter() -> Self {
        eprint!("\x1b[?1049h");
        Self
    }
}
impl Drop for PrivateScreen {
    fn drop(&mut self) {
        eprint!("\x1b[?1049l")
    }
}

pub fn with_default(label: &str, default: &str) -> Result<String> {
    if default.is_empty() {
        return ask(label, false);
    }
    let input = ask(&format!("{label} [{default}]"), false)?;
    Ok(if input.is_empty() {
        default.into()
    } else {
        input
    })
}

pub fn confirm(question: &str, default: bool) -> Result<bool> {
    let suffix = if default { "[Y/n]" } else { "[y/N]" };
    loop {
        let answer = ask(&format!("{question} {suffix}"), false)?;
        match answer.to_ascii_lowercase().as_str() {
            "" => return Ok(default),
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => eprintln!("Enter y or n."),
        }
    }
}

fn lines(text: &str, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() {
            if console::measure_text_width(&line) + console::measure_text_width(word) + 1 > width {
                rows.push(std::mem::take(&mut line));
            } else {
                line.push(' ')
            }
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        rows.push(line)
    }
    rows
}

pub fn choose(question: &str, choices: &[(&str, &str)]) -> Result<Option<usize>> {
    use console::{Key, style};
    ensure!(
        interactive() && !choices.is_empty(),
        "Use an interactive terminal to choose an option."
    );
    let term = Term::stderr();
    let (rows, columns) = term.size_checked().unwrap_or((24, 80));
    let width = usize::from(columns.saturating_sub(8)).max(12);
    let options: Vec<_> = choices
        .iter()
        .map(|(title, hint)| {
            let mut option = lines(title, width);
            option.extend(lines(hint, width));
            option
        })
        .collect();
    let height: usize = options.iter().map(Vec::len).sum();
    let spaced = height > options.len() && height + options.len() + 6 < usize::from(rows);
    let footer = if columns >= 40 {
        "↑ ↓ Move    Enter Select    Esc exit"
    } else {
        "↑ ↓  Enter  Esc"
    };
    let color = env::var_os("NO_COLOR").is_none();
    eprintln!("\n  {}\n", style(question).bold().force_styling(color));
    let mut selected = 0;
    loop {
        let mut display = String::new();
        for (i, option) in options.iter().enumerate() {
            if spaced && i != 0 {
                display.push('\n')
            }
            for (j, text) in option.iter().enumerate() {
                let row = if j == 0 {
                    let arrow = if selected == i { "❯" } else { " " };
                    let row = format!("  {arrow} {}  {text}", i + 1);
                    style(row)
                        .cyan()
                        .force_styling(color && i == selected)
                        .to_string()
                } else {
                    format!("       {}", style(text).dim().force_styling(color))
                };
                display.push_str(&row);
                display.push('\n');
            }
        }
        display.push_str(&format!(
            "\n  {}\n",
            style(footer).dim().force_styling(color)
        ));
        term.write_str(&display)?;
        term.flush()?;
        let key = term.read_key_raw()?;
        term.clear_last_lines(display.lines().count())?;
        match key {
            Key::ArrowUp => selected = (selected + choices.len() - 1) % choices.len(),
            Key::ArrowDown => selected = (selected + 1) % choices.len(),
            Key::Char(c @ '1'..='9') if (c as usize - '1' as usize) < choices.len() => {
                selected = c as usize - '1' as usize;
                break;
            }
            Key::Enter => break,
            Key::Escape | Key::CtrlC | Key::Char('q' | '\u{4}') => return Ok(None),
            _ => {}
        }
    }
    eprintln!("  › {}", choices[selected].0);
    Ok(Some(selected))
}
