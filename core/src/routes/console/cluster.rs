//! Optional, namespace-bound Kubernetes reads. Never accept a resource URL,
//! namespace, container name or credentials from the user.
use crate::api_error::ApiError;
use reqwest::{Certificate, Client, redirect::Policy};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};

// Bound expensive API reads per Core replica, including concurrent log followers.
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);

pub(super) fn namespace() -> Option<String> {
    std::env::var("GOVERUN_CLUSTER_NAMESPACE").ok()
}
fn unavailable() -> ApiError {
    ApiError::Unavailable("Kubernetes console unavailable".into())
}

#[derive(Serialize)]
pub(super) struct Deployment {
    desired: u64,
    ready: u64,
    updated: u64,
    current: bool,
    pub sql: bool,
    #[serde(skip)]
    uid: String,
    #[serde(skip)]
    rollout: String,
}

impl Deployment {
    pub fn status(&self, registered: bool) -> &'static str {
        if self.desired == 0 && self.ready == 0 && self.current {
            "stopped"
        } else if !registered {
            "unregistered"
        } else if self.current
            && self.desired > 0
            && self.ready == self.desired
            && self.updated == self.desired
        {
            "running"
        } else {
            "degraded"
        }
    }
}

struct Cluster {
    client: Client,
    ns: String,
}

impl Cluster {
    async fn new(ns: String) -> Result<Self, ApiError> {
        let pem = tokio::fs::read("/var/run/goverun-cluster/ca.crt")
            .await
            .map_err(|_| unavailable())?;
        let mut builder = Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(Policy::none())
            .tls_built_in_root_certs(false)
            .timeout(Duration::from_secs(4));
        for cert in Certificate::from_pem_bundle(&pem).map_err(|_| unavailable())? {
            builder = builder.add_root_certificate(cert);
        }
        Ok(Self {
            client: builder.build().map_err(|_| unavailable())?,
            ns,
        })
    }

