//! Mount the tenant PVC under its own pod identity. The archive process has
//! no API credentials and only gets a writable mount during restoration.
use super::Operations;
use anyhow::{Context, Result, ensure};
use serde_json::json;

pub(super) const VOLUMES: [&str; 2] = ["postgres", "core"];

impl Operations<'_> {
    pub(super) fn scale(&self, component: &str, active: bool) -> Result<()> {
        let deployment = format!("deploy/{component}");
        let replicas = if active {
            "--replicas=1"
        } else {
            "--replicas=0"
        };
        self.t.read(&["scale", &deployment, replicas])?;
        if active {
            self.t.request(
                &["rollout", "status", &deployment, "--timeout=4m"],
                None,
                270,
            )?;
        } else {
            self.t.request(
                &[
                    "wait",
                    "--for=delete",
                    "pod",
                    "-l",
                    &format!("component={component}"),
                    "--timeout=3m",
                ],
                None,
                210,
            )?;
        }
        Ok(())
    }

    pub(super) fn volume<T>(
        &self,
        component: &str,
        writing: bool,
        action: impl FnOnce(&str) -> Result<T>,
    ) -> Result<T> {
        ensure!(VOLUMES.contains(&component), "Unknown volume.");
        let name = format!("rootcx-recovery-{component}");
        let security = self.t.json(&[
            "get",
            "deploy",
            component,
            "-o",
            "jsonpath={.spec.template.spec.securityContext}",
        ])?;
        ensure!(security.is_object(), "Missing volume owner context.");
        let image = self.values["connectorImage"]
            .as_str()
            .context("Missing connector image.")?;
        let pod = json!({"apiVersion":"v1","kind":"Pod","metadata":{"name":name},"spec":{
            "automountServiceAccountToken":false,"enableServiceLinks":false,"restartPolicy":"Never","terminationGracePeriodSeconds":2,
            "securityContext":security,
            "containers":[{"name":"archive","image":image,"command":["sleep","86400"],
            "securityContext":{"readOnlyRootFilesystem":true,"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}},
            "volumeMounts":[{"name":"data","mountPath":"/volume","readOnly":!writing}]}],
            "volumes":[{"name":"data","persistentVolumeClaim":{"claimName":format!("{component}-data"),"readOnly":!writing}}]}});
        self.t
            .request(&["create", "-f", "-"], Some(serde_json::to_vec(&pod)?), 45)?;
        let result = self
            .t
            .request(
                &[
                    "wait",
                    "--for=condition=Ready",
                    &format!("pod/{name}"),
                    "--timeout=3m",
                ],
                None,
                210,
            )
            .and_then(|_| action(&name));
        let cleanup = self.t.request(
            &["delete", "pod", &name, "--wait=true", "--timeout=2m"],
            None,
            150,
        );
        cleanup.context("Check the recovery pod and its mount before restarting the tenant.")?;
        result
    }
}
