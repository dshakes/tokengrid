//! Kubernetes adapter. Uses the ambient kubeconfig (`KUBECONFIG`) or in-cluster
//! credentials. A target name selects what is changed:
//!
//! - `<deployment>`: replicas of a Deployment in the ONE named namespace.
//! - `clusterqueue/<queue>/<flavor>`: GPUs in a Kueue `ClusterQueue` quota.
//!   Cluster-scoped, so it is only reachable when the caller names the queue.
//! - `gateway/<name>/<route>`: a route's weight in the `LiteLLM` configuration
//!   held as JSON in `ConfigMap` `<name>`, key `config.yaml`. `LiteLLM` reads
//!   it at startup, so a change restarts Deployment `<name>`.

use anyhow::{Context, Result, bail};
use k8s_openapi::api::apps::v1::{Deployment, ReplicaSet};
use k8s_openapi::api::core::v1::{ConfigMap, Pod};
use kube::api::{
    Api, ApiResource, DynamicObject, GroupVersionKind, Patch, PatchParams, PostParams,
};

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

    /// Proves this identity can read Deployments in the namespace.
    ///
    /// # Errors
    /// When the API refuses or cannot be reached.
    pub async fn can_list(&self) -> Result<()> {
        self.api()
            .list_metadata(&kube::api::ListParams::default().limit(1))
            .await
            .context("listing Deployments")?;
        Ok(())
    }

    fn api(&self) -> Api<Deployment> {
        Api::namespaced(self.client.clone(), &self.namespace)
    }
}

const GPU: &str = "nvidia.com/gpu";
const CONFIG_KEY: &str = "config.yaml";

/// The GPU quota entry for `flavor` inside a `ClusterQueue` object.
fn quota<'a>(queue: &'a mut serde_json::Value, flavor: &str) -> Option<&'a mut serde_json::Value> {
    queue
        .pointer_mut("/spec/resourceGroups")?
        .as_array_mut()?
        .iter_mut()
        .filter_map(|g| g.get_mut("flavors")?.as_array_mut())
        .flatten()
        .filter(|f| f["name"] == flavor)
        .filter_map(|f| f.get_mut("resources")?.as_array_mut())
        .flatten()
        .find(|r| r["name"] == GPU)?
        .get_mut("nominalQuota")
}

/// The weight of `route` inside a `LiteLLM` configuration.
fn weight<'a>(config: &'a mut serde_json::Value, route: &str) -> Option<&'a mut serde_json::Value> {
    config
        .get_mut("model_list")?
        .as_array_mut()?
        .iter_mut()
        .find(|m| m["model_info"]["id"] == route)?
        .pointer_mut("/litellm_params/weight")
}

/// Kubernetes writes a quantity as a number or a string.
fn as_count(v: &serde_json::Value) -> Option<i32> {
    v.as_i64()
        .or_else(|| v.as_str()?.parse().ok())
        .and_then(|n| i32::try_from(n).ok())
}

impl Deployments {
    fn queues(&self) -> Api<DynamicObject> {
        let gvk = GroupVersionKind::gvk("kueue.x-k8s.io", "v1beta2", "ClusterQueue");
        Api::all_with(
            self.client.clone(),
            &ApiResource::from_gvk_with_plural(&gvk, "clusterqueues"),
        )
    }

    async fn gateway_config(&self, name: &str) -> Result<(ConfigMap, serde_json::Value)> {
        let cm = Api::<ConfigMap>::namespaced(self.client.clone(), &self.namespace)
            .get(name)
            .await
            .with_context(|| format!("configmap {name}"))?;
        let body = cm
            .data
            .as_ref()
            .and_then(|d| d.get(CONFIG_KEY))
            .with_context(|| format!("configmap {name} has no {CONFIG_KEY}"))?;
        let config = serde_json::from_str(body)
            .with_context(|| format!("{CONFIG_KEY} in configmap {name} must be written as JSON"))?;
        Ok((cm, config))
    }

    async fn get_quota(&self, queue: &str, flavor: &str) -> Result<i32> {
        let mut q = self
            .queues()
            .get(queue)
            .await
            .with_context(|| format!("clusterqueue {queue}"))?;
        quota(&mut q.data, flavor)
            .and_then(|v| as_count(v))
            .with_context(|| format!("clusterqueue {queue} has no {GPU} quota for flavor {flavor}"))
    }

    async fn set_quota(&self, queue: &str, flavor: &str, n: i32) -> Result<()> {
        let mut q = self
            .queues()
            .get(queue)
            .await
            .with_context(|| format!("clusterqueue {queue}"))?;
        *quota(&mut q.data, flavor).with_context(|| {
            format!("clusterqueue {queue} has no {GPU} quota for flavor {flavor}")
        })? = n.into();
        // `replace` carries the resourceVersion: a concurrent edit fails this write instead of being overwritten.
        self.queues()
            .replace(queue, &PostParams::default(), &q)
            .await
            .with_context(|| format!("setting clusterqueue {queue}/{flavor} to {n}"))?;
        Ok(())
    }

