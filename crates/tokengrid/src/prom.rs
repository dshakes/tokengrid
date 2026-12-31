//! Prometheus input. Read-only: four range queries.
//!
//! Verified against the local lab (fake GPU operator and llm-d-inference-sim) and one
//! AWS run (dcgm-exporter 4.10.0, vLLM 0.36.0). Label names differ between installs. The
//! joins assume DCGM series carry `Hostname` (or `hostname`), `gpu`, `modelName` and `pod` (or
//! `exported_pod`), and vLLM series carry `pod` and `model_name`. vLLM metric
//! names are from the vLLM documentation (design/metrics).

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::{STEP_SECS, Sample};

// dcgm-exporter 4.10 renamed the series and made it a ratio; older ones report percent.
pub const Q_GPU: &str = "avg_over_time(DCGM_FI_DEV_GPU_UTIL[5m]) \
     or avg_over_time(DCGM_FI_DEV_GPU_UTIL_RATIO[5m]) * 100";
/// AMD's device-metrics-exporter, with its `gpu_id` and `card_model` renamed to
/// the labels the join reads; `hostname` and `pod` already match. Metric:
/// <https://github.com/ROCm/device-metrics-exporter/blob/main/docs/configuration/metricslist.md>,
/// labels (always set, lower-cased):
/// <https://github.com/ROCm/device-metrics-exporter/blob/main/docs/configuration/configmap.md>.
/// Not run against AMD hardware. A `MetricsFieldPrefix` needs `--gpu-query`.
pub const Q_GPU_AMD: &str = "label_replace(label_replace(avg_over_time(gpu_gfx_activity[5m]), \
     \"gpu\", \"$1\", \"gpu_id\", \"(.*)\"), \"modelName\", \"$1\", \"card_model\", \"(.*)\")";

/// GPU makers with a built-in query.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum GpuVendor {
    Nvidia,
    Amd,
}

/// Write-once process configuration, so that every reader of the fleet (CLI,
/// agent, MCP server) uses the same query.
static GPU_QUERY: OnceLock<String> = OnceLock::new();

/// The GPU query the two flags select; NVIDIA when neither is given.
///
/// # Errors
/// When both are given, or the query is blank.
pub fn choose_gpu_query(query: Option<&str>, vendor: Option<GpuVendor>) -> Result<String> {
    Ok(match (query, vendor) {
        (Some(_), Some(_)) => bail!("give --gpu-query or --gpu-vendor, not both"),
        (Some(q), None) if q.trim().is_empty() => bail!("--gpu-query is empty"),
        (Some(q), None) => q.to_owned(),
        (None, Some(GpuVendor::Amd)) => Q_GPU_AMD.to_owned(),
        (None, Some(GpuVendor::Nvidia) | None) => Q_GPU.to_owned(),
    })
}

/// Set the GPU query for this process. Only the first call counts.
pub fn set_gpu_query(query: String) {
    let _ = GPU_QUERY.set(query);
}

/// The GPU query in use.
#[must_use]
pub fn gpu_query() -> &'static str {
    GPU_QUERY.get().map_or(Q_GPU, String::as_str)
}
/// Model servers whose metrics the queries can read. Every query in this crate is
/// written with vLLM's names; [`named`] rewrites them for the others just before a
/// query is sent, so there is one set of queries to keep right.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ModelServer {
    Vllm,
    /// Names from `SGLang`'s `observability/metrics_collector.py`; it labels series
    /// with `model_name` as vLLM does. Not run against an `SGLang` server.
    Sglang,
}

static MODEL_SERVER: OnceLock<ModelServer> = OnceLock::new();

/// Set the model server for this process. Only the first call counts.
pub fn set_model_server(server: ModelServer) {
    let _ = MODEL_SERVER.set(server);
}

/// The model server's name, for messages.
#[must_use]
pub fn model_server_name() -> &'static str {
    match MODEL_SERVER.get() {
        Some(ModelServer::Sglang) => "SGLang",
        _ => "vLLM",
    }
}

