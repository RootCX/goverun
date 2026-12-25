//! Serve the same page for every visitor. Only the authenticated request to
//! /tasks returns the visitor's email and rows.
use super::{App, Failure, Task, identity};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, header},
    response::Html,
    routing::get,
};
use serde::Serialize;
use std::sync::Arc;

#[derive(Serialize)]
struct List {
    email: String,
    rows: Vec<Task>,
}

async fn list(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Json<List>, Failure> {
    let email = identity(&headers, "x-goverun-email")?.to_owned();
    let rows = app.tasks(&headers, None).await?;
    Ok(Json(List { email, rows }))
}

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/", get(|| async { Html(include_str!("index.html")) }))
        .route("/tasks", get(list))
        .route(
            "/style.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("style.css"),
                )
            }),
        )
        .route(
            "/browser.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("browser.js"),
                )
            }),
        )
}