    async fn get(
        &self,
        resource: &str,
        params: &[(&str, &str)],
        limit: usize,
    ) -> Result<Vec<u8>, ApiError> {
        let api = if resource.starts_with("pods") {
            "api/v1"
        } else {
            "apis/apps/v1"
        };
        let url = format!(
            "https://kubernetes.default.svc/{api}/namespaces/{}/{resource}",
            self.ns
        );
        let token = tokio::fs::read_to_string("/var/run/goverun-cluster/token")
            .await
            .map_err(|_| unavailable())?;
        let mut req = self.client.get(url).bearer_auth(token.trim()).query(params);
        if matches!(resource, "pods" | "replicasets") {
            req = req.header(
                "Accept",
                "application/json;as=PartialObjectMetadataList;g=meta.k8s.io;v=v1",
            );
        }
        let mut res = req.send().await.map_err(|_| unavailable())?;
        if !res.status().is_success() {
            return Err(unavailable());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|_| unavailable())? {
            if bytes.len() + chunk.len() > limit {
                return Err(unavailable());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    async fn list(&self, resource: &str, selector: &str, cursor: &str) -> Result<Value, ApiError> {
        let bytes = self
            .get(
                resource,
                &[
                    ("labelSelector", selector),
                    ("limit", "100"),
                    ("continue", cursor),
                ],
                8 * 1024 * 1024,
            )
            .await?;
        let page: Value = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
        if !page["items"].is_array() {
            return Err(unavailable());
        }
        Ok(page)
    }

    async fn deployments(
        &self,
        app: Option<&str>,
    ) -> Result<BTreeMap<String, Deployment>, ApiError> {
        let mut result = BTreeMap::new();
        let selector = app
            .map(|a| format!("rootcx.io/workload={a}"))
            .unwrap_or_else(|| "rootcx.io/workload".into());
        let mut cursor = String::new();
        loop {
            let page = self.list("deployments", &selector, &cursor).await?;
            for d in page["items"].as_array().ok_or_else(unavailable)? {
                let meta = &d["metadata"];
                let Some(id) = meta["labels"]["rootcx.io/workload"].as_str() else {
                    continue;
                };
                let labels = &d["spec"]["template"]["metadata"]["labels"];
                if meta["name"] != format!("rx-{}", id.replace('_', "-"))
                    || labels["component"] != "application"
                    || labels["execution"] != format!("{id}-pool")
                    || !meta["deletionTimestamp"].is_null()
                {
                    continue;
                }
                let status = &d["status"];
                result.insert(
                    id.to_owned(),
                    Deployment {
                        desired: d["spec"]["replicas"].as_u64().unwrap_or(1),
                        ready: status["readyReplicas"].as_u64().unwrap_or(0),
                        updated: status["updatedReplicas"].as_u64().unwrap_or(0),
                        current: meta["generation"].is_u64()
                            && status["observedGeneration"] == meta["generation"],
                        sql: labels["goverun.io/sql"] == "true",
                        uid: meta["uid"].as_str().ok_or_else(unavailable)?.to_owned(),
                        rollout: labels["goverun.io/rollout"]
                            .as_str()
                            .unwrap_or_default()
                            .into(),
                    },
                );
            }
            cursor = page["metadata"]["continue"]
                .as_str()
                .unwrap_or_default()
                .into();
            if cursor.is_empty() {
                return Ok(result);
            }
        }
    }

    async fn children(
        &self,
        resource: &str,
        selector: &str,
        kind: &str,
        owners: &[String],
    ) -> Result<Vec<Value>, ApiError> {
        let mut page = self.list(resource, selector, "").await?;
        if page["metadata"]["continue"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
        {
            return Err(unavailable());
        }
        Ok(page["items"]
            .take()
            .as_array_mut()
            .ok_or_else(unavailable)?
            .drain(..)
            .map(|mut row| row["metadata"].take())
            .filter(|m| {
                m["deletionTimestamp"].is_null()
                    && m["ownerReferences"].as_array().is_some_and(|refs| {
                        refs.iter().any(|r| {
                            r["controller"] == true
                                && r["kind"] == kind
                                && owners.iter().any(|id| r["uid"] == *id)
                        })
                    })
            })
            .collect())
    }

    async fn logs(&self, app: &str, count: i32) -> Result<Value, ApiError> {
        let d = self
            .deployments(Some(app))
            .await?
            .remove(app)
            .ok_or_else(unavailable)?;
        if d.rollout.is_empty() || d.desired == 0 {
            return Err(unavailable());
        }
        let selector = format!(
            "component=application,execution={app}-pool,goverun.io/rollout={}",
            d.rollout
        );
        let owners = self
            .children("replicasets", &selector, "Deployment", &[d.uid])
            .await?
            .into_iter()
            .filter_map(|m| m["uid"].as_str().map(String::from))
            .collect::<Vec<_>>();
        let pods = self
            .children("pods", &selector, "ReplicaSet", &owners)
            .await?;
        if pods.is_empty() || pods.len() > 2 {
            return Err(unavailable());
        }
        let mut lines = Vec::new();
        for pod in pods {
            let name = pod["name"].as_str().ok_or_else(unavailable)?;
            if !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
                return Err(unavailable());
            }
            let bytes = self
                .get(
                    &format!("pods/{name}/log"),
                    &[
                        ("container", "app"),
                        ("timestamps", "true"),
                        ("tailLines", &count.to_string()),
                        ("limitBytes", "262144"),
                    ],
                    512 * 1024,
                )
                .await?;
            for line in String::from_utf8_lossy(&bytes).lines() {
                let Some((stamp, message)) = line.split_once(' ') else {
                    continue;
                };
                let Ok(at) = chrono::DateTime::parse_from_rfc3339(stamp) else {
                    continue;
                };
                lines.push((at, name.to_owned(), message.to_owned()));
            }
        }
        lines.sort_by_key(|(at, _, _)| *at);
        let start = lines.len().saturating_sub(count as usize);
        Ok(json!(&lines[start..]))
    }
}

pub(super) async fn deployments(
    app: Option<&str>,
) -> Result<BTreeMap<String, Deployment>, ApiError> {
    let Some(ns) = namespace() else {
        return Ok(BTreeMap::new());
    };
    let _slot = SLOTS.try_acquire().map_err(|_| unavailable())?;
    tokio::time::timeout(Duration::from_secs(8), async {
        Cluster::new(ns).await?.deployments(app).await
    })
    .await
    .map_err(|_| unavailable())?
}

pub(super) async fn logs(app: &str, count: i32) -> Result<Value, ApiError> {
    if std::env::var("GOVERUN_CLUSTER_LOGS").as_deref() != Ok("1") {
        return Err(ApiError::Conflict("Cluster logs disabled".into()));
    }
    let ns = namespace().ok_or_else(unavailable)?;
    let _slot = SLOTS.try_acquire().map_err(|_| unavailable())?;
    tokio::time::timeout(Duration::from_secs(10), async {
        Cluster::new(ns).await?.logs(app, count).await
    })
    .await
    .map_err(|_| unavailable())?
}
