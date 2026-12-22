//! Bound the total number of callers separately from running agent chains.
//! Queue entries own no database connection or delegated authority.
use std::{sync::OnceLock, time::Duration};

use serde::Deserialize;
use tokio::{
    sync::{Semaphore, SemaphorePermit},
    time::{Instant, timeout},
};

use crate::RuntimeError;

pub(super) static ADMISSION: OnceLock<Admission> = OnceLock::new();
const EXECUTION_LIMIT: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct Limits {
    max_in_flight: u32,
    concurrency: u32,
    queue_timeout_seconds: u64,
    timeout_seconds: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_in_flight: 128,
            concurrency: 32,
            queue_timeout_seconds: 8,
            timeout_seconds: 60,
        }
    }
}

pub(super) struct Admission {
    limits: Limits,
    admitted: Semaphore,
    slots: Semaphore,
}

impl Admission {
    fn parse(raw: &str) -> Option<Self> {
        let limits: Limits = serde_json::from_str(raw).ok()?;
        if !(1..=1024).contains(&limits.max_in_flight)
            || !(1..=limits.max_in_flight.min(128)).contains(&limits.concurrency)
            || !(1..=300).contains(&limits.timeout_seconds)
            || limits.queue_timeout_seconds >= limits.timeout_seconds
        {
            return None;
        }
        Some(Self {
            admitted: Semaphore::new(limits.max_in_flight as usize),
            slots: Semaphore::new(limits.concurrency as usize),
            limits,
        })
    }

    pub(super) fn install() -> Result<(), RuntimeError> {
        let raw = std::env::var_os("GOVERUN_MCP_LIMITS").unwrap_or_else(|| "{}".into());
        let admission = raw
            .to_str()
            .and_then(Self::parse)
            .ok_or_else(|| RuntimeError::Config("Invalid GOVERUN_MCP_LIMITS".into()))?;
        let _ = ADMISSION.set(admission);
        Ok(())
    }

    pub(super) async fn enter(
        &self,
    ) -> Option<(SemaphorePermit<'_>, SemaphorePermit<'_>, Instant)> {
        let total = Instant::now() + Duration::from_secs(self.limits.timeout_seconds);
        let admitted = self.admitted.try_acquire().ok()?;
        let slot = if self.limits.queue_timeout_seconds == 0 {
            self.slots.try_acquire().ok()?
        } else {
            timeout(
                Duration::from_secs(self.limits.queue_timeout_seconds),
                self.slots.acquire(),
            )
            .await
            .ok()?
            .ok()?
        };
        // Extending queue time must never extend an agent's execution budget.
        Some((admitted, slot, total.min(Instant::now() + EXECUTION_LIMIT)))
    }

    pub(super) async fn drain(&self) {
        // A waiter for all permits blocks new admissions while existing callers finish.
        let _permits = timeout(
            Duration::from_secs(self.limits.timeout_seconds),
            self.admitted.acquire_many(self.limits.max_in_flight),
        )
        .await;
        self.admitted.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_limits() {
        for raw in [
            r#"{"unknown":1}"#,
            r#"{"maxInFlight":1025}"#,
            r#"{"concurrency":0}"#,
            r#"{"concurrency":129}"#,
            r#"{"maxInFlight":2,"concurrency":3}"#,
            r#"{"timeoutSeconds":301}"#,
            r#"{"queueTimeoutSeconds":60}"#,
        ] {
            assert!(Admission::parse(raw).is_none(), "{raw}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn wait_consumes_the_task_budget_and_can_be_disabled() {
        let a = Admission::parse(r#"{"concurrency":1,"timeoutSeconds":10}"#).unwrap();
        let first = a.enter().await.unwrap();
        let start = Instant::now();
        let release = async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(first);
        };
        let (second, ()) = tokio::join!(biased; a.enter(), release);
        let (_, _, deadline) = second.unwrap();
        assert_eq!(deadline, start + Duration::from_secs(10));

        let a = Admission::parse(r#"{"concurrency":1,"queueTimeoutSeconds":0}"#).unwrap();
        let _first = a.enter().await.unwrap();
        let start = Instant::now();
        assert!(a.enter().await.is_none());
        assert_eq!(Instant::now(), start);
    }

    #[tokio::test(start_paused = true)]
    async fn bounds_wait_and_releases_permits_on_cancellation() {
        let a = Admission::parse(r#"{"maxInFlight":2,"concurrency":1}"#).unwrap();
        let first = a.enter().await.unwrap();
        let mut queued = Box::pin(a.enter());
        tokio::select! { biased; _ = &mut queued => panic!(), _ = tokio::task::yield_now() => () }
        assert!(a.enter().await.is_none());
        drop(queued);
        assert_eq!(a.admitted.available_permits(), 1);
        let wait = Instant::now();
        assert!(a.enter().await.is_none());
        assert_eq!(wait.elapsed(), Duration::from_secs(8));
        drop(first);
        assert!(a.enter().await.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn drain_finishes_waiters_and_closes_admission() {
        let a =
            Admission::parse(r#"{"maxInFlight":3,"concurrency":1,"timeoutSeconds":180}"#).unwrap();
        let first = a.enter().await.unwrap();
        let queued = async {
            let (_, _, deadline) = a.enter().await.unwrap();
            assert!(deadline <= Instant::now() + EXECUTION_LIMIT);
        };
        let release = async {
            tokio::task::yield_now().await;
            assert!(a.enter().await.is_none());
            drop(first);
        };
        tokio::join!(biased; queued, a.drain(), release);
        assert!(a.enter().await.is_none());
    }
}
