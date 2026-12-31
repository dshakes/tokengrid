//! Kubernetes adapter. Uses the ambient kubeconfig (`KUBECONFIG`) or in-cluster
//! credentials. A target name selects what is changed:
//!
//! - `<deployment>`: replicas of a Deployment in the ONE named namespace.
//! - `clusterqueue/<queue>/<flavor>`: GPUs in a Kueue `ClusterQueue` quota.
//!   Cluster-scoped, so it is only reachable when the caller names the queue.
//! - `gateway/<name>/<route>`: a route's weight in the `LiteLLM` configuration
//!   held as JSON in `ConfigMap` `<name>`, key `config.yaml`. `LiteLLM` reads
//!   it at startup, so a change restarts Deployment `<name>`.
//! - `epp/<name>/<plugin>`: a scorer's weight in the llm-d router's
//!   `EndpointPickerConfig`, held in `ConfigMap` `<name>`. Restarts Deployment `<name>`.
//! - `dgd/<name>/<service>`: replicas of one service in a Dynamo
//!   `DynamoGraphDeployment`, in `v1beta1` where the cluster serves it, else `v1alpha1`.
//! - `httproute/<name>/<rule>/<backend>`: the weight of one `backendRef` in rule number
//!   `<rule>` (from 0) of a Gateway API `HTTPRoute`, for any Gateway API gateway.

use std::fmt::Write as _;

use anyhow::{Context, Result, bail};
use k8s_openapi::api::apps::v1::{Deployment, ReplicaSet};
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{ConfigMap, Container, Pod, Service, ServicePort};
use kube::api::{
    Api, ApiResource, DynamicObject, GroupVersionKind, Patch, PatchParams, PostParams,
};

use crate::apply::Adapter;

fn serves_a_model(c: &Container) -> bool {
    c.image
        .as_deref()
        .is_some_and(|i| i.contains("vllm") || i.contains("sglang"))
        || c.args
            .iter()
            .flatten()
            .any(|a| a == "--model" || a == "--model-path")
}

/// What a first run needs to know and should not have to be told.
pub struct Found {
    /// Services that look like a Prometheus server: namespace, name, port. Likeliest first.
    pub prometheus: Vec<(String, String, i32)>,
    /// Namespaces that hold model servers, with how many. Most first.
    pub model_namespaces: Vec<(String, usize)>,
}

/// Look across the cluster for a Prometheus and for model servers. Reads only.
///
/// # Errors
/// When there are no cluster credentials, or they may not list Services and Deployments
/// in every namespace.
pub async fn discover() -> Result<Found> {
    const NOT_THE_SERVER: [&str; 7] = [
        "operator",
        "operated",
        "alertmanager",
        "exporter",
        "kube-state",
        "pushgateway",
        "adapter",
    ];
    let client = kube::Client::try_default()
        .await
        .context("no usable Kubernetes credentials")?;
    let list = kube::api::ListParams::default();
    let mut prometheus = Vec::new();
    for s in Api::<Service>::all(client.clone())
        .list(&list)
        .await
        .context("listing services")?
    {
        let (Some(ns), Some(name)) = (s.metadata.namespace, s.metadata.name) else {
            continue;
        };
        if !name.contains("prometheus") || NOT_THE_SERVER.iter().any(|w| name.contains(w)) {
            continue;
        }
        let ports = s.spec.and_then(|s| s.ports).unwrap_or_default();
        let web =
            |p: &&ServicePort| p.port == 9090 || matches!(p.name.as_deref(), Some("web" | "http"));
        if let Some(p) = ports.iter().find(web).or(ports.first()) {
            prometheus.push((ns, name, p.port));
        }
    }
    prometheus.sort_by_key(|(_, _, port)| *port != 9090);
    let mut count = std::collections::BTreeMap::<String, usize>::new();
    for d in Api::<Deployment>::all(client)
        .list(&list)
        .await
        .context("listing deployments")?
    {
        let containers = d
            .spec
            .template
            .spec
            .map(|s| s.containers)
            .unwrap_or_default();
        if let (Some(ns), true) = (d.metadata.namespace, containers.iter().any(serves_a_model)) {
            *count.entry(ns).or_default() += 1;
        }
    }
    let mut model_namespaces: Vec<_> = count.into_iter().collect();
    model_namespaces.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    Ok(Found {
        prometheus,
        model_namespaces,
    })
}

