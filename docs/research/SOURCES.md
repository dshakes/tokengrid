# Research sources

Collected 2026-12-29. Grades: **[V]** re-fetched and confirmed in a second pass,
**[P]** primary page read once, **[S]** secondary or search summary only — re-check
before quoting. Paper results are the authors' own, on their own baselines.

## Confirmed in a second pass [V]

- Fireworks, multi-region deployment (2026-09-28): 99.269% → 99.992% request success, observational; placement planned ahead of traffic. https://fireworks.ai/blog/multi-region-deployment
- a16z enterprise survey (2026-01-30, n=100 Global 2000 executives): 81% use 3+ model families (68% prior); LLM spend ~$7M → ~$11.6M expected. https://a16z.com/leaders-gainers-and-unexpected-winners-in-the-enterprise-ai-arms-race/
- llm-d v1.0 (2026-10-20): EPP hot standby shipped; active-active, request failover and migration are future work; no mention of multi-cluster. https://llm-d.ai/blog/llm-d-v1.0-state-of-the-art-inference-ready-for-day-2
- OpenAI incident, 2024-12-11: telemetry rollout overwhelmed Kubernetes API servers, DNS discovery broke, fix needed control-plane access. https://status.openai.com/incidents/ctrsv3lwd797/write-up
- Anthropic postmortem (2025-09-17): short-context requests routed to 1M-context servers, 16% of Sonnet 4 requests at the worst hour, held by sticky routing. https://www.anthropic.com/engineering/a-postmortem-of-three-recent-issues
- LiteLLM Rust gateway benchmark (2026-07-22, vendor-run, mock upstream): p99 added latency 0.7 ms Rust, 2.3 ms Portkey, 4.5 ms Bifrost, 257.7 ms Python. https://docs.litellm.ai/blog/rust-ai-gateway-benchmarks
- Modal (2026-05-12): GLOP LP solver over scraped prices; all optimizations together 2,000 s → 50 s spin-up (snapshots alone: 300 s → 50 s in one diagram, 4–10× typical). https://modal.com/blog/truly-serverless-gpus
- Cast AI (2026-04-21, vendor): GPU utilization averaged 5% across analyzed non-optimized clusters. https://cast.ai/press-release/2026-state-of-kubernetes-optimization-report/
- llm-d #2380, fleet-level multi-cluster RFC (opened 2026-08-26, open, not accepted). https://github.com/llm-d/llm-d/issues/2380
- llm-d #3296, draft Rust multi-cluster gateway framework (opened 2026-12-14, draft). https://github.com/llm-d/llm-d/issues/3296

## Provider capacity mechanics [P]

- Anthropic: rate limits and headers https://platform.claude.com/docs/en/api/rate-limits · service tiers https://platform.claude.com/docs/en/api/service-tiers · batch https://platform.claude.com/docs/en/build-with-claude/batch-processing · prompt caching https://platform.claude.com/docs/en/build-with-claude/prompt-caching · errors https://platform.claude.com/docs/en/api/errors · data retention https://platform.claude.com/docs/en/manage-claude/api-and-data-retention
- AWS Bedrock: service tiers https://docs.aws.amazon.com/bedrock/latest/userguide/service-tiers-inference.html · token burndown https://docs.aws.amazon.com/bedrock/latest/userguide/quotas-token-burndown.html · cross-region inference https://docs.aws.amazon.com/bedrock/latest/userguide/cross-region-inference.html · provisioned throughput https://docs.aws.amazon.com/bedrock/latest/userguide/prov-throughput.html · runtime metrics https://docs.aws.amazon.com/bedrock/latest/userguide/monitoring-runtime-metrics.html · prompt routing https://docs.aws.amazon.com/bedrock/latest/userguide/prompt-routing.html
- Google Vertex: dynamic shared quota https://docs.cloud.google.com/vertex-ai/generative-ai/docs/dynamic-shared-quota · batch https://docs.cloud.google.com/vertex-ai/generative-ai/docs/multimodal/batch-prediction-gemini · provisioned throughput [S] https://docs.cloud.google.com/vertex-ai/generative-ai/docs/use-provisioned-throughput
- Azure Foundry: provisioned throughput ("quota does not guarantee capacity") https://learn.microsoft.com/en-us/azure/foundry/openai/concepts/provisioned-throughput · spillover https://learn.microsoft.com/en-us/azure/foundry/openai/how-to/spillover-traffic-management
- OpenAI: rate limits https://developers.openai.com/api/docs/guides/rate-limits · batch https://developers.openai.com/api/docs/guides/batch · flex https://developers.openai.com/api/docs/guides/flex-processing · scale tier https://openai.com/api-scale-tier/
- Others: Groq https://console.groq.com/docs/rate-limits · Cerebras https://inference-docs.cerebras.ai/support/rate-limits · Fireworks https://docs.fireworks.ai/guides/quotas_usage/rate-limits · Together https://docs.together.ai/docs/serverless/rate-limits · Baseten https://docs.baseten.co/inference/model-apis/rate-limits-and-budgets
- GPU prices (retrieved 2026-12-29; volatile): Ornn index https://data.ornn.com/gpu-cloud-price-comparison · CoreWeave https://www.coreweave.com/pricing · Lambda https://lambda.com/pricing · AWS Capacity Blocks https://aws.amazon.com/ec2/capacityblocks/pricing/

