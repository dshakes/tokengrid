//! Kubernetes adapter: replica counts on Deployments in ONE named namespace.
//! Uses the ambient kubeconfig (`KUBECONFIG`) or in-cluster credentials.

use anyhow::{Context, Result, bail};
use k8s_openapi::api::apps::v1::{Deployment, ReplicaSet};
use k8s_openapi::api::core::v1::Pod;
use kube::api::{Api, Patch, PatchParams};

use crate::apply::Adapter;

pub struct Deployments {
    client: kube::Client,
    namespace: String,
}

impl Deployments {
    /// # Errors
    /// When no cluster credentials can be found.
    pub async fn new(namespace: &str) -> Result<Self> {
        let client = kube::Client::try_default()
            .await
            .context("no usable Kubernetes credentials")?;
        Ok(Self {
            client,
            namespace: namespace.to_owned(),
        })
    }

    /// The Deployment that owns `pod`, through its `ReplicaSet`. `None` when the
    /// pod no longer exists: the plan that named it is stale.
    ///
    /// # Errors
    /// On an API failure, or when the pod is not owned by a Deployment.
    pub async fn owner_of(&self, pod: &str) -> Result<Option<String>> {
        let owner =
            |refs: Option<Vec<k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference>>,
             kind: &str| {
                refs.into_iter()
                    .flatten()
                    .find(|r| r.kind == kind)
                    .map(|r| r.name)
            };
        let Some(p) = Api::<Pod>::namespaced(self.client.clone(), &self.namespace)
            .get_opt(pod)
            .await
            .with_context(|| format!("pod {pod}"))?
        else {
            return Ok(None);
        };
        let Some(rs) = owner(p.metadata.owner_references, "ReplicaSet") else {
            bail!("pod {pod} is not owned by a ReplicaSet");
        };
        let r = Api::<ReplicaSet>::namespaced(self.client.clone(), &self.namespace)
            .get(&rs)
            .await?;
        owner(r.metadata.owner_references, "Deployment")
            .with_context(|| format!("ReplicaSet {rs} is not owned by a Deployment"))
            .map(Some)
    }

    fn api(&self) -> Api<Deployment> {
        Api::namespaced(self.client.clone(), &self.namespace)
    }
}

impl Adapter for Deployments {
    async fn replicas(&self, target: &str) -> Result<i32> {
        let scale = self
            .api()
            .get_scale(target)
            .await
            .with_context(|| format!("deployment {target}"))?;
        Ok(scale.spec.and_then(|s| s.replicas).unwrap_or(0))
    }

    async fn set_replicas(&self, target: &str, n: i32) -> Result<()> {
        if n < 0 {
            bail!("refusing a negative replica count for {target}");
        }
        let patch = serde_json::json!({ "spec": { "replicas": n } });
        self.api()
            .patch_scale(target, &PatchParams::default(), &Patch::Merge(&patch))
            .await
            .with_context(|| format!("scaling deployment {target} to {n}"))?;
        Ok(())
    }
}