/// `query`, with vLLM's metric names replaced by `server`'s.
#[must_use]
pub fn named(query: &str, server: ModelServer) -> std::borrow::Cow<'_, str> {
    match server {
        ModelServer::Vllm => query.into(),
        ModelServer::Sglang => query
            .replace("vllm:num_requests_running", "sglang:num_running_reqs")
            .replace("vllm:num_requests_waiting", "sglang:num_queue_reqs")
            .replace("vllm:", "sglang:")
            .into(),
    }
}

fn sent(query: &str) -> std::borrow::Cow<'_, str> {
    named(
        query,
        MODEL_SERVER.get().copied().unwrap_or(ModelServer::Vllm),
    )
}

/// A model server that has never served a request exposes no token counter, so
/// fall back to a gauge it always exposes. Without this its GPU reads as unallocated.
///
/// A server that creates the counter on its first request shows it already above
/// zero, and `increase` cannot see tokens from before a series' first sample: the
/// first burst after every wake went uncounted, so the model was never woken for the
/// next one. The second term adds a newborn counter's first value, and only when the
/// pod was being scraped before the counter appeared, so a long-running server that
/// is scraped for the first time does not have its lifetime total read as one step.
pub const Q_TOKENS: &str = "sum by (pod, model_name) (increase(vllm:generation_tokens_total[5m])) \
     + (sum by (pod, model_name) ((min_over_time(vllm:generation_tokens_total[5m]) \
          unless vllm:generation_tokens_total offset 5m) \
          and on (pod) (max by (pod) (count_over_time(vllm:num_requests_running[5m])) \
            > max by (pod) (count_over_time(vllm:generation_tokens_total[5m])))) \
        or sum by (pod, model_name) (increase(vllm:generation_tokens_total[5m])) * 0) \
     or sum by (pod, model_name) (vllm:num_requests_running) * 0";
pub const Q_TTFT_ALL: &str = "sum by (pod) (increase(vllm:time_to_first_token_seconds_count[5m]))";

/// `le` must be one of vLLM's histogram bucket bounds, for example `1.0`.
#[must_use]
pub fn q_ttft_ok(le: &str) -> String {
    format!("sum by (pod) (increase(vllm:time_to_first_token_seconds_bucket{{le=\"{le}\"}}[5m]))")
}

#[derive(Debug, Deserialize)]
pub struct Series {
    pub metric: HashMap<String, String>,
    pub values: Vec<(f64, String)>,
}

#[derive(Deserialize)]
struct Data {
    result: Vec<Series>,
}

#[derive(Deserialize)]
struct Response {
    status: String,
    data: Option<Data>,
    error: Option<String>,
}

/// The four query results the observer needs.
#[derive(Debug, Default)]
pub struct Queried {
    pub gpu: Vec<Series>,
    pub tokens: Vec<Series>,
    pub ttft_ok: Vec<Series>,
    pub ttft_all: Vec<Series>,
}

fn step_of(ts: f64) -> i64 {
    // Prometheus timestamps fit i64 for any real date.
    #[allow(clippy::cast_possible_truncation)]
    let t = ts.round() as i64;
    t
}

fn value(v: &str) -> f64 {
    v.parse::<f64>()
        .ok()
        .filter(|x| x.is_finite())
        .unwrap_or(0.0)
}