## Operators [P unless marked]

- Fireworks Virtual Cloud https://fireworks.ai/blog/fireworks-virtual-cloud
- Baseten multi-cloud capacity management https://baseten.co/blog/how-we-built-multi-cloud-capacity-management
- Cloudflare high-performance LLMs https://blog.cloudflare.com/high-performance-llms/
- Together, 99.9% uptime for inference https://together.ai/blog/99-9-uptime-for-inference
- Google, GKE Inference Gateway for Vertex AI https://cloud.google.com/blog/products/containers-kubernetes/how-gke-inference-gateway-improved-latency-for-vertex-ai
- GKE multi-cluster inference gateway (preview) https://cloud.google.com/blog/products/containers-kubernetes/multi-cluster-gke-inference-gateway-helps-scale-ai-workloads
- Databricks, reliable LLM inference at scale https://www.databricks.com/blog/reliable-llm-inference-scale
- DeepSeek inference system overview https://raw.githubusercontent.com/deepseek-ai/open-infra-index/main/202502OpenSourceWeek/day_6_one_more_thing_deepseekV3R1_inference_system_overview.md
- Uber GenAI gateway https://www.uber.com/en-US/blog/genai-gateway/
- OpenAI load-balancing talk [S, video not watched] https://www.youtube.com/watch?v=sOB3HSiG8vo
- Cloudflare 2025-11-18 outage [S] https://blog.cloudflare.com/18-november-2025-outage/

## Open-source stack [P unless marked]

- llm-d architecture https://github.com/llm-d/llm-d/blob/main/docs/architecture/README.md · EPP https://llm-d.ai/docs/architecture/router/epp · autoscaling https://llm-d.ai/docs/architecture/autoscaling
- Gateway API Inference Extension https://github.com/kubernetes-sigs/gateway-api-inference-extension · endpoint-picker protocol https://github.com/kubernetes-sigs/gateway-api-inference-extension/blob/main/docs/proposals/004-endpoint-picker-protocol/README.md
- NVIDIA Dynamo v1.8 release notes https://docs.nvidia.com/dynamo/reference/releases/v1-8-0
- Engine metrics: vLLM https://docs.vllm.ai/en/latest/usage/metrics.html · SGLang https://docs.sglang.io/references/production_metrics.html
- Kueue https://github.com/kubernetes-sigs/kueue/releases · KAI Scheduler https://github.com/kai-scheduler/KAI-Scheduler/releases
- AWS field report on llm-d multi-cluster routing https://builder.aws.com/content/3KQJWpcEF69p94bPQW1UTC1GU6o/routing-llm-traffic-across-gpu-clusters-for-throughput-with-llm-d
- Cold-start breakdown (2026 preprint) https://arxiv.org/abs/2611.16180

## Gateways and market [P unless marked]

- LiteLLM routing https://docs.litellm.ai/docs/routing · security update, March 2026 https://docs.litellm.ai/blog/security-update-march-2026 · October 2026 compromise [S] https://www.helpnetsecurity.com/2026/10/22/litellm-compromised-supply-chain-attack-pypi-docker/
- Agent Router (formerly Envoy AI Gateway) release notes https://theagentrouter.ai/release-notes/
- agentgateway load balancing https://agentgateway.dev/docs/kubernetes/latest/llm/load-balancing/
- Kong AI Gateway load balancing https://developer.konghq.com/ai-gateway/load-balancing/
- OpenRouter provider selection https://openrouter.ai/docs/guides/routing/provider-selection · February 2026 outages [S] https://openrouter.ai/blog/openrouter-outages-on-february-17-and-19-2026
- Stripe to acquire OpenRouter https://stripe.com/newsroom/news/stripe-agrees-to-acquire-openrouter
- Azure API Management GenAI gateway https://learn.microsoft.com/en-us/azure/api-management/genai-gateway-capabilities
- TensorZero (archived 2026-06-12) https://github.com/tensorzero/tensorzero
- Modelplane https://modelplane.ai/blog/open-control-plane-for-inference
- Koi planner (2026 preprint) https://arxiv.org/abs/2610.24355

## Papers

Listed with arXiv ids in the first design draft (not published here); resolve as `https://arxiv.org/abs/<id>`.
Not peer reviewed as far as checked: queueing autoscaler (2609.20957),
ServiceDebt (2612.15521), Koi (2610.24355), cold-start breakdown (2611.16180).

