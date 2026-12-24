use anyhow::{Result, bail, ensure};
use std::{fs, time::Duration};
use tokio::{
    net::TcpStream,
    time::{sleep, timeout},
};

// Startup runs in the app's network namespace. A successful connect to
// loopback alone would also accept servers inaccessible from the Core.
fn listening(proc_net: &str) -> bool {
    proc_net.lines().any(|row| {
        let mut fields = row.split_ascii_whitespace();
        let Some(address) = fields.nth(1) else {
            return false;
        };
        matches!(
            address,
            "00000000:1F90" | "00000000000000000000000000000000:1F90"
        ) && fields.nth(1) == Some("0A")
    })
}

pub async fn run(args: &[String]) -> Result<()> {
    let host = match args {
        [] => None,
        [app] => {
            ensure!(
                regex::Regex::new(r"^[a-z][a-z0-9_]{0,30}$")?.is_match(app),
                "Invalid app."
            );
            Some(format!("web-{}:8080", app.replace('_', "-")))
        }
        _ => bail!("Invalid probe."),
    };
    for _ in 0..60 {
        let ready = if let Some(host) = &host {
            timeout(Duration::from_millis(450), TcpStream::connect(host))
                .await
                .is_ok_and(|r| r.is_ok())
        } else {
            ["/proc/net/tcp", "/proc/net/tcp6"]
                .iter()
                .any(|file| fs::read_to_string(file).is_ok_and(|s| listening(&s)))
        };
        if ready {
            return Ok(());
        }
        sleep(Duration::from_millis(500)).await;
    }
    bail!("Expected the app to listen on 0.0.0.0:8080.")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_listeners_on_all_addresses_and_port_8080_count() {
        for address in ["00000000:1F90", "00000000000000000000000000000000:1F90"] {
            assert!(listening(&format!(
                "sl local_address rem_address st\n 0: {address} 00000000:0000 0A 0:0"
            )));
            assert!(!listening(&format!(" 0: {address} 00000000:0000 01")));
        }
        for address in [
            "0100007F:1F90",
            "00000000:0050",
            "00000000000000000000000001000000:1F90",
        ] {
            assert!(!listening(&format!("0: {address} 00000000:0000 0A")));
        }
    }
}
