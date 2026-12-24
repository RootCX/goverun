//! One dedicated PostgreSQL session per Core. Losing that session invalidates
//! this replica's grants. Only the lock holder may lease queue messages.
use sqlx::{PgConnection, PgPool};
use std::sync::Mutex;
use uuid::Uuid;

static OWNER: Mutex<Option<Uuid>> = Mutex::new(None);

pub(crate) fn enabled() -> bool {
    std::env::var("GOVERUN_REPLICATED_CORE").as_deref() == Ok("1")
}

pub(crate) fn owner() -> Option<Uuid> {
    *OWNER.lock().ok()?
}

pub(crate) fn issuer() -> Result<Option<Uuid>, crate::api_error::ApiError> {
    if !enabled() { return Ok(None); }
    owner().map(Some).ok_or_else(|| crate::api_error::ApiError::Unavailable("replica is starting".into()))
}

pub(crate) struct Session {
    pub db: PgConnection,
    id: Uuid,
    leader: bool,
}

impl Session {
    pub async fn open(pool: &PgPool) -> Result<Self, sqlx::Error> {
        // Session locks and application_name must never escape into the pool.
        let mut db = pool.acquire().await?.detach();
        let id = Uuid::new_v4();
        sqlx::query("SELECT set_config('application_name',$1,false)")
            .bind(format!("goverun-{id}"))
            .execute(&mut db)
            .await?;
        *OWNER.lock().unwrap() = Some(id);
        Ok(Self {
            db,
            id,
            leader: false,
        })
    }

    pub async fn elected(&mut self) -> Result<bool, sqlx::Error> {
        if !self.leader {
            self.leader = sqlx::query_scalar(
                "SELECT pg_try_advisory_lock(hashtextextended('goverun.scheduler',0))",
            )
            .fetch_one(&mut self.db)
            .await?;
            if self.leader {
                tracing::info!("scheduler leadership acquired");
            }
        }
        Ok(self.leader)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let mut current = OWNER.lock().unwrap();
        if *current == Some(self.id) {
            *current = None;
        }
    }
}

/// Check the live primary as well as the chart, including when PostgreSQL
/// is managed outside this release.
pub(crate) async fn check_capacity(pool: &PgPool) -> Result<(), crate::RuntimeError> {
    let Some(raw) = std::env::var_os("GOVERUN_MIN_PG_CONNECTIONS") else {
        return Ok(());
    };
    let required = raw
        .to_str()
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| crate::RuntimeError::Config("Invalid GOVERUN_MIN_PG_CONNECTIONS".into()))?;
    let actual: i32 = sqlx::query_scalar("SELECT current_setting('max_connections')::integer")
        .fetch_one(pool)
        .await
        .map_err(crate::RuntimeError::Database)?;
    if i64::from(actual) < i64::from(required) {
        return Err(crate::RuntimeError::Config(format!(
            "PostgreSQL max_connections is {actual}, need at least {required} for Core autoscaling"
        )));
    }
    Ok(())
}
