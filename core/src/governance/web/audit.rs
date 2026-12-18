use super::*;
use tokio::sync::OwnedSemaphorePermit;

pub(super) struct Audit {
    pub pool: PgPool,
    pub trace: Uuid,
    pub status: StatusCode,
    pub outcome: &'static str,
    pub global: Option<OwnedSemaphorePermit>,
    pub slot: Option<OwnedSemaphorePermit>,
    pub delegation: Option<super::super::direct::Lease>,
}

impl Audit {
    pub async fn start(
        pool: &PgPool,
        app: &str,
        method: &Method,
        path: &str,
    ) -> Result<Self, StatusCode> {
        let trace = Uuid::new_v4();
        let route = match path {
            "/.goverun/login" => "web.login",
            "/.goverun/logout" => "web.logout",
            _ => "web",
        };
        sqlx::query(
            "INSERT INTO pooled.http_audit(trace,verb,route,source_app,issuer) VALUES($1,$2,$3,$4,$5)",
        )
        .bind(trace)
        .bind(super::super::request_audit::verb(method))
        .bind(route)
        .bind(app)
        .bind(crate::replica::owner())
        .execute(pool)
        .await
        .map_err(unavailable)?;
        Ok(Self {
            pool: pool.clone(),
            trace,
            status: StatusCode::from_u16(499).unwrap(),
            outcome: "interrupted",
            global: None,
            slot: None,
            delegation: None,
        })
    }
    pub fn finish(&mut self, status: StatusCode, outcome: &'static str) {
        self.status = status;
        self.outcome = outcome;
    }
}

impl Drop for Audit {
    fn drop(&mut self) {
        let (pool, trace, status, outcome) =
            (self.pool.clone(), self.trace, self.status, self.outcome);
        tokio::spawn(async move {
            if let Err(e)=sqlx::query("UPDATE pooled.http_audit SET status=$2,outcome=$3,finished_at=clock_timestamp() WHERE trace=$1 AND finished_at IS NULL")
                .bind(trace).bind(status.as_u16() as i32).bind(outcome).execute(&pool).await{
                tracing::error!(%trace,%e,"web audit completion failed");
            }
            // Never wait behind a running ORM transaction on the control pool.
            if let Err(e) = sqlx::query(
                "WITH expired AS (DELETE FROM pooled.web_tickets WHERE trace=$1)
                DELETE FROM pooled.requests WHERE digest IN
                (SELECT digest FROM pooled.requests WHERE trace=$1 FOR UPDATE SKIP LOCKED)",
            )
            .bind(trace)
            .execute(&pool)
            .await
            {
                tracing::error!(%trace,%e,"web ticket cleanup failed");
            }
        });
    }
}
