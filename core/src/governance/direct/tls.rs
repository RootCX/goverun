//! Only the tenant's application CA is trusted on this socket. No REST router is mounted here.
use super::{Peer, dispatch};
use crate::routes::SharedRuntime;
use axum::{
    Extension, Router,
    routing::{get, post},
};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use std::{io, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::Semaphore, time::timeout};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        self, RootCertStore, ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    },
};

fn acceptor() -> io::Result<TlsAcceptor> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter("/direct/ca.crt").map_err(io::Error::other)? {
        roots
            .add(cert.map_err(io::Error::other)?)
            .map_err(io::Error::other)?;
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots),
        provider.clone(),
    )
    .build()
    .map_err(io::Error::other)?;
    let certs = CertificateDer::pem_file_iter("/direct/tls.crt")
        .map_err(io::Error::other)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    let key = PrivateKeyDer::from_pem_file("/direct/tls.key").map_err(io::Error::other)?;
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_client_cert_verifier(verifier)
        .with_single_cert(certs, key)
        .map_err(io::Error::other)?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

fn identity(cert: &CertificateDer<'_>) -> Option<String> {
    let leaf = webpki::EndEntityCert::try_from(cert).ok()?;
    let mut names = leaf.valid_dns_names();
    let name = names.next()?.strip_suffix(".direct.rootcx.internal")?;
    if names.next().is_some()
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    Some(name.replace('-', "_"))
}

pub(crate) async fn serve(rt: SharedRuntime) -> io::Result<()> {
    let tls = acceptor()?;
    let router = Router::new()
        .route("/v1/files/{target}", get(dispatch))
        .route("/v1/tools/{target}", post(dispatch))
        .route("/v1/agents/{target}", post(dispatch))
        .route("/v1/workflows/{target}", post(dispatch))
        .with_state(rt);
    let listener = TcpListener::bind("0.0.0.0:9443").await?;
    let connections = Arc::new(Semaphore::new(512));
    loop {
        let (socket, _) = listener.accept().await?;
        let Ok(slot) = connections.clone().try_acquire_owned() else {
            continue;
        };
        let tls = tls.clone();
        let router = router.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let Ok(Ok(stream)) = timeout(Duration::from_secs(3), tls.accept(socket)).await else {
                return;
            };
            let Some(name) = stream
                .get_ref()
                .1
                .peer_certificates()
                .and_then(|chain| chain.first())
                .and_then(identity)
            else {
                return;
            };
            let service = TowerToHyperService::new(router.layer(Extension(Peer(name))));
            let mut http = hyper::server::conn::http1::Builder::new();
            http.timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(12))
                .max_buf_size(32768);
            // Bound idle and slow clients, also during certificate rotation.
            let _ = timeout(
                Duration::from_secs(90),
                http.serve_connection(TokioIo::new(stream), service),
            )
            .await;
        });
    }
}