## Standards [P unless marked]

- MCP specification https://modelcontextprotocol.io/specification/latest · A2A https://a2a-protocol.org/latest/ · Open Responses https://www.openresponses.org/
- OpenTelemetry GenAI semantic conventions (Development status [S]) https://github.com/open-telemetry/semantic-conventions-genai
- SPIFFE https://spiffe.io/docs/latest/spiffe-about/overview/ · Cedar https://docs.cedarpolicy.com/
- FOCUS 1.5 [S] https://www.finops.org/insights/introducing-focus-1-5/
- EU AI Act Article 26 https://artificialintelligenceact.eu/article/26/
- NVIDIA confidential containers [S] https://docs.nvidia.com/confidential-computing/containers/reference-architecture

## Not researched or not confirmed

SkyPilot/SkyServe, KubeAI, BentoML, Triton, Volcano, HAMi, Mistral, most
neocloud serving internals, SOC 2 / ISO 27001 / ISO 42001 control mappings,
hyperscaler on-demand GPU list prices, xAI serving architecture.

## Added in the December review (see FINDINGS.md)

Graded by the research passes that found them; most were read via a summarising
fetcher. arXiv ids resolve as `https://arxiv.org/abs/<id>`.

- Prior art for the grid analogy: token-flow market clearing 2605.09047 · Model Commitment 2609.09787 · Cap-and-Track (Meta) 2611.24891 · dual-price routing 2607.03948, 2611.34584, 2608.23986 · API-plus-GPU ILP 2603.26796
- Fleet planners with failure buffers: Meta RAS (SOSP'21), Meta Flux (OSDI'23), SageServe 2502.14617, Koi 2610.24355
- Evidence against heavy optimization: 2604.07472 (greedy vs exact MILP), 2607.16892 (robust sizing collapses to a quantile)
- Workload and incident facts: ServeGen and BurstGPT traces, 2609.25451 (restarts), 2511.07424 (incidents), TraceLab agent traces [S]
- Outage correlation: ICPE 2025 study 2501.12469 · same-model endpoint differences 2605.02821
- Availability: Route 53, Cloud DNS, Spanner, Bedrock and Vertex SLA pages · AWS Builders' Library on static stability and correlated failure · Cloudflare 18 Nov 2025 postmortem
- Upstream openings: llm-d-router #1907 (hub mode) · llm-d #2380, #3296 · Praxis AI and Praxis Grid https://github.com/praxis-proxy
- Competitors added: SkyPilot, Modelplane, Kthena, OME, KAITO, KubeAI, GPUStack, dstack, Red Hat AI 3.6, TrueFoundry, Cast AI, Anyscale, AWS HyperPod Global Inference Gateway
- Vendor note, not peer reviewed: Varshney and Kotra, task-level admission (Nodus Compute)

## Committed-capacity utilization (see CONCEPTS.md)

- Trough filling, known: Microsoft playbook https://learn.microsoft.com/en-us/ai/playbook/solutions/genai-gateway/reference-architectures/maximise-ptu-utilization · LiteLLM priority reservation https://docs.litellm.ai/docs/proxy/dynamic_rate_limit
- Sizing: Azure PTU sizing https://learn.microsoft.com/en-us/azure/foundry/openai/how-to/provisioned-throughput-sizing · tvaroska/capacity https://github.com/tvaroska/capacity · break-even analysis (secondary) https://www.beri.net/article/provisioned-throughput-pricing-break-even-azure-ptu-bedrock-vertex-gsu-2026 · arXiv 2612.15495 [S]
- Guarantees: chance-constrained overcommit, Cohen et al. 2019 https://pubsonline.informs.org/doi/abs/10.1287/mnsc.2018.3091 · ConServe 2410.01228 · HyGen 2501.14808
- Trough to peak: ShadowPrefill 2611.13176 · cache keep-alive 2607.19214 · 2606.29565 [S]
- Internal markets: Google Quota Marketplace 2607.09802 [S] · FOCUS issue #2371
- Pain evidence (weak): VentureBeat Oct 2026 survey · DoiT Bedrock anecdote · Harness 2026 [U]
- Output-training terms: Anthropic commercial terms D.4 · OpenAI services agreement 3.3(e) · Google service terms 17 · AWS service terms 50.5
- Reservation sizing with deferrable work (cloud): Waiting Game, SC 2020 · Hedge Your Bets, IC2E 2020 https://arxiv.org/abs/2004.04302 · Going Green for Less Green, ASPLOS 2024 · Shaved Ice, ICPE 2025 https://arxiv.org/abs/2503.10235 · To Reserve or Not to Reserve https://arxiv.org/abs/1305.5608
- Name check (2026-12-29, registries and search only; trademarks not queried): tokengrid conflict (DataRobot TokenGrid, tokengrid.ai, PyPI) · floodgate conflict · baseload crowded · loadfactor and capfactor clear
