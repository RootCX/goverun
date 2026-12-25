use super::{BEGIN, CATALOG};
use crate::{platform::capture, project::identifier};
use anyhow::{Context, Result, bail, ensure};
use percent_encoding::percent_decode_str;
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use serde_json::{Value, json};
use std::{collections::HashMap, env, fs, io, process::Command, time::Duration};
use tokio_postgres::{
    Config,
    config::{ChannelBinding, SslMode},
};
use tokio_postgres_rustls::MakeRustlsConnect;
use url::Url;

const SETTINGS: &str =
    "Invalid PostgreSQL connection settings. Check the URL and supported TLS options.";
const FAILED: &str = "Could not inspect the development database. Check the URL, certificate and catalog permissions.";
const OUTSIDE: &str = "PostgreSQL requires a verified TLS connection outside loopback. Check the certificate and hostname.";
const BINDING: &str =
    "The PostgreSQL client cannot enforce channel_binding=require. Inspection cancelled.";

pub fn read(url: &str, schema: &str) -> Result<Value> {
    ensure!(identifier(schema), "Invalid source schema.");
    ensure!(
        url.starts_with("postgres://") || url.starts_with("postgresql://"),
        "Set GOVERUN_DEV_DATABASE_URL to your migrated development or CI database, or use inspect --compose SERVICE --link."
    );
    // Do not put credentials in argv. Isolate certificate loading and database
    // defaults from the caller's environment, and bound DNS and query time.
    let mut cmd = Command::new(env::current_exe()?);
    cmd.arg("--internal-read-catalog").env_clear();
    #[cfg(windows)]
    if let Some(root) = env::var_os("SystemRoot") {
        cmd.env("SystemRoot", root);
    }
    let bytes = capture(
        &mut cmd,
        Some(serde_json::to_vec(&(url, schema))?),
        4 * 1024 * 1024,
        Duration::from_secs(20),
    )
    .context(FAILED)?;
    let result: Value = serde_json::from_slice(&bytes).context(FAILED)?;
    match result["error"].as_str() {
        Some("settings") => bail!(SETTINGS),
        Some("binding") => bail!(BINDING),
        Some("tls") => bail!(OUTSIDE),
        _ => result.get("catalog").cloned().context(FAILED),
    }
}

pub fn worker() -> Result<()> {
    let (url, schema): (String, String) =
        serde_json::from_reader(io::stdin().lock()).context(SETTINGS)?;
    ensure!(identifier(&schema), "Invalid source schema.");
    let reply = match connection(&url) {
        Ok((config, tls)) => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let catalog = runtime
                .block_on(query(config, tls, &schema))
                .context(FAILED)?;
            json!({"catalog":catalog})
        }
        Err(e) if e.to_string() == BINDING => json!({"error":"binding"}),
        Err(e) if e.to_string() == OUTSIDE => json!({"error":"tls"}),
        Err(_) => json!({"error":"settings"}),
    };
    serde_json::to_writer(io::stdout().lock(), &reply)?;
    Ok(())
}

pub fn loopback_link(text: &str) -> Result<&str> {
    let url = Url::parse(text).ok();
    ensure!(
        url.is_some_and(|u| matches!(u.scheme(), "postgres" | "postgresql")
            && matches!(u.host_str(), Some("127.0.0.1" | "[::1]"))),
        "Only link a development server on 127.0.0.1 or [::1]. For other hosts use GOVERUN_DEV_DATABASE_URL without --link."
    );
    Ok(text)
}

fn decode(text: &str) -> Result<String> {
    let s = percent_decode_str(text).decode_utf8()?;
    ensure!(!s.contains('\0'));
    Ok(s.into_owned())
}

