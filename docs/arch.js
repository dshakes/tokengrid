/* Architecture page diagrams. Plain SVG, no library. Names, tools, verbs and messages are
   taken from crates/tokengrid/src and deploy/chart; recorded facts come from data/run.js. */
(() => {
  const $ = (id) => document.getElementById(id);
  const TG = window.TG || {}, F = TG.facts || {}, md = window.TGD.md, esc = window.TGD.esc;
  const code = (s) => esc(s).replace(/`([^`]+)`/g, "<code>$1</code>");
  const src = (f) => `https://github.com/dshakes/tokengrid/blob/main/crates/tokengrid/src/${f}`;
  const still = matchMedia("(prefers-reduced-motion: reduce)").matches;
  const seg = (host, names, pick, start = 0) => {
    host.innerHTML = names.map((n, i) => `<button type="button" aria-pressed="${i === start}">${n}</button>`).join("");
    host.onclick = (e) => { const b = e.target.closest("button"); if (!b) return; [...host.children].forEach((x) => x.setAttribute("aria-pressed", x === b)); pick([...host.children].indexOf(b)); };
    pick(start);
  };
  const box = (id, x, y, w, h, t, sub, cls = "") => `<g class="n ${cls}" data-k="${id}" tabindex="0" role="button" aria-label="${esc(t)}"><rect class="box" x="${x}" y="${y}" width="${w}" height="${h}" rx="5"/><text class="t" x="${x + w / 2}" y="${y + (sub ? h / 2 - 2 : h / 2 + 5)}" text-anchor="middle">${esc(t)}</text>${sub ? `<text x="${x + w / 2}" y="${y + h / 2 + 15}" text-anchor="middle">${esc(sub)}</text>` : ""}</g>`;
  const keys = (svg, pick) => { svg.onclick = (e) => { const g = e.target.closest("[data-k]"); if (g) pick(g.dataset.k); }; svg.onkeydown = (e) => { if ((e.key === "Enter" || e.key === " ") && e.target.dataset.k) { e.preventDefault(); pick(e.target.dataset.k); } }; };

  /* ---------- 1. System map ---------- */
  (function map() {
    // id: [title, sub, x, y, w, h, group]
    const N = {
      claude: ["Claude API", "the model", 40, 20, 150, 54, "ext"], bill: ["Provider billing", "Anthropic · OpenAI", 210, 20, 160, 54, "ext"],
      perf: ["Load test", "inference-perf", 390, 20, 150, 54, "ext"], otlp: ["OTLP collector", "yours", 560, 20, 150, 54, "ext"],
      store: ["Journal store", "file · NATS JetStream", 730, 20, 170, 54, "ext"], mcpc: ["MCP clients", "other agents", 920, 20, 150, 54, "ext"],
      agent: ["Agents", "operate · fleet · investigate", 60, 150, 250, 56, "tg"], trace: ["Traces", "trace.rs", 560, 150, 150, 56, "tg"],
      journal: ["Journal", "hash chain", 730, 150, 170, 56, "tg"], mcp: ["MCP server", "read-only", 920, 150, 150, 56, "tg"],
      observe: ["Observe", "prom.rs · lib.rs", 60, 262, 150, 62, "tg"], measure: ["Measure", "curve.rs", 235, 262, 150, 62, "tg"],
      decide: ["Decide", "plan · replay · place", 410, 262, 230, 62, "tg"], gate: ["Gate", "code", 665, 262, 130, 62, "tg"],
      act: ["Apply", "verify", 815, 262, 120, 62, "tg"], adapters: ["Adapters", "k8s.rs", 955, 262, 115, 62, "tg"],
      prom: ["Prometheus", "DCGM · AMD · vLLM", 60, 420, 200, 56, "ev"], kube: ["Kubernetes API", "the only write path", 830, 420, 240, 56, "ev"],
      apps: ["Apps", "", 60, 548, 120, 56, "req"], gw: ["Gateway", "LiteLLM · HTTPRoute", 240, 548, 180, 56, "req"],
      router: ["Router", "llm-d · Dynamo", 470, 548, 170, 56, "req"], servers: ["Model servers", "vLLM · HPA · KEDA", 690, 548, 200, 56, "req"],
      batch: ["Batch", "Kueue", 950, 548, 120, 56, "req"],
    };
    // id: [path, class, label, lx, ly]
    const E = {
      e_claude: ["M115 150V74", "dc", "tool calls", 34, 102], e_bill: ["M330 74V104H520V262", "rd", "billed cost", 338, 98],
      e_perf: ["M440 74V112H330V262", "rd", "reports", 448, 98], e_trace: ["M635 150V74", "dc", "spans", 642, 116],
      e_journal: ["M815 150V74", "dc", "append", 822, 116], e_mcp: ["M995 74V150", "rd", "asks", 1002, 116],
      e_tools: ["M150 206V262", "rd", "read tools", 158, 240], e_ask: ["M290 206V232H730V262", "dc", "apply_change", 480, 226],
      e_read: ["M135 420V324", "rd", "PromQL · 5-minute steps", 142, 380], e_metrics: ["M760 548V500H200V476", "rd", "metrics", 470, 494],
      e_write: ["M1012 324V420", "dc", "one write · read back", 880, 380],
      w_gw: ["M900 476V520H330V548", "dc", "weights", 338, 538], w_rt: ["M900 476V520H555V548", "dc", "scorer", 563, 538],
      w_sv: ["M900 476V520H840V548", "dc", "replicas · bounds", 700, 538], w_bq: ["M1010 476V548", "dc", "quota", 1018, 520],
    };
    const P = {
      claude: ["The model the agents run on.", "agent.rs", "`ANTHROPIC_API_KEY`, or `ant auth login`", "Token and turn ceilings per run; the model never holds cluster credentials.", ""],
      bill: ["What each provider actually billed, read by `providers --billed`.", "billing.rs", "`ANTHROPIC_ADMIN_KEY`, `OPENAI_ADMIN_KEY`", "HTTPS only, except localhost. Read-only endpoints. See ADR 0007.", "billing"],
      perf: ["Stepped-rate load test reports, one directory per model and GPU type.", "curve.rs", "none: files on disk, or a Job the agent starts", "No report: the model is `unmeasured` and is left alone.", "measure"],
      otlp: ["One run is one trace; agent turns are `gen_ai` spans.", "trace.rs", "an OTLP endpoint in the environment", "Off unless the endpoint is set.", ""],
      store: ["Where the journal lives: a local file, or a NATS JetStream stream shared by several writers.", "journal.rs · journal/nats.rs", "`NATS_CREDS` or `NATS_TOKEN` for NATS", "Each line carries the hash of the one before. On NATS, a publish names the sequence it expects. See ADR 0008.", "journalNats"],
      mcpc: ["Other agents ask over the Model Context Protocol.", "mcp.rs", "standard input and output of the process", "Two tools, both read-only: `fleet_report`, `replica_advice`.", ""],
      agent: ["Claude with tools. Reads, plans, asks for one change, sees the result, decides the next.", "agent.rs", "the Claude API; no cluster credentials of its own", "Every change goes through the gate. Closed for the rest of the run after a rollback.", "rollback"],
      trace: ["Spans for every run, turn, tool call and write.", "trace.rs", "", "", ""],
      journal: ["One JSON line per run: plan events, the agent's transcript, the outcome.", "journal.rs", "a file path or a `nats://` URL", "If a change cannot be recorded, the loops stop acting and only propose.", ""],
      mcp: ["`tokengrid mcp` serves two read-only tools.", "mcp.rs", "the same Prometheus access as `prom`", "Cannot write.", ""],
      observe: ["Four range queries joined into one sample per GPU per five-minute step, then every GPU-step put in one bucket.", "prom.rs · lib.rs", "HTTP GET on Prometheus", "A missing series is an error, not a zero.", "aws"],
      measure: ["The highest rate at which p95 first-token latency still meets the target.", "curve.rs", "", "No passing step: capacity is zero and the model is not sized.", "measureJob"],
      decide: ["Replicas from forecast demand over measured capacity; replayed on recorded traffic; placed across clusters and GPU types by an integer program.", "advise.rs · forecast.rs · replay.rs · place.rs · gateway.rs · buy.rs", "", "A plan that replays worse than today is refused (exit 4).", "solver"],
      gate: ["Allows a change only if it is a step of the replayed plan or inside a range you gave, under the change limit, in the plan's order.", "agent.rs", "", "Deterministic. A refusal goes back to the agent as a tool error.", "fleetHalt"],
      act: ["Stale check, write, wait, replicas ready, latency check. Rolls back and stops on the first miss.", "apply.rs", "", "A failed rollback is an error, never a quiet event.", "rollback"],
      adapters: ["Turns a target name into one Kubernetes write: `hot`, `clusterqueue/q/flavor`, `gateway/name/route`, `httproute/name/rule/backend`, `epp/name/plugin`, `dgd/graph/service`, `hpa/`, `keda/`.", "k8s.rs", "the service account's Role", "Unknown target or negative value: refused.", "httproute"],
      prom: ["Yours. GPU use and type from the DCGM or AMD exporter, tokens and first-token latency from vLLM.", "", "read by Tokengrid over HTTP", "Unreachable: the cycle is skipped, nothing is written.", ""],
      kube: ["Truth for every target's current value; metrics lag the cluster.", "", "`get`, `patch`, `update` on the resources the chart flags enable", "No secrets, no pod create, no delete (except the measurement Job it made).", ""],
      apps: ["Your callers. Their requests never cross Tokengrid.", "", "", "", ""],
      gw: ["Yours. Tokengrid writes route weights: a LiteLLM route, or Gateway API `HTTPRoute` backend weights.", "", "`configmaps` get, update · `httproutes` get, list, patch", "Weights are raised before lowered; an all-zero rule is refused.", "httproute"],
      router: ["Yours. Tokengrid writes one scorer weight in the llm-d endpoint picker, or one service's replicas in a Dynamo graph.", "", "`configmaps` get, update · `dynamographdeployments` get, update", "", "dynamo"],
      servers: ["Yours. Deployments on reserved GPUs. Tokengrid writes replicas (zero is sleep) and HPA or KEDA bounds.", "", "`deployments/scale` get, patch, update", "A scale-up that does not become ready is rolled back.", "soak"],
      batch: ["Yours. Tokengrid writes the ClusterQueue quota per GPU flavor.", "", "`clusterqueues` get, update (off by default)", "Raised after serving frees GPUs, lowered before it takes them back.", ""],
      e_claude: ["Messages out, tool calls back. The model sees tool results, never the cluster.", "agent.rs", "", "", ""],
      e_bill: ["Cost reports for the hours you ask for, joined to the gateway's routes.", "billing.rs", "", "", "billing"],
      e_perf: ["p95 first-token latency per request rate, turned into a capacity curve.", "curve.rs", "", "", ""],
      e_trace: ["OTLP over HTTP.", "trace.rs", "", "", ""], e_journal: ["One appended line per run, printed to standard output first.", "journal.rs", "", "", "journalNats"],
      e_mcp: ["Tool calls in, JSON out.", "mcp.rs", "", "", ""],
      e_tools: ["The agent's read tools: `get_fleet_report`, `get_replica_advice`, `replay_proposal`, `plan_changes`, `get_latency`, `get_history`, `read_target`, `get_workload_status`, `get_setup_checks`, `get_provider_usage`.", "agent.rs", "", "", ""],
      e_ask: ["The agent's only way to change anything: `apply_change(target, to, reason)`.", "agent.rs", "", "The gate answers allowed or refused; the model cannot bypass it.", ""],
      e_read: ["Range queries at five-minute steps. Several Prometheus URLs merge into one fleet.", "prom.rs", "", "", ""],
      e_metrics: ["Scraped by your Prometheus, not by Tokengrid.", "", "", "", ""],
      e_write: ["One write per step, then a read back. The same path writes the old value on a rollback.", "apply.rs · k8s.rs", "", "", ""],
      w_gw: ["Route weights.", "k8s.rs", "", "", "xc"], w_rt: ["Scorer weight, or Dynamo service replicas.", "k8s.rs", "", "", "dynamo"],
      w_sv: ["Replicas, sleep and wake, autoscaler bounds.", "k8s.rs", "", "", "aws"], w_bq: ["Kueue quota.", "k8s.rs", "", "", ""],
    };
    const OFF = {
      loop: ["claude", "agent", "e_claude", "e_tools", "e_ask"],
      goal: [], fleet: [],
      read: ["gate", "act", "adapters", "e_ask", "e_write", "w_gw", "w_rt", "w_sv", "w_bq"],
      stop: Object.keys(N).filter((k) => ["tg", "ext"].includes(N[k][6])).concat(Object.keys(E).filter((k) => k !== "e_metrics")),
    };
    const MODES = [["loop", "Controller", "`run` on a loop, no model: plan, replay, apply, verify, every interval."], ["goal", "Agent toward a goal", "`operate` once, or `operate --every` in the chart's goal mode: the agent picks each change, the gate and the apply loop bound it."],
      ["fleet", "Fleet hub", "`operate-fleet` from one hub: several Prometheus URLs merge into one fleet, one kubeconfig context per cluster, one gate with ordered rollout across all of them."],
      ["read", "Investigate", "`investigate` and `ask`: the same evidence tools, and every change is refused. Nothing below the gate is reachable."],
      ["stop", "Tokengrid stopped", "Requests keep flowing. The last applied state keeps serving; nothing depends on the process being up."]];
    const svg = $("map"), rq = "M180 576H240M420 576H470M640 576H690";
    svg.innerHTML = `<title>Tokengrid system map</title>
      <text class="acc" x="150" y="112">DECISION PATH</text><rect class="plane" x="30" y="120" width="1060" height="228" rx="8" data-plane="1"/>
      <text class="t" x="335" y="176" data-plane="1">tokengrid</text><text x="335" y="194" data-plane="1">one binary</text>
      <text x="30" y="640">REQUEST PATH · yours, unchanged</text>
      <g class="ghost">${["prom", "kube", "gw", "router", "servers", "batch"].map((k) => `<rect class="box" x="${N[k][2] + 9}" y="${N[k][3] + 9}" width="${N[k][4]}" height="${N[k][5]}" rx="5"/>`).join("")}<text x="1088" y="640" text-anchor="end">× each cluster</text></g>
      ${Object.entries(E).map(([k, [d, c, l, lx, ly]]) => `<g class="e" data-k="${k}" tabindex="0" role="button" aria-label="${esc(l)}"><path class="hit" d="${d}"/><path class="${c}" d="${d}"/><text class="${c === "dc" ? "acc" : ""}" x="${lx}" y="${ly}">${esc(l)}</text></g>`).join("")}
      ${["M210 293H235", "M385 293H410", "M640 293H665", "M795 293H815", "M935 293H955"].map((d) => `<path class="flow" d="${d}" data-plane="1"/>`).join("")}
      <path class="rq" d="${rq}"/>${still ? "" : [0, 1.3, 2.6].map((b) => `<circle class="rqdot" r="4"><animateMotion dur="4s" begin="-${b}s" repeatCount="indefinite" path="M180 576H690"/></circle>`).join("")}
      ${Object.entries(N).map(([k, [t, s, x, y, w, h, g]]) => box(k, x, y, w, h, t, s, g)).join("")}`;
    let mode = "goal", sel = "gate";
    const paint = () => {
      const off = new Set(OFF[mode]);
      svg.classList.toggle("fleet", mode === "fleet");
      svg.querySelectorAll("[data-k]").forEach((g) => { g.classList.toggle("dim", off.has(g.dataset.k)); g.classList.toggle("sel", g.dataset.k === sel); });
      svg.querySelectorAll("[data-plane]").forEach((n) => n.classList.toggle("dim", mode === "stop"));
      $("map-cap").innerHTML = code(MODES.find((m) => m[0] === mode)[2]);
      const n = N[sel], p = P[sel], off1 = off.has(sel);
      const files = (p[1] || "").split(" · ").filter(Boolean).map((f) => `<a href="${src(f)}">${f}</a>`).join(" ");
      $("map-panel").innerHTML = `<h3>${esc(n ? n[0] : E[sel][2])}${off1 ? ` <span class="chip">not used in this mode</span>` : ""}</h3><p>${code(p[0])}</p>
        <dl>${files ? `<dt>Code</dt><dd>${files}</dd>` : ""}${p[2] ? `<dt>Needs</dt><dd>${code(p[2])}</dd>` : ""}${p[3] ? `<dt>Guard</dt><dd>${code(p[3])}</dd>` : ""}</dl>
        ${p[4] && typeof F[p[4]] === "string" ? `<p class="rec"><small>Recorded</small>${md(F[p[4]])}</p>` : ""}`;
    };
    keys(svg, (k) => { sel = k; paint(); });
    seg($("map-modes"), MODES.map((m) => m[1]), (i) => { mode = MODES[i][0]; paint(); }, 1);
  })();

  /* ---------- 2. The agent loop, replayed ---------- */
  (function agent() {
    const READ = ["get_fleet_report", "get_replica_advice", "replay_proposal", "plan_changes", "get_latency", "get_history", "read_target", "get_workload_status", "get_setup_checks", "get_provider_usage"];
    const rec = ((TG.operate || {}).operate || {}).transcript || [];
    const say = (text) => ({ kind: "say", text }), call = (tool, input) => ({ kind: "call", tool, input }), res = (tool, ok, output) => ({ kind: "result", tool, ok, output });
    const RUNS = [
      ["Recorded run", rec, `Recorded in the lab: ${rec.filter((e) => e.kind === "call").length} tool calls, three changes, all verified. Goal: “${esc(((TG.operate || {}).operate || {}).goal || "")}”`],
      ["The gate refuses", [say("The model asks for a change that is not in its plan."), call("plan_changes", { headroom: 0.2 }), res("plan_changes", true, '[{"target":"hot","from":3,"to":2}]'),
        call("apply_change", { target: "hot", to: 0, reason: "free all three GPUs" }), res("apply_change", false, "hot to 0 is not in your latest plan_changes and the engineer allowed no range for it"),
        call("apply_change", { target: "hot", to: 2, reason: "the planned step" }), res("apply_change", true, "applied and verified: hot is now 2, and the fleet still meets its latency target")],
      "The code path, not a recording: the refusal text is the gate's own, from `agent.rs`. The same check is in the unit tests."],
      ["A rollback", [call("apply_change", { target: "hot", to: 1, reason: "one replica looks enough" }), res("apply_change", false, "rolled back to 2: the share of requests inside the latency target fell below 0.95. No more changes are accepted in this run."),
        call("apply_change", { target: "tail-b", to: 0, reason: "try another" }), res("apply_change", false, "a change was rolled back or failed in this run: no more changes are accepted"),
        call("get_workload_status", { target: "hot" }), res("get_workload_status", true, "read-only: pods, phases, the scheduler's message"), call("finish", { goal_met: false }), res("finish", true, "recorded")],
      typeof F.rollback === "string" ? F.rollback : "The code path: after a rollback the gate is closed for the rest of the run."],
    ];
    const svg = $("ag");
    svg.innerHTML = `<title>The agent loop</title>
      <path class="e" data-e="m-t" d="M250 92H330"/><path class="e" data-e="t-ev" d="M430 150V214"/><path class="e" data-e="m-g" d="M190 124V176H600V124"/>
      <path class="e" data-e="g-a" d="M670 92H730"/><path class="e" data-e="a-c" d="M850 92H910"/><path class="e" data-e="a-j" d="M790 124V214"/><path class="e" data-e="y-m" d="M70 92H130"/>
      ${[["you", 10, 60, 60, 64, "You", "goal"], ["model", 130, 60, 120, 64, "Model", "Claude"], ["tools", 330, 34, 200, 116, "Read tools", READ.length + " of them"], ["gate", 600, 60, 70, 64, "Gate", "code"],
        ["apply", 730, 60, 120, 64, "Apply loop", "verify"], ["cluster", 910, 60, 120, 64, "Cluster", "yours"], ["evid", 330, 214, 200, 50, "Evidence", "Prometheus · journal"], ["jrnl", 730, 214, 120, 50, "Journal", "hash chain"]]
        .map(([k, x, y, w, h, t, s]) => `<g data-n="${k}"><rect class="box" x="${x}" y="${y}" width="${w}" height="${h}" rx="5"/><text class="t" x="${x + w / 2}" y="${y + h / 2 - 2}" text-anchor="middle">${t}</text><text x="${x + w / 2}" y="${y + h / 2 + 15}" text-anchor="middle">${s}</text></g>`).join("")}
      <text x="600" y="196" text-anchor="middle" class="acc">apply_change · the only way down</text>`;
    let run = 0, k = 0, timer = 0;
    const paint = () => {
      const T = RUNS[run][1], e = T[k] || {}, act = e.tool === "apply_change", fin = e.tool === "finish";
      const bad = e.kind === "result" && e.ok === false, ok = e.kind === "result" && act && e.ok;
      const on = new Set(e.kind === "say" ? ["model"] : fin ? ["model", "apply", "jrnl", "a-j", "m-g", "gate", "g-a"] : act ? (bad && /not in your|rolled back or failed|limit of|first:/.test(e.output) ? ["model", "gate", "m-g"] : ["model", "gate", "apply", "cluster", "m-g", "g-a", "a-c"]) : ["model", "tools", "evid", "m-t", "t-ev"]);
      if (k === 0 && run === 0) { on.add("you"); on.add("y-m"); }
      svg.querySelectorAll("[data-n]").forEach((g) => { const o = on.has(g.dataset.n); g.querySelector("rect").setAttribute("class", "box" + (o ? (bad ? " bad" : ok ? " ok" : " on") : "")); g.classList.toggle("dim", !o); });
      svg.querySelectorAll("[data-e]").forEach((p) => p.setAttribute("class", "e" + (on.has(p.dataset.e) ? (bad ? " bad" : ok ? " ok" : " on") : "")));
      const body = e.kind === "say" ? esc(e.text) : e.kind === "call" ? `<code>${esc(e.tool)}(${esc(JSON.stringify(e.input || {}).slice(1, -1).slice(0, 220))})</code>` : `<code>${esc(String(e.output).slice(0, 260))}${String(e.output).length > 260 ? "…" : ""}</code>`;
      $("ag-line").innerHTML = `<small class="${bad ? "bad" : ok ? "ok" : ""}">${k + 1} of ${T.length} · ${e.kind === "say" ? "the model says" : e.kind === "call" ? "the model calls" : bad ? "refused or failed" : "result"}</small><p>${body}</p>`;
      svg.querySelector('[data-n="tools"] text:last-child').textContent = on.has("tools") && e.tool ? e.tool : READ.length + " of them";
      $("ag-cap").innerHTML = run === 2 ? md(RUNS[run][2]) : code(RUNS[run][2]);
      $("ag-range").max = T.length - 1; $("ag-range").value = k;
      // On a narrow screen the diagram scrolls sideways: keep the active end of the path in view.
      const sc = svg.parentNode, hot = svg.querySelector(act || fin ? '[data-n="gate"]' : e.kind === "say" ? '[data-n="model"]' : '[data-n="tools"]');
      if (sc.scrollWidth > sc.clientWidth && hot) { const b = hot.getBoundingClientRect(), c = sc.getBoundingClientRect(); sc.scrollLeft += b.left - c.left - (c.width - b.width) / 2; }
    };
    const go = (n) => { k = Math.max(0, Math.min(RUNS[run][1].length - 1, n)); paint(); };
    const stop = () => { clearInterval(timer); timer = 0; $("ag-play").textContent = "Play"; };
    $("ag-prev").onclick = () => { stop(); go(k - 1); }; $("ag-next").onclick = () => { stop(); go(k + 1); }; $("ag-range").oninput = (e) => { stop(); go(+e.target.value); };
    $("ag-play").onclick = () => { if (timer) return stop(); if (k >= RUNS[run][1].length - 1) k = -1; $("ag-play").textContent = "Pause"; timer = setInterval(() => { if (k >= RUNS[run][1].length - 1) return stop(); go(k + 1); }, 1100); };
    seg($("ag-runs"), RUNS.map((r) => r[0]), (i) => { stop(); run = i; go(0); });
    const t = (id, head, rows) => ($(id).innerHTML = `<tr>${head.map((h) => `<th>${h}</th>`).join("")}</tr>` + rows.map((r) => `<tr>${r.map((c, i) => `<td>${i ? code(c) : `<b>${code(c)}</b>`}</td>`).join("")}</tr>`).join(""));
    t("ag-kinds", ["Agent", "Command", "Tools", "Can it change anything?"], [
      ["Operator", "`operate \"<goal>\"`, `operate --every`", "the ten read tools, `apply_change`, `measure_capacity`, `finish`", "one gated, verified change at a time, with `--approve`"],
      ["Fleet operator", "`operate-fleet`", "the same, over every cluster given", "yes; a model's steps only in the plan's order: grow, move traffic, shrink"],
      ["Investigator", "`investigate`", "the same read tools", "no: every change is refused"],
      ["Question answering", "`ask`", "`get_fleet_report`, `get_replica_advice`, `replay_proposal`", "no"],
      ["Capacity agent", "`--agent` on `--advise` or `run`", "the three evidence tools and `submit_proposal`", "it proposes a headroom; code replays it and applies the checked plan"],
    ]);
  })();

  /* ---------- 3. Module map ---------- */
  (function modules() {
    // name: [lines, group, purpose, entry points, depends on]
    const M = {
      "prom.rs": [591, 0, "Range queries to Prometheus, joined into `Sample`s; GPU query presets for NVIDIA and AMD.", "`fetch`, `samples`, `providers`, `slo_share`", ["lib.rs"]],
      "lib.rs": [365, 0, "`Sample`, `Report` and `analyse`: every GPU-step in exactly one bucket.", "`analyse`, `STEP_SECS`", []],
      "billing.rs": [580, 0, "Billed cost from the Anthropic and OpenAI admin APIs, joined to gateway routes.", "`billed`, `report`", ["gateway.rs", "prom.rs", "trace.rs"]],
      "curve.rs": [261, 1, "Capacity curve from a stepped load test report.", "`Curve`, `fit`, `load_dir`", []],
      "forecast.rs": [455, 2, "Season found by autocorrelation; a split-conformal margin from past under-forecasts.", "`Forecast::learn`, `peak`, `ahead`", ["lib.rs"]],
      "advise.rs": [387, 2, "Replicas per model from demand over capacity, with GPUs per replica.", "`advise_with`, `Advice`, `Change`", ["curve.rs", "forecast.rs", "lib.rs"]],
      "replay.rs": [352, 2, "Replays a plan against the recorded window; backtests the forecast.", "`replay`, `backtest`", ["advise.rs", "curve.rs", "forecast.rs"]],
      "place.rs": [882, 2, "Placement across clusters and GPU types: an integer program, greedy as the fallback.", "`place`, `Placement`", ["advise.rs", "curve.rs", "forecast.rs", "lib.rs"]],
      "gateway.rs": [188, 2, "Cheapest route split that meets a demand.", "`split`, `Route`", []],
      "buy.rs": [182, 2, "What to reserve, from steady demand and prices.", "`buy`", ["curve.rs", "lib.rs"]],
      "agent.rs": [1435, 3, "The agents, their tools, the gate and the transcript.", "`operate`, `ask`, `Gate`, `Operation`", ["advise.rs", "apply.rs", "curve.rs", "forecast.rs", "replay.rs", "lib.rs", "trace.rs"]],
      "mcp.rs": [92, 3, "Two read-only MCP tools.", "`serve`", ["advise.rs", "curve.rs", "prom.rs", "lib.rs"]],
      "apply.rs": [370, 4, "One change, verified: stale check, write, settle, readiness, latency, rollback.", "`run`, `ordered`, `Step`, `Adapter`, `Verifier`", ["trace.rs"]],
      "k8s.rs": [1041, 4, "The adapters: one Kubernetes write per target type.", "`Deployments` (implements `Adapter`)", ["apply.rs"]],
      "journal.rs": [323, 5, "Hash-chained journal; `append`, `verify`, and the `Unrecorded` marker.", "`append`, `verify`, `recent`", []],
      "journal/nats.rs": [422, 5, "The same chain on a NATS JetStream stream, with several writers.", "`open`, `append`, `verify`, `recent`", ["journal.rs"]],
      "trace.rs": [68, 5, "OpenTelemetry spans over OTLP.", "`init`, `span`, `flush`", []],
      "main.rs": [2457, 6, "The CLI, the controller loops and the fast path.", "20 commands", ["everything"]],
    };
    const G = ["Observe", "Measure", "Decide", "Agents", "Act", "Record", "Entry"], names = Object.keys(M);
    const cols = G.map((_, g) => names.filter((n) => M[n][1] === g)), W = 150, H = 46, pos = {};
    cols.forEach((c, g) => c.forEach((n, i) => (pos[n] = [14 + g * 156, 40 + i * 62])));
    const max = Math.max(...names.map((n) => M[n][0])), svg = $("mods");
    const edges = names.flatMap((a) => M[a][4].filter((b) => pos[b]).map((b) => [a, b]));
    svg.innerHTML = `<title>Modules and their dependencies</title>${G.map((g, i) => `<text x="${14 + i * 156}" y="22">${g.toUpperCase()}</text>`).join("")}
      ${edges.map(([a, b]) => { const [x1, y1] = pos[a], [x2, y2] = pos[b], l = x2 < x1, sx = l ? x1 : x1 + W, ex = l ? x2 + W : x2, same = x1 === x2;
        return `<path class="dep" data-a="${a}" data-b="${b}" d="${same ? `M${x1} ${y1 + H / 2}C${x1 - 16} ${y1 + H / 2} ${x1 - 16} ${y2 + H / 2} ${x2} ${y2 + H / 2}` : `M${sx} ${y1 + H / 2}C${(sx + ex) / 2} ${y1 + H / 2} ${(sx + ex) / 2} ${y2 + H / 2} ${ex} ${y2 + H / 2}`}"/>`; }).join("")}
      ${names.map((n) => { const [x, y] = pos[n]; return `<g class="n" data-k="${n}" tabindex="0" role="button" aria-label="${n}, ${M[n][0]} lines"><rect class="box" x="${x}" y="${y}" width="${W}" height="${H}" rx="5"/><text class="t" x="${x + 10}" y="${y + 20}">${n}</text><rect class="bar" x="${x + 10}" y="${y + 30}" width="${Math.max(4, (W - 62) * M[n][0] / max)}" height="4" rx="2"/><text x="${x + W - 10}" y="${y + 36}" text-anchor="end">${M[n][0]}</text></g>`; }).join("")}`;
    const pick = (k) => {
      const [lines, g, what, api, deps] = M[k], used = names.filter((n) => M[n][4].includes(k));
      const near = new Set([k, ...deps, ...used]);
      svg.querySelectorAll(".n").forEach((n) => { n.classList.toggle("sel", n.dataset.k === k); n.classList.toggle("dim", k !== "main.rs" && !near.has(n.dataset.k)); });
      svg.querySelectorAll(".dep").forEach((p) => p.setAttribute("class", "dep" + (p.dataset.a === k ? " out" : p.dataset.b === k ? " in" : "")));
      $("mods-panel").innerHTML = `<h3><a href="${src(k)}">${k}</a> <span class="chip">${G[g]} · ${lines} lines</span></h3><p>${code(what)}</p>
        <dl><dt>Entry points</dt><dd>${code(api)}</dd><dt>Depends on</dt><dd>${deps.length ? deps.map((d) => `<code>${d}</code>`).join(" ") : "nothing in the crate"}</dd><dt>Used by</dt><dd>${used.length ? used.map((d) => `<code>${d}</code>`).join(" ") + " <code>main.rs</code>" : "<code>main.rs</code>"}</dd></dl>`;
    };
    keys(svg, pick); pick("apply.rs");
    $("mods-total").textContent = `${names.length} files, ${names.reduce((s, n) => s + M[n][0], 0).toLocaleString("en")} lines of Rust, tests included.`;
  })();

  /* ---------- 4. Sequences ---------- */
  (function sequences() {
    const S = [
      ["One controller cycle", ["Controller", "Prometheus", "Planner", "Apply loop", "Cluster", "Journal"], [
        [0, 1, "range queries", "`run` wakes every interval and reads GPU use, tokens and first-token latency at five-minute steps."],
        [0, 2, "samples, curves", "The planner sizes each model from forecast demand over measured capacity, plus headroom."],
        [2, 2, "replay", "The plan is replayed against the recorded window. If it would have served worse than today, the cycle ends here."],
        [2, 3, "steps, ordered", "Steps are ordered so GPUs are freed before they are needed."],
        [3, 4, "one change at a time", "Each step goes through the verified write shown in the next sequence."],
        [3, 5, "events", "The record is printed first, then appended. If the append fails, the loop stops acting and only proposes."],
        [0, 0, "sleep", "Until the next interval. After a rollback, later cycles only propose until a person looks."]]],
      ["A verified write, and a rollback", ["Apply loop", "Adapter", "Cluster", "Prometheus", "Journal"], [
        [0, 1, "get", "Read the target. If it is not at the value the plan started from, the step is `stale` and skipped, never forced."],
        [1, 2, "set", "One write through the adapter for that target type."],
        [0, 0, "settle", "Wait the settle time."],
        [0, 2, "replicas ready?", "A scale-up must have every new replica ready, or the scheduler's reason is recorded."],
        [0, 3, "latency inside target?", "The share of requests inside the first-token target over the settle window."],
        [0, 1, "set old value", "A miss writes the old value back through the same adapter.", "bad"],
        [0, 4, "rolled_back", "The event is recorded and the run stops. A rollback write that fails is an error with a non-zero exit.", "bad"]]],
      ["The fast path between cycles", ["Controller", "Prometheus", "Apply loop", "Cluster"], [
        [0, 1, "every N seconds", "With `run --react N`, a short query between five-minute cycles: are requests queueing on a model?"],
        [0, 2, "one more replica", "A queue adds one replica, up to `--react-max`. Nothing is removed on this path."],
        [2, 3, "set · ready?", "Judged on readiness: latency needs a longer window than the fast path has."],
        [0, 1, "--wake-on metric", "A gateway metric you name shows a request for a model that is asleep."],
        [0, 2, "wake", "The model is woken. Requests in the gap fail or wait at the gateway."]]],
      ["A model moved across two clusters", ["Agent", "Gate", "West", "Gateway", "East", "Journal"], [
        [0, 1, "plan_changes", "`operate-fleet` plans over every cluster given. The gate keeps the plan's order per model."],
        [1, 2, "grow", "First the destination gets capacity, and it is verified there."],
        [1, 3, "raise west's weight", "Then traffic moves: the new weight is raised before the old one is lowered."],
        [1, 3, "lower east's weight", "A stop part-way leaves too much capacity, never too little."],
        [1, 4, "shrink", "Last, the source is reduced. A step asked for out of order is refused."],
        [0, 5, "one record", "One journal entry for the whole run. A rollback in any cluster stops changes in all of them."]]],
      ["A journal append on NATS", ["Tokengrid", "JetStream", "Another writer"], [
        [0, 1, "last entry?", "Read the stream's last line: its sequence and its hash."],
        [0, 1, "publish · expect seq n", "The new line carries the hash of the last one and names the sequence it expects to follow."],
        [2, 1, "publish", "Another writer got there first.", "bad"],
        [1, 0, "wrong last sequence", "The stream refuses the publish: the chain would have forked.", "bad"],
        [0, 1, "re-link, retry", "Read the new last line, link to it and publish again, up to 16 times."],
        [1, 0, "ack", "Stored on the replicas you asked for with `--journal-replicas`."]]],
      ["The agent measures a model", ["Agent", "Gate", "Cluster", "Job", "Model"], [
        [0, 1, "measure_capacity", "A model with no capacity curve cannot be sized. The agent may ask for one measurement per run."],
        [1, 2, "create Job", "Only for a model the metrics show. Inside the cluster it is a Job; from the CLI, the program you pass with `--measure-cmd`, no shell."],
        [3, 4, "stepped load", "Real load on that model for several minutes."],
        [1, 3, "read log", "The report is read from the Job's log and fitted into a curve."],
        [1, 2, "delete Job", "The Job it made is the one thing Tokengrid may delete."],
        [1, 0, "curve", "The agent plans again with the model now sized."]]],
    ];
    const svg = $("sq"), IDS = ["cycle", "write", "fast", "fleet", "nats", "measure"];
    let cur = 0, k = 0, timer = 0;
    const draw = () => {
      const [, L, M] = S[cur], w = 1040 / L.length, x = (i) => 30 + w / 2 + i * w, y = (r) => 96 + r * 38;
      svg.setAttribute("viewBox", `0 0 1100 ${y(M.length) + 4}`);
      svg.innerHTML = `<title>${esc(S[cur][0])}</title><defs><marker id="ah2" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto"><path d="M0 0L10 5L0 10z" fill="context-stroke"/></marker></defs>` +
        L.map((n, i) => `<line class="life" x1="${x(i)}" y1="56" x2="${x(i)}" y2="${y(M.length) - 10}"/><rect class="box" x="${x(i) - 70}" y="16" width="140" height="36" rx="5"/><text class="t" x="${x(i)}" y="39" text-anchor="middle">${n}</text>`).join("") +
        M.map(([a, b, l, , c], r) => `<g data-r="${r}" class="${c || ""}"><path class="msg" marker-end="url(#ah2)" d="${a === b ? `M${x(a)} ${y(r) - 10}h34v16H${x(a) + 5}` : `M${x(a)} ${y(r)}H${x(b) + (b > a ? -5 : 5)}`}"/><text x="${a === b ? x(a) + 42 : (x(a) + x(b)) / 2}" y="${a === b ? y(r) + 2 : y(r) - 8}" text-anchor="${a === b ? "start" : "middle"}">${esc(l)}</text></g>`).join("");
      $("sq-range").max = M.length - 1;
    };
    const go = (n) => {
      const M = S[cur][2]; k = Math.max(0, Math.min(M.length - 1, n)); $("sq-range").value = k;
      svg.querySelectorAll("[data-r]").forEach((g) => { const r = +g.dataset.r; g.classList.toggle("later", r > k); g.classList.toggle("now", r === k); });
      $("sq-cap").innerHTML = `<b>${k + 1} of ${M.length}.</b> ${code(M[k][3])}`;
    };
    const stop = () => { clearInterval(timer); timer = 0; $("sq-play").textContent = "Play"; };
    $("sq-prev").onclick = () => { stop(); go(k - 1); }; $("sq-next").onclick = () => { stop(); go(k + 1); }; $("sq-range").oninput = (e) => { stop(); go(+e.target.value); };
    $("sq-play").onclick = () => { if (timer) return stop(); if (k >= S[cur][2].length - 1) go(0); $("sq-play").textContent = "Pause"; timer = setInterval(() => { if (k >= S[cur][2].length - 1) return stop(); go(k + 1); }, 1300); };
    const at = Math.max(0, IDS.indexOf(location.hash.replace("#seq-", "")));
    seg($("sq-which"), S.map((s) => s[0]), (i) => { stop(); cur = i; draw(); go(S[i][2].length - 1); if (location.hash.startsWith("#seq")) history.replaceState(null, "", "#seq-" + IDS[i]); }, at);
    if (location.hash.startsWith("#seq-")) $("seq").scrollIntoView();
    addEventListener("hashchange", () => { const i = IDS.indexOf(location.hash.replace("#seq-", "")); if (i >= 0) { $("sq-which").children[i].click(); $("seq").scrollIntoView(); } });
  })();
})();
