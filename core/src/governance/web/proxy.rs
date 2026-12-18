use super::session::Principal;
use super::*;
use futures::{StreamExt, stream};
use tokio::time::{sleep, timeout};

const UPLOAD_LIMIT: u64 = 64 * 1024 * 1024;

async fn withdrawn(pool: &PgPool, actor: &Principal) -> StatusCode {
    loop {
        sleep(Duration::from_secs(1)).await;
        match timeout(Duration::from_secs(2), actor.check_live(pool)).await {
            Ok(Ok(())) => continue,
            Ok(Err(status)) => return status,
            Err(_) => return StatusCode::SERVICE_UNAVAILABLE,
        }
    }
}

fn interruption(status: StatusCode) -> &'static str {
    if status == StatusCode::FORBIDDEN {
        "revoked"
    } else {
        "interrupted"
    }
}

pub(super) async fn forward(
    web: &Web,
    app: &str,
    mut req: Request,
    actor: Principal,
    cookie: Option<HeaderValue>,
    ws: bool,
    audit: &mut Option<Audit>,
) -> Result<Response, StatusCode> {
    let record = audit.as_mut().unwrap();
    let trace = record.trace;
    let host = req.headers()[header::HOST].clone();
    let origin = web.cfg.origin(app);
    let (client, base) = if web.cfg.secure {
        let (client, host) =
            super::super::native_ingress::upstream(&format!("pool_{app}"), &actor.address, true)
                .map_err(|_| StatusCode::BAD_GATEWAY)?;
        (client, format!("https://{host}:8443"))
    } else {
        (
            web.client.clone(),
            format!("http://web-{}:8080", app.replace('_', "-")),
        )
    };
    let path = req
        .uri()
        .path_and_query()
        .ok_or(StatusCode::BAD_REQUEST)?
        .as_str();
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.contains('\\')
        || req.uri().authority().is_some()
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let target =
        reqwest::Url::parse(&format!("{base}{path}")).map_err(|_| StatusCode::BAD_REQUEST)?;
    if target.path() != req.uri().path() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let length = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    if length.is_some_and(|n| n > UPLOAD_LIMIT) {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let body_present = !axum::body::HttpBody::is_end_stream(req.body());
    if ws && body_present {
        return Err(StatusCode::BAD_REQUEST);
    }
    let on_upgrade = ws.then(|| hyper::upgrade::on(&mut req));
    let (mut parts, body) = req.into_parts();
    headers::clean(&mut parts.headers, true, ws);
    parts.headers.insert(header::HOST, host.clone());
    if let Some(value) = cookie {
        parts.headers.insert(header::COOKIE, value);
    }
    let ticket = actor.ticket(&web.pool, trace).await?;
    let mut upstream = client
        .request(parts.method.clone(), target)
        .headers(parts.headers)
        .header("x-forwarded-host", host)
        .header(
            "x-forwarded-proto",
            if web.cfg.secure { "https" } else { "http" },
        )
        .header("x-goverun-user", actor.id.to_string())
        .header("x-goverun-email", &actor.email)
        .header("x-goverun-trace", trace.to_string())
        .header("x-goverun-ticket", &ticket)
        .header("x-rootcx-ticket", &ticket);
    if !ws {
        let route = format!(
            "{} {}",
            parts.method,
            parts.uri.path().trim_start_matches('/')
        );
        record.delegation = super::super::direct::issue(
            &web.pool,
            actor.installation,
            actor.id,
            app,
            &route,
            trace,
            None,
            actor.expires,
        )
        .await
        .map_err(|error| match error {
            crate::api_error::ApiError::Forbidden(_) => StatusCode::FORBIDDEN,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        })?;
        if let Some(lease) = &record.delegation {
            upstream = upstream.header("x-rootcx-delegation", &lease.token);
        }
    }
    if body_present {
        let mut size = 0;
        let upload = body.into_data_stream().map(move |chunk| {
            let bytes = chunk.map_err(io::Error::other)?;
            size += bytes.len() as u64;
            if size > UPLOAD_LIMIT {
                return Err(io::Error::other("upload too large"));
            }
            Ok(bytes)
        });
        upstream = upstream.body(reqwest::Body::wrap_stream(upload));
    }
    let response = tokio::select! {
        result=timeout(Duration::from_secs(60),upstream.send())=>result.map_err(|_|StatusCode::GATEWAY_TIMEOUT)?
            .map_err(|_|StatusCode::BAD_GATEWAY)?,
        status=withdrawn(&web.pool,&actor)=>return Err(status),
    };
    actor.check_live(&web.pool).await?;
    let status = response.status();
    let switched = status == StatusCode::SWITCHING_PROTOCOLS;
    let mut headers = response.headers().clone();
    if switched
        && (!ws
            || headers
                .get(header::UPGRADE)
                .is_none_or(|v| !v.as_bytes().eq_ignore_ascii_case(b"websocket"))
            || !headers.contains_key("sec-websocket-accept"))
    {
        return Err(StatusCode::BAD_GATEWAY);
    }
    headers::clean(&mut headers, false, switched);
    if let Some(location) = headers.get(header::LOCATION) {
        let location = location.to_str().map_err(|_| StatusCode::BAD_GATEWAY)?;
        let dest = reqwest::Url::parse(&origin)
            .and_then(|url| url.join(location))
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        if dest.origin().ascii_serialization() != origin
            || !dest.username().is_empty()
            || dest.password().is_some()
        {
            return Err(StatusCode::BAD_GATEWAY);
        }
    }
    let mut log = audit.take().unwrap();
    log.status = status;
    let mut output = Response::new(Body::empty());
    *output.status_mut() = status;
    *output.headers_mut() = headers;
    if switched {
        let client = on_upgrade.unwrap();
        tokio::spawn(async move {
            let tunnel = async {
                let mut downstream =
                    hyper_util::rt::TokioIo::new(client.await.map_err(io::Error::other)?);
                let mut upstream = response.upgrade().await.map_err(io::Error::other)?;
                tokio::io::copy_bidirectional(&mut downstream, &mut upstream).await
            };
            log.outcome = tokio::select! {
                result=tunnel=>if result.is_ok(){"complete"}else{"interrupted"},
                status=withdrawn(&log.pool,&actor)=>interruption(status),
            };
            drop(log);
        });
    } else if parts.method == Method::HEAD
        || matches!(status, StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED)
        || response.content_length() == Some(0)
    {
        log.outcome = "complete";
    } else {
        let pool = web.pool.clone();
        let revoked = Box::pin(async move { withdrawn(&pool, &actor).await });
        let remaining = response.content_length();
        let state = (response.bytes_stream(), revoked, log, remaining);
        *output.body_mut() = Body::from_stream(stream::unfold(
            state,
            |(mut stream, mut revoked, mut log, mut remaining)| async move {
                let chunk = tokio::select! {
                    biased;
                    status=&mut revoked=>{log.outcome=interruption(status);Err(io::Error::other("stream authorization ended"))},
                    next=stream.next()=>match next{
                        Some(chunk)=>chunk.map_err(io::Error::other),
                        None=>{log.outcome="complete";drop(log);return None}
                    }
                };
                // Hyper can finish a fixed-size response without polling for EOF.
                if let (Ok(data), Some(left)) = (&chunk, remaining.as_mut()) {
                    *left = left.saturating_sub(data.len() as u64);
                    if *left == 0 {
                        log.outcome = "complete";
                    }
                }
                Some((chunk, (stream, revoked, log, remaining)))
            },
        ));
    }
    Ok(output)
}