pub struct Deployments {
    client: kube::Client,
    namespace: String,
}

/// A Deployment that serves a model, as [`Deployments::model_servers`] finds it.
pub struct ModelServer {
    pub name: String,
    pub labels: std::collections::BTreeMap<String, String>,
    pub port_name: Option<String>,
    pub port: i32,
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

    /// As [`Self::new`], for the cluster a kubeconfig file names: one process can then
    /// hold several clusters.
    ///
    /// # Errors
    /// When the file cannot be read or holds no usable credentials.
    pub async fn from_kubeconfig(path: &std::path::Path, namespace: &str) -> Result<Self> {
        let file = kube::config::Kubeconfig::read_from(path)
            .with_context(|| format!("reading kubeconfig {}", path.display()))?;
        let config =
            kube::Config::from_custom_kubeconfig(file, &kube::config::KubeConfigOptions::default())
                .await
                .with_context(|| format!("no usable credentials in {}", path.display()))?;
        Ok(Self {
            client: kube::Client::try_from(config)?,
            namespace: namespace.to_owned(),
        })
    }

    /// Deployments here that look like model servers (a vLLM image, or a `--model`
    /// argument): name, selector labels, and the first container port as
    /// (name, number). For writing the scrape config a new install is missing.
    ///
    /// # Errors
    /// On an API failure.
    pub async fn model_servers(&self) -> Result<Vec<ModelServer>> {
        let all = self
            .api()
            .list(&kube::api::ListParams::default())
            .await
            .context("listing deployments")?;
        Ok(all
            .into_iter()
            .filter_map(|d| {
                let spec = d.spec;
                let c = spec
                    .template
                    .spec?
                    .containers
                    .into_iter()
                    .find(serves_a_model)?;
                let port = c.ports.into_iter().flatten().next()?;
                Some(ModelServer {
                    name: d.metadata.name?,
                    labels: spec.selector.match_labels?,
                    port_name: port.name,
                    port: port.container_port,
                })
            })
            .collect())
    }

