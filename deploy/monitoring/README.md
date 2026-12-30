# What `tokengrid doctor` asks for

Tokengrid installs nothing. These are the pieces it reads, and one way to get each.

| Check | One way to pass it |
|---|---|
| GPU metrics (NVIDIA DCGM exporter) | The NVIDIA GPU Operator ships the exporter: `helm install gpu-operator nvidia/gpu-operator -n gpu-operator --create-namespace`. With the Prometheus Operator, add `--set dcgmExporter.serviceMonitor.enabled=true`. |
| Model server metrics (vLLM) | `vllm-podmonitor.yaml` here, or a plain scrape job on each pod's `/metrics`. |
| A first-token bucket at your target | Pass a `--ttft` that vLLM's histogram has. `doctor` lists the ones it finds. |
| Read and scale Deployments | The Role in `deploy/chart` is the least it needs. |

The joins Tokengrid uses assume DCGM series carry `Hostname` or `hostname`, `gpu`, `modelName` and `pod`
(or `exported_pod`), and vLLM series carry `pod` and `model_name`.
