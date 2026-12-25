use axum::{
    Router,
    http::{HeaderMap, StatusCode},
};
use tokio::net::TcpListener;

async fn hello(headers: HeaderMap) -> Result<String, StatusCode> {
    let email = headers
        .get("x-goverun-email")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .ok_or(StatusCode::FORBIDDEN)?;
    Ok(format!("Hello, {email}!\n"))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let app = Router::new().fallback(hello);
    axum::serve(TcpListener::bind("0.0.0.0:8080").await?, app).await
}