    /// What a Deployment's pods are doing, for an investigation: phase, node, why a
    /// container is waiting, and the scheduler's message for a pod it cannot place.
    ///
    /// # Errors
    /// On an API failure, or when there is no such Deployment.
    pub async fn status(&self, name: &str) -> Result<serde_json::Value> {
        let d = self
            .api()
            .get(name)
            .await
            .with_context(|| format!("deployment {name}"))?;
        let selector = d
            .spec
            .selector
            .match_labels
            .as_ref()
            .map(|l| {
                l.iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();
        let pods = Api::<Pod>::namespaced(self.client.clone(), &self.namespace)
            .list(&kube::api::ListParams::default().labels(&selector))
            .await
            .with_context(|| format!("pods of deployment {name}"))?;
        let pods: Vec<serde_json::Value> = pods
            .into_iter()
            .map(|p| {
                let status = p.status.unwrap_or_default();
                let waiting: Vec<String> = status
                    .container_statuses
                    .iter()
                    .flatten()
                    .filter_map(|c| c.state.as_ref()?.waiting.as_ref()?.reason.clone())
                    .collect();
                let unplaced = status
                    .conditions
                    .iter()
                    .flatten()
                    .find(|c| c.type_ == "PodScheduled" && c.status == "False")
                    .and_then(|c| c.message.clone());
                serde_json::json!({
                    "pod": p.metadata.name,
                    "phase": status.phase,
                    "node": p.spec.and_then(|s| s.node_name),
                    "waiting": waiting,
                    "not_scheduled": unplaced,
                })
            })
            .collect();
        Ok(serde_json::json!({
            "deployment": name,
            "replicas_wanted": d.spec.replicas,
            "replicas_ready": d.status.and_then(|s| s.ready_replicas).unwrap_or(0),
            "pods": pods,
        }))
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

    /// The Deployment a pod that no longer exists belonged to, when it is still there.
    ///
    /// ponytail: reads it from the `<deployment>-<hash>-<hash>` pod name. A
    /// workload named any other way needs an explicit `--target`.
    ///
    /// # Errors
    /// On an API failure.
    pub async fn slept_owner(&self, pod: &str) -> Result<Option<String>> {
        let mut parts = pod.rsplitn(3, '-');
        let (Some(_), Some(_), Some(name)) = (parts.next(), parts.next(), parts.next()) else {
            return Ok(None);
        };
        Ok(self.api().get_opt(name).await?.map(|_| name.to_owned()))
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

/// Line number and value of `plugin`'s weight in an `EndpointPickerConfig`.
/// Works on the text, so comments and layout survive a change.
fn scorer_weight(config: &str, plugin: &str) -> Option<(usize, i32)> {
    let mut lines = config.lines().enumerate();
    lines.find(|(_, l)| {
        l.trim()
            .strip_prefix("- pluginRef:")
            .is_some_and(|r| r.trim() == plugin)
    })?;
    lines
        .take_while(|(_, l)| !l.trim_start().starts_with("- "))
        .find_map(|(i, l)| Some((i, l.trim().strip_prefix("weight:")?.trim().parse().ok()?)))
}

fn with_scorer_weight(config: &str, plugin: &str, n: i32) -> Option<String> {
    let (at, _) = scorer_weight(config, plugin)?;
    let mut out = String::with_capacity(config.len());
    for (i, line) in config.lines().enumerate() {
        if i == at {
            out.push_str(&line[..line.len() - line.trim_start().len()]);
            let _ = write!(out, "weight: {n}");
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    Some(out)
}

/// The target of one route's weight on `gateway`: an `httproute/<name>/<rule>`, or else
/// the name of a `LiteLLM` gateway.
#[must_use]
pub fn weight_target(gateway: &str, route: &str) -> String {
    if gateway.starts_with("httproute/") {
        format!("{gateway}/{route}")
    } else {
        format!("gateway/{gateway}/{route}")
    }
}

/// Where `backend` sits in rule `rule` of an `HTTPRoute` spec, and every weight in
/// that rule. A weight left out is 1, as the Gateway API defines it.
fn backend_weights(
    spec: &serde_json::Value,
    rule: usize,
    backend: &str,
) -> Result<(usize, Vec<i32>)> {
    let refs = spec["rules"][rule]["backendRefs"]
        .as_array()
        .with_context(|| format!("no rule {rule} with backendRefs"))?;
    let mut named = (0..refs.len()).filter(|i| refs[*i]["name"] == backend);
    let at = named
        .next()
        .with_context(|| format!("rule {rule} has no backendRef {backend}"))?;
    if named.next().is_some() {
        bail!("rule {rule} has more than one backendRef named {backend}");
    }
    let weights = refs
        .iter()
        .map(|r| match &r["weight"] {
            serde_json::Value::Null => Ok(1),
            w => as_count(w).context("a backendRef weight is not a whole number"),
        })
        .collect::<Result<_>>()?;
    Ok((at, weights))
}

/// The JSON patch that sets one backend's weight and nothing else. It only applies to
/// the spec it was computed from: an edit since then (a reorder, another weight) fails
/// it. `generation` rather than `resourceVersion`, which a gateway's status writes move.
fn weight_patch(
    spec: &serde_json::Value,
    generation: i64,
    rule: usize,
    backend: &str,
    n: i32,
) -> Result<serde_json::Value> {
    let (at, weights) = backend_weights(spec, rule, backend)?;
    if n == 0 && weights.iter().enumerate().all(|(i, w)| i == at || *w == 0) {
        bail!("refusing to set every backend of rule {rule} to 0");
    }
    let path = format!("/spec/rules/{rule}/backendRefs/{at}");
    Ok(serde_json::json!([
        { "op": "test", "path": "/metadata/generation", "value": generation },
        { "op": "test", "path": format!("{path}/name"), "value": backend },
        // `add` also writes a weight that was left out.
        { "op": "add", "path": format!("{path}/weight"), "value": n },
    ]))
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
        self.restart(name).await
    }

    async fn restart(&self, name: &str) -> Result<()> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        let restart = serde_json::json!({ "spec": { "template": { "metadata": { "annotations": {
            "tokengrid.dev/config-applied-at": stamp.to_string() } } } } });
        self.api()
            .patch(name, &PatchParams::default(), &Patch::Merge(&restart))
            .await
            .with_context(|| format!("restarting deployment {name}"))?;
        Ok(())
    }
}

impl Deployments {
    fn configmaps(&self) -> Api<ConfigMap> {
        Api::namespaced(self.client.clone(), &self.namespace)
    }

    async fn get_scorer(&self, name: &str, plugin: &str) -> Result<i32> {
        let cm = self
            .configmaps()
            .get(name)
            .await
            .with_context(|| format!("configmap {name}"))?;
        cm.data
            .iter()
            .flatten()
            .find_map(|(_, body)| scorer_weight(body, plugin))
            .map(|(_, n)| n)
            .with_context(|| format!("router {name} has no weighted scorer {plugin}"))
    }

    async fn set_scorer(&self, name: &str, plugin: &str, n: i32) -> Result<()> {
        let mut cm = self
            .configmaps()
            .get(name)
            .await
            .with_context(|| format!("configmap {name}"))?;
        let mut changed = false;
        for body in cm.data.iter_mut().flatten().map(|(_, body)| body) {
            if let Some(new) = with_scorer_weight(body, plugin, n) {
                *body = new;
                changed = true;
            }
        }
        if !changed {
            bail!("router {name} has no weighted scorer {plugin}");
        }
        self.configmaps()
            .replace(name, &PostParams::default(), &cm)
            .await
            .with_context(|| format!("writing router {name} configuration"))?;
        // ponytail: restarts the endpoint picker so it reads the file again.
        self.restart(name).await
    }

    /// Run the engineer's Job to completion and return its pod's log. The Job gets a
    /// fresh name and `env` on every container, and is deleted afterwards.
    ///
    /// # Errors
    /// The manifest is not a Job, the API refuses it, or the Job fails or runs out of time.
    pub async fn run_job(
        &self,
        manifest: serde_json::Value,
        env: &[(&str, &str)],
        timeout: std::time::Duration,
    ) -> Result<String> {
        let job = measurement_job(manifest, &self.namespace, env)?;
        let jobs: Api<Job> = Api::namespaced(self.client.clone(), &self.namespace);
        let name = jobs
            .create(&PostParams::default(), &job)
            .await
            .context("creating the Job")?
            .metadata
            .name
            .context("the Job has no name")?;
        let pods: Api<Pod> = Api::namespaced(self.client.clone(), &self.namespace);
        let until = std::time::Instant::now() + timeout;
        let result = loop {
            let conditions = jobs
                .get(&name)
                .await?
                .status
                .and_then(|s| s.conditions)
                .unwrap_or_default();
            let is = |t: &str| {
                conditions
                    .iter()
                    .any(|c| c.type_ == t && c.status == "True")
            };
            if is("Complete") || is("Failed") {
                let list = pods
                    .list(&kube::api::ListParams::default().labels(&format!("job-name={name}")))
                    .await?;
                let log = match list.items.last().and_then(|p| p.metadata.name.as_deref()) {
                    // No log when the pod never reached its main container.
                    Some(pod) => pods
                        .logs(pod, &kube::api::LogParams::default())
                        .await
                        .unwrap_or_default(),
                    None => String::new(),
                };
                break if is("Complete") {
                    Ok(log)
                } else {
                    Err(anyhow::anyhow!(
                        "Job {name} failed: {}",
                        log.lines().last().unwrap_or("no output")
                    ))
                };
            }
            if std::time::Instant::now() > until {
                break Err(anyhow::anyhow!("Job {name} did not finish in {timeout:?}"));
            }
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        };
        // Best effort: a Job left behind is visible and harmless.
        let _ = jobs
            .delete(&name, &kube::api::DeleteParams::background())
            .await;
        result
    }

    /// Store one file in a `ConfigMap`, for a pod whose own disk does not outlive it.
    ///
    /// # Errors
    /// The API refuses the patch.
    pub async fn put_config(&self, name: &str, key: &str, value: &str) -> Result<()> {
        let maps: Api<ConfigMap> = Api::namespaced(self.client.clone(), &self.namespace);
        let patch = serde_json::json!({ "data": { key: value } });
        maps.patch(name, &PatchParams::default(), &Patch::Merge(&patch))
            .await
            .with_context(|| format!("saving {key} to ConfigMap {name}"))?;
        Ok(())
    }

    /// Whether an HPA or a KEDA `ScaledObject` scales this Deployment. False when
    /// they cannot be listed (no such API, or no permission).
    pub async fn autoscaled(&self, name: &str) -> bool {
        for kind in ["hpa", "keda"] {
            let Ok((api, _)) = self.bound(kind, "min") else {
                continue;
            };
            if let Ok(list) = api.list(&kube::api::ListParams::default()).await
                && list
                    .items
                    .iter()
                    .any(|o| o.data["spec"]["scaleTargetRef"]["name"] == name)
            {
                return true;
            }
        }
        false
    }

    /// The autoscaler that owns a workload's replicas, and the field for one of its
    /// bounds. Tokengrid moves the bounds; the autoscaler keeps reacting inside them.
    fn bound(&self, kind: &str, bound: &str) -> Result<(Api<DynamicObject>, &'static str)> {
        let (gvk, plural, min, max) = if kind == "hpa" {
            (
                GroupVersionKind::gvk("autoscaling", "v2", "HorizontalPodAutoscaler"),
                "horizontalpodautoscalers",
                "minReplicas",
                "maxReplicas",
            )
        } else {
            (
                GroupVersionKind::gvk("keda.sh", "v1alpha1", "ScaledObject"),
                "scaledobjects",
                "minReplicaCount",
                "maxReplicaCount",
            )
        };
        let field = match bound {
            "min" => min,
            "max" => max,
            _ => bail!("an autoscaler bound is min or max, not {bound}"),
        };
        let api = Api::namespaced_with(
            self.client.clone(),
            &self.namespace,
            &ApiResource::from_gvk_with_plural(&gvk, plural),
        );
        Ok((api, field))
    }

    fn http_routes(&self) -> Api<DynamicObject> {
        let gvk = GroupVersionKind::gvk("gateway.networking.k8s.io", "v1", "HTTPRoute");
        Api::namespaced_with(
            self.client.clone(),
            &self.namespace,
            &ApiResource::from_gvk_with_plural(&gvk, "httproutes"),
        )
    }

    async fn get_backend(&self, name: &str, rule: &str, backend: &str) -> Result<i32> {
        let rule: usize = rule.parse().context("an HTTPRoute rule is a number")?;
        let route = self
            .http_routes()
            .get(name)
            .await
            .with_context(|| format!("httproute {name}"))?;
        let (at, weights) = backend_weights(&route.data["spec"], rule, backend)
            .with_context(|| format!("httproute {name}"))?;
        Ok(weights[at])
    }

    async fn set_backend(&self, name: &str, rule: &str, backend: &str, n: i32) -> Result<()> {
        let rule: usize = rule.parse().context("an HTTPRoute rule is a number")?;
        let api = self.http_routes();
        let route = api
            .get(name)
            .await
            .with_context(|| format!("httproute {name}"))?;
        let generation = route
            .metadata
            .generation
            .with_context(|| format!("httproute {name} has no generation"))?;
        let patch = weight_patch(&route.data["spec"], generation, rule, backend, n)
            .with_context(|| format!("httproute {name}"))?;
        let stored = api
            .patch(
                name,
                &PatchParams::default(),
                &Patch::Json::<()>(serde_json::from_value(patch)?),
            )
            .await
            .with_context(|| format!("setting httproute {name}/{rule}/{backend} to {n}"))?;
        // Read back what the API server stored, after any admission webhook.
        let (at, weights) = backend_weights(&stored.data["spec"], rule, backend)?;
        if weights[at] != n {
            bail!(
                "httproute {name}/{rule}/{backend} reads {} after writing {n}",
                weights[at]
            );
        }
        Ok(())
    }

    fn graphs(&self, version: &str) -> Api<DynamicObject> {
        let gvk = GroupVersionKind::gvk("nvidia.com", version, "DynamoGraphDeployment");
        Api::namespaced_with(
            self.client.clone(),
            &self.namespace,
            &ApiResource::from_gvk_with_plural(&gvk, "dynamographdeployments"),
        )
    }

    /// The graph in the newest API version the cluster serves, and the API to write it back.
    async fn graph(&self, name: &str) -> Result<(Api<DynamicObject>, DynamicObject)> {
        let beta = self.graphs("v1beta1");
        match beta.get(name).await {
            Ok(g) => Ok((beta, g)),
            // Not served (Dynamo before 1.4) or not there: v1alpha1 gives the real answer.
            Err(kube::Error::Api(e)) if e.code == 404 => {
                let alpha = self.graphs("v1alpha1");
                let g = alpha
                    .get(name)
                    .await
                    .with_context(|| format!("DynamoGraphDeployment {name}"))?;
                Ok((alpha, g))
            }
            Err(e) => Err(e).with_context(|| format!("DynamoGraphDeployment {name}")),
        }
    }

    async fn get_graph(&self, name: &str, service: &str) -> Result<i32> {
        let (_, mut g) = self.graph(name).await?;
        graph_replicas(&mut g.data["spec"], service)
            .and_then(|v| as_count(v))
            .with_context(|| {
                format!("DynamoGraphDeployment {name} has no replicas for service {service}")
            })
    }

    async fn set_graph(&self, name: &str, service: &str, n: i32) -> Result<()> {
        let (api, mut g) = self.graph(name).await?;
        *graph_replicas(&mut g.data["spec"], service).with_context(|| {
            format!("DynamoGraphDeployment {name} has no replicas for service {service}")
        })? = n.into();
        api.replace(name, &PostParams::default(), &g)
            .await
            .with_context(|| format!("setting DynamoGraphDeployment {name}/{service} to {n}"))?;
        Ok(())
    }
}

/// Whether setting one autoscaler bound to `n` would put the floor above the ceiling.
fn crosses(bound: &str, n: i32, other: i32) -> bool {
    if bound == "min" { n > other } else { n < other }
}

/// The engineer's Job, made safe to run once: a fresh name, this namespace, and
/// `env` on every container (replacing a variable of the same name).
fn measurement_job(
    manifest: serde_json::Value,
    namespace: &str,
    env: &[(&str, &str)],
) -> Result<Job> {
    let mut job: Job = serde_json::from_value(manifest).context("not a batch/v1 Job")?;
    let base = job
        .metadata
        .name
        .take()
        .unwrap_or_else(|| "tokengrid-measure".into());
    job.metadata.generate_name = Some(format!("{base}-"));
    job.metadata.namespace = Some(namespace.to_owned());
    let pod = job
        .spec
        .as_mut()
        .and_then(|s| s.template.spec.as_mut())
        .context("the Job has no pod spec")?;
    for c in pod
        .containers
        .iter_mut()
        .chain(pod.init_containers.iter_mut().flatten())
    {
        let vars = c.env.get_or_insert_default();
        vars.retain(|v| env.iter().all(|(k, _)| v.name != *k));
        // Values, never text spliced into the manifest.
        vars.extend(env.iter().map(|(k, v)| k8s_openapi::api::core::v1::EnvVar {
            name: (*k).to_owned(),
            value: Some((*v).to_owned()),
            ..Default::default()
        }));
    }
    Ok(job)
}

/// The replica count of one service in a graph's spec: `components[]` by name in
/// `v1beta1`, `services.<name>` in `v1alpha1`.
fn graph_replicas<'a>(
    spec: &'a mut serde_json::Value,
    service: &str,
) -> Option<&'a mut serde_json::Value> {
    if spec["components"].is_array() {
        return spec["components"]
            .as_array_mut()?
            .iter_mut()
            .find(|c| c["name"] == service)?
            .get_mut("replicas");
    }
    spec.get_mut("services")?
        .get_mut(service)?
        .get_mut("replicas")
}

impl Adapter for Deployments {
    async fn get(&self, target: &str) -> Result<i32> {
        match target.split('/').collect::<Vec<_>>()[..] {
            ["clusterqueue", queue, flavor] => self.get_quota(queue, flavor).await,
            ["gateway", name, route] => self.get_weight(name, route).await,
            ["epp", name, plugin] => self.get_scorer(name, plugin).await,
            ["dgd", name, service] => self.get_graph(name, service).await,
            ["httproute", name, rule, backend] => self.get_backend(name, rule, backend).await,
            [kind @ ("hpa" | "keda"), name, bound] => {
                let (api, field) = self.bound(kind, bound)?;
                let o = api.get(name).await.with_context(|| target.to_owned())?;
                // Both default the lower bound when it is left out: 1 on an HPA, 0 in KEDA.
                Ok(as_count(&o.data["spec"][field])
                    .unwrap_or(i32::from(kind == "hpa" && bound == "min")))
            }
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
            ["epp", name, plugin] => self.set_scorer(name, plugin, n).await,
            ["dgd", name, service] => self.set_graph(name, service, n).await,
            ["httproute", name, rule, backend] => self.set_backend(name, rule, backend, n).await,
            [kind @ ("hpa" | "keda"), name, bound] => {
                let (api, field) = self.bound(kind, bound)?;
                // KEDA accepts a floor above its ceiling and then stops scaling.
                let other = if bound == "min" { "max" } else { "min" };
                let (_, other_field) = self.bound(kind, other)?;
                let o = api.get(name).await.with_context(|| target.to_owned())?;
                if let Some(v) = as_count(&o.data["spec"][other_field])
                    && crosses(bound, n, v)
                {
                    bail!("refusing {target}={n}: its {other} is {v}");
                }
                let patch = serde_json::json!({ "spec": { field: n } });
                api.patch(name, &PatchParams::default(), &Patch::Merge(&patch))
                    .await
                    .with_context(|| format!("setting {target} to {n}"))?;
                Ok(())
            }
            [_] => self.set_replicas(target, n).await,
            _ => bail!("unknown target {target}"),
        }
    }

    /// The scheduler's message for a pod it cannot place, else why a container waits.
    async fn why_not_ready(&self, target: &str) -> Option<String> {
        let status = self.status(target).await.ok()?;
        let pods = status["pods"].as_array()?;
        pods.iter()
            .find_map(|p| p["not_scheduled"].as_str().map(str::to_owned))
            .or_else(|| {
                pods.iter()
                    .find_map(|p| p["waiting"][0].as_str().map(str::to_owned))
            })
    }

    async fn ready(&self, target: &str) -> Result<Option<i32>> {
        if target.contains('/') {
            return Ok(None);
        }
        let deployment = self
            .api()
            .get(target)
            .await
            .with_context(|| format!("deployment {target}"))?;
        Ok(Some(
            deployment
                .status
                .and_then(|s| s.ready_replicas)
                .unwrap_or(0),
        ))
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
    fn an_autoscaler_floor_may_not_pass_its_ceiling() {
        assert!(crosses("min", 5, 4) && crosses("max", 1, 2));
        assert!(!crosses("min", 4, 4) && !crosses("max", 2, 2) && !crosses("min", 0, 3));
    }

    #[test]
    fn a_measurement_job_gets_a_fresh_name_and_the_pair_as_env_only() {
        let manifest = serde_json::json!({
            "apiVersion": "batch/v1", "kind": "Job",
            "metadata": {"name": "load", "namespace": "elsewhere"},
            "spec": {"template": {"spec": {
                "restartPolicy": "Never",
                "initContainers": [{"name": "test", "image": "i",
                    "env": [{"name": "TOKENGRID_MODEL", "value": "stale"}, {"name": "KEEP", "value": "1"}]}],
                "containers": [{"name": "curve", "image": "i", "args": ["$(TOKENGRID_MODEL)"]}],
            }}},
        });
        // A name that would break a shell or a template stays one environment value.
        let model = "lab/x; rm $(y)";
        let env = [("TOKENGRID_MODEL", model), ("TOKENGRID_GPU_TYPE", "A100")];
        let job = measurement_job(manifest, "lab", &env).unwrap();
        assert_eq!(job.metadata.name, None);
        assert_eq!(job.metadata.generate_name.as_deref(), Some("load-"));
        assert_eq!(job.metadata.namespace.as_deref(), Some("lab"));
        let pod = job.spec.unwrap().template.spec.unwrap();
        let vars = |c: &k8s_openapi::api::core::v1::Container| -> Vec<(String, String)> {
            c.env
                .iter()
                .flatten()
                .map(|v| (v.name.clone(), v.value.clone().unwrap_or_default()))
                .collect()
        };
        let pair = [
            ("TOKENGRID_MODEL".to_owned(), model.to_owned()),
            ("TOKENGRID_GPU_TYPE".to_owned(), "A100".to_owned()),
        ];
        assert_eq!(vars(&pod.containers[0]), pair);
        let init = vars(&pod.init_containers.unwrap()[0]);
        assert_eq!(init[0], ("KEEP".to_owned(), "1".to_owned()));
        assert_eq!(init[1..], pair);
        assert_eq!(
            pod.containers[0].args.as_deref(),
            Some(&["$(TOKENGRID_MODEL)".to_owned()][..])
        );
        assert!(measurement_job(serde_json::json!({"kind": "Job"}), "lab", &env).is_err());
    }

    #[test]
    fn finds_a_dynamo_service_in_either_api_version() {
        let mut beta = serde_json::json!({"components": [
            {"name": "Frontend", "replicas": 1}, {"name": "decode", "replicas": 2}]});
        let mut alpha = serde_json::json!({"services": {"decode": {"replicas": 2}}});
        for spec in [&mut beta, &mut alpha] {
            assert_eq!(
                graph_replicas(spec, "decode").and_then(|v| as_count(v)),
                Some(2)
            );
            assert!(graph_replicas(spec, "encode").is_none());
            *graph_replicas(spec, "decode").unwrap() = 3.into();
            assert_eq!(
                graph_replicas(spec, "decode").and_then(|v| as_count(v)),
                Some(3)
            );
        }
        assert_eq!(beta["components"][0]["replicas"], 1);
    }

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
    fn changes_one_scorer_weight_and_nothing_else() {
        let config = "plugins:\n- type: prefix-cache-scorer\nschedulingProfiles:\n- name: default\n  plugins:\n  - pluginRef: queue-scorer\n    weight: 2 \n  # keep me\n  - pluginRef: prefix-cache-scorer\n    weight: 3\n  - pluginRef: unweighted\n";
        assert_eq!(
            scorer_weight(config, "prefix-cache-scorer").map(|w| w.1),
            Some(3)
        );
        assert_eq!(scorer_weight(config, "queue-scorer").map(|w| w.1), Some(2));
        assert!(scorer_weight(config, "unweighted").is_none());
        assert!(scorer_weight(config, "cache-scorer").is_none());
        let new = with_scorer_weight(config, "prefix-cache-scorer", 5).unwrap();
        assert_eq!(new, config.replace("weight: 3", "weight: 5"));
    }

    fn route_spec() -> serde_json::Value {
        serde_json::json!({"rules": [
            {"backendRefs": [{"name": "other", "port": 80}]},
            {"backendRefs": [{"name": "gpus", "port": 80, "weight": 100},
                             {"name": "provider", "port": 80, "weight": 0},
                             {"name": "unweighted", "port": 80}]},
        ]})
    }

    #[test]
    fn a_left_out_backend_weight_is_one() {
        let (at, weights) = backend_weights(&route_spec(), 1, "unweighted").unwrap();
        assert_eq!((at, weights), (2, vec![100, 0, 1]));
        assert!(backend_weights(&route_spec(), 2, "gpus").is_err());
        assert!(backend_weights(&route_spec(), 1, "nobody").is_err());
        let twice = serde_json::json!({"rules": [{"backendRefs": [{"name": "a"}, {"name": "a"}]}]});
        assert!(backend_weights(&twice, 0, "a").is_err());
    }

    #[test]
    fn a_weight_patch_tests_what_it_read_and_writes_one_weight() {
        assert_eq!(
            weight_patch(&route_spec(), 7, 1, "provider", 40).unwrap(),
            serde_json::json!([
                {"op": "test", "path": "/metadata/generation", "value": 7},
                {"op": "test", "path": "/spec/rules/1/backendRefs/1/name", "value": "provider"},
                {"op": "add", "path": "/spec/rules/1/backendRefs/1/weight", "value": 40},
            ])
        );
    }

    #[test]
    fn a_rule_is_never_drained_of_every_backend() {
        // Another backend still has weight, if only the default of 1.
        assert!(weight_patch(&route_spec(), 1, 1, "gpus", 0).is_ok());
        assert!(weight_patch(&route_spec(), 1, 0, "other", 0).is_err());
        let one_left = serde_json::json!({"rules": [{"backendRefs": [
            {"name": "a", "weight": 5}, {"name": "b", "weight": 0}]}]});
        assert!(weight_patch(&one_left, 1, 0, "a", 0).is_err());
        assert!(weight_patch(&one_left, 1, 0, "b", 0).is_ok());
    }

    #[test]
    fn a_gateway_name_picks_its_adapter() {
        assert_eq!(weight_target("gw", "a"), "gateway/gw/a");
        assert_eq!(weight_target("httproute/chat/0", "a"), "httproute/chat/0/a");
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