/// Join GPU series to model-server series by pod name. A GPU held by a pod that
/// is not a model server is reported as unallocated.
#[must_use]
pub fn samples_from(q: &Queried) -> Vec<Sample> {
    let mut model_of: HashMap<&str, &str> = HashMap::new();
    let mut tokens: HashMap<(&str, i64), f64> = HashMap::new();
    for s in &q.tokens {
        let pod = s.metric.get("pod").map_or("", String::as_str);
        model_of.insert(pod, s.metric.get("model_name").map_or("", String::as_str));
        for (ts, v) in &s.values {
            *tokens.entry((pod, step_of(*ts))).or_default() += value(v);
        }
    }
    let by_pod = |series: &'_ [Series]| -> HashMap<(String, i64), f64> {
        let mut m = HashMap::new();
        for s in series {
            let pod = s.metric.get("pod").cloned().unwrap_or_default();
            for (ts, v) in &s.values {
                m.insert((pod.clone(), step_of(*ts)), value(v));
            }
        }
        m
    };
    let (ok, all) = (by_pod(&q.ttft_ok), by_pod(&q.ttft_all));

    let pod_of = |s: &'_ Series| -> String {
        let p = s
            .metric
            .get("exported_pod")
            .or_else(|| s.metric.get("pod"))
            .cloned()
            .unwrap_or_default();
        if model_of.contains_key(p.as_str()) {
            p
        } else {
            String::new()
        }
    };
    let mut gpus_per_pod: HashMap<(String, i64), f64> = HashMap::new();
    for s in &q.gpu {
        let pod = pod_of(s);
        for (ts, _) in &s.values {
            *gpus_per_pod.entry((pod.clone(), step_of(*ts))).or_default() += 1.0;
        }
    }

    let label = |s: &Series, k: &str| s.metric.get(k).cloned().unwrap_or_else(|| "?".to_owned());
    let mut out = Vec::new();
    for s in &q.gpu {
        let pod = pod_of(s);
        for (ts, _) in &s.values {
            let ts = step_of(*ts);
            let key = (pod.clone(), ts);
            let share = gpus_per_pod.get(&key).copied().unwrap_or(1.0).max(1.0);
            let tok = if pod.is_empty() {
                0.0
            } else {
                tokens.get(&(pod.as_str(), ts)).copied().unwrap_or(0.0) / share
            };
            let ttft_ok = match (ok.get(&key), all.get(&key)) {
                (Some(o), Some(a)) if *a > 0.0 && !pod.is_empty() => Some((o / a).clamp(0.0, 1.0)),
                _ => None,
            };
            out.push(Sample {
                ts,
                // `hostname` since dcgm-exporter 4.10.
                gpu: format!(
                    "{}/{}",
                    s.metric
                        .get("Hostname")
                        .or_else(|| s.metric.get("hostname"))
                        .cloned()
                        .unwrap_or_default(),
                    label(s, "gpu")
                ),
                gpu_type: label(s, "modelName"),
                model: model_of
                    .get(pod.as_str())
                    .map(|m| (*m).to_owned())
                    .unwrap_or_default(),
                pod: pod.clone(),
                tokens: tok,
                ttft_ok,
            });
        }
    }
    out
}

/// Parse one `query_range` response body.
///
/// # Errors
/// When the body is not valid JSON or Prometheus reports an error.
pub fn parse(body: &str) -> Result<Vec<Series>> {
    let r: Response =
        serde_json::from_str(body).context("prometheus response is not valid JSON")?;
    if r.status != "success" {
        bail!(
            "prometheus: {}",
            r.error.unwrap_or_else(|| "unknown error".to_owned())
        );
    }
    Ok(r.data.map(|d| d.result).unwrap_or_default())
}

/// Run the four queries over the last `hours`. A bearer token, if needed, is
/// read from the `PROM_TOKEN` environment variable and never logged.
///
/// # Errors
/// On a bad URL, a network or HTTP failure, or a Prometheus error.
pub async fn fetch(base: &str, hours: f64, le: &str) -> Result<Queried> {
    fetch_with(base, hours, le, gpu_query()).await
}