    async fn get_weight(&self, name: &str, route: &str) -> Result<i32> {
        let (_, mut config) = self.gateway_config(name).await?;
        weight(&mut config, route)
            .and_then(|v| as_count(v))
            .with_context(|| format!("gateway {name} has no weighted route {route}"))
    }

    async fn set_weight(&self, name: &str, route: &str, n: i32) -> Result<()> {
        let (mut cm, mut config) = self.gateway_config(name).await?;
        *weight(&mut config, route)
            .with_context(|| format!("gateway {name} has no weighted route {route}"))? = n.into();
        cm.data.get_or_insert_default().insert(
            CONFIG_KEY.to_owned(),
            serde_json::to_string_pretty(&config)?,
        );
        Api::<ConfigMap>::namespaced(self.client.clone(), &self.namespace)
            .replace(name, &PostParams::default(), &cm)
            .await
            .with_context(|| format!("writing gateway {name} configuration"))?;
        // ponytail: restarts the whole gateway for one weight. A gateway with a
        // live configuration API would not need this.
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        let restart = serde_json::json!({ "spec": { "template": { "metadata": { "annotations": {
            "tokengrid.dev/config-applied-at": stamp.to_string() } } } } });
        self.api()
            .patch(name, &PatchParams::default(), &Patch::Merge(&restart))
            .await
            .with_context(|| format!("restarting gateway {name}"))?;
        Ok(())
    }
}

impl Adapter for Deployments {
    async fn get(&self, target: &str) -> Result<i32> {
        match target.split('/').collect::<Vec<_>>()[..] {
            ["clusterqueue", queue, flavor] => self.get_quota(queue, flavor).await,
            ["gateway", name, route] => self.get_weight(name, route).await,
            [_] => self.replicas(target).await,
            _ => bail!("unknown target {target}"),
        }
    }

    async fn set(&self, target: &str, n: i32) -> Result<()> {
        if n < 0 {
            bail!("refusing a negative value for {target}");
        }
        match target.split('/').collect::<Vec<_>>()[..] {
            ["clusterqueue", queue, flavor] => self.set_quota(queue, flavor, n).await,
            ["gateway", name, route] => self.set_weight(name, route, n).await,
            [_] => self.set_replicas(target, n).await,
            _ => bail!("unknown target {target}"),
        }
    }
}

impl Deployments {
    async fn replicas(&self, target: &str) -> Result<i32> {
        let scale = self
            .api()
            .get_scale(target)
            .await
            .with_context(|| format!("deployment {target}"))?;
        Ok(scale.spec.and_then(|s| s.replicas).unwrap_or(0))
    }

    async fn set_replicas(&self, target: &str, n: i32) -> Result<()> {
        let patch = serde_json::json!({ "spec": { "replicas": n } });
        self.api()
            .patch_scale(target, &PatchParams::default(), &Patch::Merge(&patch))
            .await
            .with_context(|| format!("scaling deployment {target} to {n}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_gpu_quota_of_one_flavor() {
        let mut q = serde_json::json!({"spec": {"resourceGroups": [{"flavors": [
            {"name": "a100", "resources": [{"name": "nvidia.com/gpu", "nominalQuota": "0"}]},
            {"name": "l40s", "resources": [{"name": "cpu", "nominalQuota": 9}, {"name": "nvidia.com/gpu", "nominalQuota": 2}]},
        ]}]}});
        assert_eq!(quota(&mut q, "l40s").and_then(|v| as_count(v)), Some(2));
        assert_eq!(quota(&mut q, "a100").and_then(|v| as_count(v)), Some(0));
        assert!(quota(&mut q, "h100").is_none());
        *quota(&mut q, "l40s").unwrap() = 3.into();
        assert_eq!(
            q.pointer("/spec/resourceGroups/0/flavors/1/resources/1/nominalQuota"),
            Some(&3.into())
        );
    }

    #[test]
    fn finds_a_route_weight_by_deployment_id() {
        let mut c = serde_json::json!({"model_list": [
            {"model_name": "chat", "litellm_params": {"weight": 50}, "model_info": {"id": "provider-a"}},
            {"model_name": "chat", "litellm_params": {"weight": 50}, "model_info": {"id": "provider-b"}},
        ]});
        assert_eq!(
            weight(&mut c, "provider-b").and_then(|v| as_count(v)),
            Some(50)
        );
        assert!(weight(&mut c, "nobody").is_none());
    }
}
