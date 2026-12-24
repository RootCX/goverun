mod page;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use std::{env, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::Semaphore};
use tokio_postgres::{Config, NoTls, Row, error::SqlState};

struct App {
    id: String,
    database: Config,
    slots: Semaphore,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Change {
    Add { title: String },
    Toggle { id: String, done: bool },
}

#[derive(Serialize)]
struct Task {
    id: String,
    title: String,
    done: bool,
}

impl From<Row> for Task {
    fn from(row: Row) -> Self {
        Self {
            id: row.get("id"),
            title: row.get("title"),
            done: row.get("done"),
        }
    }
}

struct Failure(StatusCode, &'static str);
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, self.1).into_response()
    }
}

impl From<tokio_postgres::Error> for Failure {
    fn from(error: tokio_postgres::Error) -> Self {
        if error.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE) {
            Self(
                StatusCode::FORBIDDEN,
                "Permission denied. Your role doesn’t allow this action.",
            )
        } else {
            Self(
                StatusCode::SERVICE_UNAVAILABLE,
                "Couldn’t load or save tasks. Refresh and try again.",
            )
        }
    }
}

fn identity<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str, Failure> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .ok_or(Failure(
            StatusCode::FORBIDDEN,
            "Open the app through Goverun.",
        ))
}

impl App {
    async fn tasks(
        &self,
        headers: &HeaderMap,
        change: Option<Change>,
    ) -> Result<Vec<Task>, Failure> {
        let ticket = identity(headers, "x-goverun-ticket")?;
        let owner = identity(headers, "x-goverun-user")?;
        let _slot = self.slots.acquire().await.expect("semaphore stays open");
        // The local SQL connector pools connections. Bind each HTTP request
        // inside its own transaction before reading or changing any rows.
        let (mut client, connection) = self.database.connect(NoTls).await?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let tx = client.transaction().await?;
        tx.execute("select pooled.bind($1)", &[&ticket]).await?;
        let table = format!(r#""{}".tasks"#, self.id);
        let rows = match change {
            None => {
                tx.query(
                    &format!("select id::text, title, done from {table} order by title, id"),
                    &[],
                )
                .await?
            }
            Some(Change::Add { title }) => {
                let title = title.trim();
                if !(1..=140).contains(&title.encode_utf16().count()) {
                    return Err(Failure(
                        StatusCode::BAD_REQUEST,
                        "Use a task title of 1 to 140 characters.",
                    ));
                }
                tx.query(
                    &format!(
                        "insert into {table} (title,owner_id,done)
                    values ($1,$2::text::uuid,false) returning id::text,title,done"
                    ),
                    &[&title, &owner],
                )
                .await?
            }
            Some(Change::Toggle { id, done }) => {
                // PostgreSQL applies the signed-in employee's row policy.
                tx.query(
                    &format!(
                        "update {table} set done=$1 where id=$2::text::uuid
                    returning id::text,title,done"
                    ),
                    &[&done, &id],
                )
                .await?
            }
        };
        tx.commit().await?;
        Ok(rows.into_iter().map(Task::from).collect())
    }
}

async fn index(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Response, Failure> {
    let email = identity(&headers, "x-goverun-email")?;
    let rows = app.tasks(&headers, None).await?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Html(page::render(&app.id, email, &rows)),
    )
        .into_response())
}

async fn save(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(change): Json<Change>,
) -> Result<Json<Task>, Failure> {
    app.tasks(&headers, Some(change))
        .await?
        .pop()
        .map(Json)
        .ok_or(Failure(
            StatusCode::NOT_FOUND,
            "Task missing or access denied.",
        ))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let id = env::var("GOVERUN_APP")?;
    if !(1..=41).contains(&id.len())
        || !id.as_bytes()[0].is_ascii_lowercase()
        || !id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    {
        return Err("Invalid app ID.".into());
    }
    let mut database: Config = env::var("DATABASE_URL")?.parse()?;
    database.connect_timeout(Duration::from_secs(5));
    let router = Router::new()
        .route("/", get(index))
        .route("/tasks", post(save))
        .layer(DefaultBodyLimit::max(4096))
        .with_state(Arc::new(App {
            id,
            database,
            slots: Semaphore::new(8),
        }));
    axum::serve(TcpListener::bind("0.0.0.0:8080").await?, router).await?;
    Ok(())
}