async fn fetch_with(base: &str, hours: f64, le: &str, gpu_query: &str) -> Result<Queried> {
    let url = reqwest::Url::parse(base)
        .context("--url is not a valid URL")?
        .join("api/v1/query_range")?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("--url must be http or https");
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_mins(1))
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let token = std::env::var("PROM_TOKEN").ok().filter(|t| !t.is_empty());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let end = i64::try_from(now)? / STEP_SECS * STEP_SECS;
    // Whole steps back from `end`, so the last point is at `end` and not up to a step before it.
    #[allow(clippy::cast_possible_truncation)]
    let start = end - (hours * 3600.0 / STEP_SECS as f64).ceil() as i64 * STEP_SECS;

    let run = async |query: String| -> Result<Vec<Series>> {
        let mut req = client.get(url.clone()).query(&[
            ("query", &*sent(&query)),
            ("start", &start.to_string()),
            ("end", &end.to_string()),
            ("step", &STEP_SECS.to_string()),
        ]);
        if let Some(t) = &token {
            req = req.bearer_auth(t);
        }
        let body = req.send().await?.error_for_status()?.text().await?;
        parse(&body)
    };
    let (gpu, tokens, ttft_ok, ttft_all) = tokio::try_join!(
        run(gpu_query.to_owned()),
        run(Q_TOKENS.to_owned()),
        run(q_ttft_ok(le)),
        run(Q_TTFT_ALL.to_owned()),
    )?;
    Ok(Queried {
        gpu,
        tokens,
        ttft_ok,
        ttft_all,
    })
}

/// Samples from one or more clusters. With several, or with a `name=URL`
/// label, GPUs and pods are prefixed with the cluster name so they stay distinct.
///
/// # Errors
/// As [`fetch`].
pub async fn samples(urls: &[String], hours: f64, le: &str) -> Result<Vec<Sample>> {
    let mut all = Vec::new();
    for (i, spec) in urls.iter().enumerate() {
        let (name, url) = match spec.split_once('=') {
            Some((n, u)) if !n.contains("://") => (n.to_owned(), u),
            _ if urls.len() > 1 => (format!("cluster-{}", i + 1), spec.as_str()),
            _ => (String::new(), spec.as_str()),
        };
        let mut found = samples_from(&fetch(url, hours, le).await?);
        if !name.is_empty() {
            for s in &mut found {
                s.gpu = format!("{name}/{}", s.gpu);
                if !s.pod.is_empty() {
                    s.pod = format!("{name}/{}", s.pod);
                }
            }
        }
        all.extend(found);
    }
    Ok(all)
}

/// Run one instant query and return the value of every series it yields.
/// `PROM_TOKEN`, when set, is sent as a bearer token and never logged.
///
/// # Errors
/// On a bad URL, a network or HTTP failure, or a Prometheus error.
pub async fn instant(base: &str, query: &str) -> Result<Vec<f64>> {
    Ok(instant_series(base, query)
        .await?
        .into_iter()
        .map(|(_, v)| v)
        .collect())
}

/// As [`instant`], with each series' labels.
///
/// # Errors
/// As [`instant`].
pub async fn instant_series(
    base: &str,
    query: &str,
) -> Result<Vec<(HashMap<String, String>, f64)>> {
    #[derive(Deserialize)]
    struct Instant {
        status: String,
        data: Option<InstantData>,
    }
    #[derive(Deserialize)]
    struct InstantData {
        result: Vec<InstantSeries>,
    }
    #[derive(Deserialize)]
    struct InstantSeries {
        #[serde(default)]
        metric: HashMap<String, String>,
        value: (f64, String),
    }
    let url = reqwest::Url::parse(base)
        .context("not a valid Prometheus URL")?
        .join("api/v1/query")?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("the Prometheus URL must be http or https");
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let mut req = client.get(url).query(&[("query", &*sent(query))]);
    if let Some(t) = std::env::var("PROM_TOKEN").ok().filter(|t| !t.is_empty()) {
        req = req.bearer_auth(t);
    }
    let body = req.send().await?.error_for_status()?.text().await?;
    let r: Instant =
        serde_json::from_str(&body).context("prometheus response is not valid JSON")?;
    if r.status != "success" {
        bail!("prometheus query failed");
    }
    Ok(r.data
        .map(|d| d.result)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|s| {
            let v = s.value.1.parse().ok()?;
            Some((s.metric, v))
        })
        .collect())
}