fn connection(text: &str) -> Result<(Config, ClientConfig)> {
    let url = Url::parse(text)?;
    ensure!(matches!(url.scheme(), "postgres" | "postgresql") && url.fragment().is_none());
    let host = url
        .host_str()
        .context(SETTINGS)?
        .trim_start_matches('[')
        .trim_end_matches(']');
    let user = decode(url.username())?;
    let password = decode(url.password().unwrap_or_default())?;
    let db = decode(url.path().strip_prefix('/').context(SETTINGS)?)?;
    let port = url.port().unwrap_or(5432);
    ensure!(
        !host.is_empty() && !user.is_empty() && !db.is_empty() && !db.contains('/') && port != 0
    );
    let mut params = HashMap::new();
    for (key, value) in url.query_pairs() {
        ensure!(
            matches!(
                key.as_ref(),
                "sslmode" | "sslrootcert" | "sslcert" | "sslkey" | "channel_binding"
            ) && !value.is_empty()
                && params.insert(key, value).is_none()
        );
    }
    let param = |name: &str| params.get(name).map(|v| v.as_ref());
    let binding = match param("channel_binding") {
        Some("require") => bail!(BINDING),
        Some("disable") => ChannelBinding::Disable,
        Some("prefer") | None => ChannelBinding::Prefer,
        _ => bail!(SETTINGS),
    };
    let local = matches!(host, "127.0.0.1" | "::1" | "localhost");
    let ca = param("sslrootcert");
    let (cert, key) = (param("sslcert"), param("sslkey"));
    ensure!(cert.is_some() == key.is_some());
    let mode = match param("sslmode").unwrap_or("prefer") {
        "disable" if !local => bail!(OUTSIDE),
        "disable" if ca.is_none() && cert.is_none() => SslMode::Disable,
        "prefer" | "allow" if local && ca.is_none() && cert.is_none() => SslMode::Prefer,
        "prefer" | "allow" | "require" | "verify-full" | "verify-ca" => SslMode::Require,
        _ => bail!(SETTINGS),
    };
    let mut config = Config::new();
    config
        .host(host)
        .port(port)
        .user(user)
        .password(password)
        .dbname(db)
        .application_name("goverun-inspect")
        .connect_timeout(Duration::from_secs(5))
        .ssl_mode(mode)
        .channel_binding(binding);
    let mut roots = RootCertStore::empty();
    if let Some(file) = ca.filter(|c| *c != "system") {
        for entry in CertificateDer::pem_file_iter(file)? {
            roots.add(entry?)?;
        }
        ensure!(!roots.is_empty());
    } else if mode != SslMode::Disable {
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    }
    #[expect(
        deprecated,
        reason = "Use the same explicit ring provider as Core and reqwest 0.12"
    )]
    let provider = rustls::crypto::ring::default_provider();
    let builder = ClientConfig::builder_with_provider(provider.into())
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots);
    let tls = if let (Some(cert), Some(key)) = (cert, key) {
        let stat = fs::metadata(key)?;
        ensure!(stat.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let forbidden = if stat.uid() == 0 { 0o037 } else { 0o077 };
            ensure!(stat.mode() & forbidden == 0);
        }
        #[cfg(windows)]
        crate::windows::verify_windows(std::path::Path::new(key), true)?;
        let certs = CertificateDer::pem_file_iter(cert)?.collect::<Result<Vec<_>, _>>()?;
        builder.with_client_auth_cert(certs, PrivateKeyDer::from_pem_file(key)?)?
    } else {
        builder.with_no_client_auth()
    };
    Ok((config, tls))
}

async fn query(config: Config, tls: ClientConfig, schema: &str) -> Result<Value> {
    let (client, connection) = config.connect(MakeRustlsConnect::new(tls)).await?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client.batch_execute(BEGIN).await?;
    let row = client.query_one(CATALOG, &[&schema]).await?;
    let catalog: Value = row.try_get(0)?;
    client.batch_execute("COMMIT").await?;
    Ok(catalog)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_loopback_database_can_use_plaintext() {
        for (host, mode) in [
            ("127.0.0.1", SslMode::Prefer),
            ("[::1]", SslMode::Prefer),
            ("db.example.org", SslMode::Require),
        ] {
            let (cfg, _) = connection(&format!("postgresql://dev:pass%3Dword@{host}/app")).unwrap();
            assert_eq!(cfg.get_ssl_mode(), mode);
            assert_eq!(cfg.get_password(), Some(&b"pass=word"[..]));
        }
        for suffix in [
            "db.example.org/app?sslmode=disable",
            "127.0.0.1/app?channel_binding=require",
            "127.0.0.1/app?sslmode=require&sslmode=disable",
            "127.0.0.1/app?sslmode=no-verify",
            "127.0.0.1/app?options=test",
            "127.0.0.1/app?sslcert=missing",
        ] {
            assert!(connection(&format!("postgresql://dev:test@{suffix}")).is_err());
        }
    }
}
