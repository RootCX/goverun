use super::random;
use crate::prompts::{ask, required};
use anyhow::Result;
use console::Term;
use data_encoding::BASE32_NOPAD;
use qrcodegen::{QrCode, QrCodeEcc};
use serde_json::{Value, json};
use std::env;

fn qr(email: &str, secret: &str) -> Option<String> {
    if env::var("TERM").as_deref() == Ok("dumb")
        || env::var_os("NO_COLOR").is_some()
        || email.encode_utf16().count() > 254
    {
        return None;
    }
    let label = url::form_urlencoded::byte_serialize(email.to_lowercase().as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    let uri = format!("otpauth://totp/Goverun:{label}?secret={secret}&issuer=Goverun");
    let qr = QrCode::encode_text(&uri, QrCodeEcc::Low).ok()?;
    let (rows, cols) = Term::stderr().size_checked().unwrap_or((40, 80));
    let end = qr.size() + 4;
    if end + 4 >= cols as i32 || (end + 5) / 2 >= rows as i32 {
        return None;
    }
    let mut out = String::new();
    for y in (-4..end).step_by(2) {
        out.push_str("\x1b[97;40m");
        for x in -4..end {
            out.push(match (qr.get_module(x, y), qr.get_module(x, y + 1)) {
                (true, true) => ' ',
                (true, false) => '▄',
                (false, true) => '▀',
                (false, false) => '█',
            });
        }
        out.push_str("\x1b[0m\n");
    }
    Some(out)
}

fn code(email: &str, key: &[u8]) -> Result<String> {
    let secret = BASE32_NOPAD.encode(key);
    eprintln!(
        "\nSet up two-factor authentication\nOpen an app like Google Authenticator on your phone and tap +."
    );
    let image = qr(email, &secret);
    if let Some(image) = &image {
        eprintln!("Choose \"Scan a QR code\" and scan below. Keep this code private.\n\n{image}")
    }
    let mut manual = image.is_none();
    let show = || {
        eprintln!(
            "Choose \"Enter a setup key\" and select \"Time based\".\nAccount name: Goverun\nPrivate setup key: {secret}\n"
        )
    };
    if manual {
        show()
    }
    loop {
        let prompt = if manual {
            "6-digit code from your app"
        } else {
            "6-digit code from your app (Enter for manual setup)"
        };
        let answer = ask(prompt, true)?.split_whitespace().collect::<String>();
        if answer.len() == 6 && answer.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(answer);
        }
        if !manual && answer.is_empty() {
            manual = true;
            show()
        } else {
            eprintln!("Enter the 6 digits shown for Goverun in your authenticator app.")
        }
    }
}

pub fn credentials(
    action: &str,
    token: Option<&str>,
    lost: bool,
    passkey: bool,
    email: Option<&str>,
) -> Result<Value> {
    let bootstrap = action == "bootstrap";
    let mut data = json!({});
    if bootstrap {
        eprintln!();
        data["organization"] = required("Organization name")?.into();
    }
    let email = match email {
        Some(s) => s.to_string(),
        None => required(if bootstrap {
            "Administrator email"
        } else {
            "Email"
        })?,
    };
    data["email"] = json!(email);
    if action == "login" {
        data["password"] = ask("Password", true)?.into();
        data["code"] = ask("Authenticator code", true)?.into();
        return Ok(data);
    }
    if action == "recover" {
        data["recovery"] = ask("Recovery code", true)?.into();
        if lost {
            data["currentPassword"] = ask("Current password", true)?.into()
        } else {
            data["currentCode"] = ask("Current authenticator code", true)?.into()
        }
    } else {
        data["token"] = match token {
            Some(s) => s.to_string(),
            None => ask(
                if bootstrap {
                    "Installation key"
                } else {
                    "Invitation code"
                },
                true,
            )?,
        }
        .into();
    }
    if passkey {
        return Ok(data);
    }
    loop {
        let password = ask("New password (8 characters minimum)", true)?;
        if password.len() > 512 {
            eprintln!("Password is too long. Try a shorter one.")
        } else if password.chars().count() < 8 {
            eprintln!("Use at least 8 characters.")
        } else if password != ask("Confirm password", true)? {
            eprintln!("Passwords do not match. Try again.")
        } else {
            data["password"] = password.into();
            break;
        }
    }
    let key = random::<20>()?;
    data["seed"] = hex::encode(key).into();
    data["code"] = code(&email, &key)?.into();
    Ok(data)
}