/// Fleet-wide share of requests whose first token met `le` over the last
/// `window_secs`. `None` when there were no requests to judge.
///
/// # Errors
/// As [`instant`].
pub async fn slo_share(base: &str, le: &str, window_secs: u64) -> Result<Option<f64>> {
    let query = format!(
        "sum(increase(vllm:time_to_first_token_seconds_bucket{{le=\"{le}\"}}[{window_secs}s])) \
         / sum(increase(vllm:time_to_first_token_seconds_count[{window_secs}s]))"
    );
    Ok(instant(base, &query)
        .await?
        .first()
        .copied()
        .filter(|v: &f64| v.is_finite()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Bucket, analyse};

    #[test]
    fn provider_rows_join_the_three_counters_per_route() {
        let at = |provider: &str, route: &str, v: f64| {
            let labels = [
                ("api_provider", provider),
                ("requested_model", "chat"),
                ("model_id", route),
            ];
            (labels.map(|(k, v)| (k.to_owned(), v.to_owned())).into(), v)
        };
        let rows = provider_rows([
            vec![at("openai", "a", 30.0), at("anthropic", "b", 10.0)],
            vec![at("openai", "a", 10.0)],
            vec![at("openai", "a", 900.0)],
        ]);
        // Sorted by provider. A route with no failures and no tokens still shows.
        assert_eq!(rows[0].provider, "anthropic");
        assert!((rows[0].requests - 10.0).abs() < 1e-9 && rows[0].failed_share == 0.0);
        let openai = &rows[1];
        assert!((openai.requests - 40.0).abs() < 1e-9);
        assert!((openai.failed_share - 0.25).abs() < 1e-9);
        assert!((openai.output_tokens - 900.0).abs() < 1e-9);
    }

    fn series(json: &str) -> Vec<Series> {
        parse(&format!(
            r#"{{"status":"success","data":{{"result":{json}}}}}"#
        ))
        .unwrap()
    }

    #[test]
    fn joins_gpus_to_model_servers_by_pod() {
        let q = Queried {
            gpu: series(
                r#"[{"metric":{"Hostname":"n1","gpu":"0","modelName":"A100","exported_pod":"p1"},"values":[[0,"50"],[300,"50"]]},
                    {"metric":{"Hostname":"n1","gpu":"1","modelName":"A100"},"values":[[0,"0"],[300,"0"]]},
                    {"metric":{"Hostname":"n1","gpu":"2","modelName":"A100","pod":"trainer"},"values":[[0,"90"]]}]"#,
            ),
            tokens: series(
                r#"[{"metric":{"pod":"p1","model_name":"m"},"values":[[0,"100"],[300,"0"]]}]"#,
            ),
            ttft_ok: series(r#"[{"metric":{"pod":"p1"},"values":[[0,"9"]]}]"#),
            ttft_all: series(r#"[{"metric":{"pod":"p1"},"values":[[0,"10"]]}]"#),
        };
        let r = analyse(&samples_from(&q), 0.3);
        assert!((r.slo_tokens - 90.0).abs() < 1e-6);
        assert!(
            (r.hours[&Bucket::Unallocated] * 12.0 - 3.0).abs() < 1e-6,
            "idle GPU twice, non-model pod once"
        );
        assert!((r.hours[&Bucket::ColdModel] * 12.0 - 1.0).abs() < 1e-6);
    }

    #[test]
    fn queries_are_renamed_for_the_model_server() {
        assert_eq!(named(Q_TOKENS, ModelServer::Vllm), Q_TOKENS);
        let q = named(Q_TOKENS, ModelServer::Sglang);
        assert!(!q.contains("vllm:") && q.contains("sglang:num_running_reqs"));
        assert_eq!(
            named(&q_ttft_ok("1.0"), ModelServer::Sglang),
            "sum by (pod) (increase(sglang:time_to_first_token_seconds_bucket{le=\"1.0\"}[5m]))"
        );
    }

    #[test]
    fn the_flags_select_the_gpu_query() {
        let pick = |q, v| choose_gpu_query(q, v);
        assert_eq!(pick(None, None).unwrap(), Q_GPU);
        assert_eq!(pick(None, Some(GpuVendor::Nvidia)).unwrap(), Q_GPU);
        assert_eq!(pick(None, Some(GpuVendor::Amd)).unwrap(), Q_GPU_AMD);
        assert_eq!(pick(Some("up"), None).unwrap(), "up");
        assert!(pick(Some(" "), None).is_err());
        assert!(pick(Some("up"), Some(GpuVendor::Amd)).is_err());
    }

    #[tokio::test]
    async fn a_custom_gpu_query_is_what_prometheus_is_asked() {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let seen = std::thread::spawn(move || {
            let body = r#"{"status":"success","data":{"result":[]}}"#;
            (0..4)
                .map(|_| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut buf = [0; 4096];
                    let n = stream.read(&mut buf).unwrap();
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                    String::from_utf8_lossy(&buf[..n]).into_owned()
                })
                .collect::<Vec<_>>()
        });
        fetch_with(&base, 1.0, "1.0", "my_gpu_busy").await.unwrap();
        let seen = seen.join().unwrap();
        assert!(seen.iter().any(|r| r.contains("query=my_gpu_busy&")));
        assert!(!seen.iter().any(|r| r.contains("DCGM")));
    }

    #[test]
    fn prometheus_errors_surface() {
        let e = parse(r#"{"status":"error","error":"bad query"}"#).unwrap_err();
        assert!(e.to_string().contains("bad query"));
        assert!(parse("not json").is_err());
    }
}

/// One route of a gateway to a provider, over a window.
#[derive(Debug, serde::Serialize)]
pub struct ProviderUse {
    pub provider: String,
    /// The model name callers ask the gateway for.
    pub model: String,
    /// The gateway's name for this route.
    pub route: String,
    pub requests: f64,
    pub failed: f64,
    pub failed_share: f64,
    pub output_tokens: f64,
}

/// What a `LiteLLM` gateway sent to each provider over the last `minutes`, hosted
/// APIs included: they expose no metrics of their own, the gateway in front does.
/// Empty when no gateway is scraped.
///
/// # Errors
/// As [`instant`].
pub async fn providers(base: &str, minutes: u64) -> Result<Vec<ProviderUse>> {
    providers_ago(base, minutes, 0).await
}

/// As [`providers`], for the window that ended `ago_secs` seconds ago.
///
/// # Errors
/// As [`instant`].
pub async fn providers_ago(base: &str, minutes: u64, ago_secs: u64) -> Result<Vec<ProviderUse>> {
    let by = "sum by (api_provider, requested_model, model_id)";
    let offset = if ago_secs == 0 {
        String::new()
    } else {
        format!(" offset {ago_secs}s")
    };
    let q = |metric: &str| format!("{by} (increase({metric}[{minutes}m]{offset}))");
    Ok(provider_rows([
        instant_series(base, &q("litellm_deployment_success_responses_total")).await?,
        instant_series(base, &q("litellm_deployment_failure_responses_total")).await?,
        instant_series(base, &q("litellm_output_tokens_metric_total")).await?,
    ]))
}

type Labelled = Vec<(HashMap<String, String>, f64)>;

/// One row per provider, model and route from the gateway's three counters:
/// successes, failures, output tokens. A request is a success or a failure.
fn provider_rows(counters: [Labelled; 3]) -> Vec<ProviderUse> {
    let mut rows: std::collections::BTreeMap<(String, String, String), ProviderUse> =
        std::collections::BTreeMap::new();
    for (field, series) in counters.into_iter().enumerate() {
        for (labels, v) in series {
            let get = |k: &str| labels.get(k).cloned().unwrap_or_default();
            let key = (get("api_provider"), get("requested_model"), get("model_id"));
            let row = rows.entry(key.clone()).or_insert(ProviderUse {
                provider: key.0,
                model: key.1,
                route: key.2,
                requests: 0.0,
                failed: 0.0,
                failed_share: 0.0,
                output_tokens: 0.0,
            });
            match field {
                0 => row.requests += v,
                1 => {
                    row.requests += v;
                    row.failed += v;
                }
                _ => row.output_tokens += v,
            }
        }
    }
    rows.into_values()
        .map(|mut r| {
            if r.requests > 0.0 {
                r.failed_share = r.failed / r.requests;
            }
            r
        })
        .collect()
}
