// Shared by every page: the theme switch, copy buttons on code, and the diagrams (window.TGD).
// Diagrams are inline SVG built here; pages pass in the recorded numbers. No dependencies.
(function () {
  const root = document.documentElement, saved = localStorage.getItem("tg-theme");
  if (saved) root.dataset.theme = saved;
  const btn = document.getElementById("theme");
  // Phone widths: the links fold into a menu under the bar.
  const bar = document.querySelector("header.nav"), links = bar && bar.querySelector("nav");
  if (links) {
    const menu = document.createElement("button");
    menu.className = "icon-btn menu"; menu.textContent = "☰";
    menu.setAttribute("aria-label", "Menu"); menu.setAttribute("aria-expanded", "false");
    const set = (open) => { bar.classList.toggle("open", open); menu.setAttribute("aria-expanded", open); menu.textContent = open ? "✕" : "☰"; };
    menu.onclick = () => set(!bar.classList.contains("open"));
    links.onclick = () => set(false);
    bar.querySelector(".wrap").append(menu);
  }
  if (btn) btn.onclick = () => {
    const dark = root.dataset.theme ? root.dataset.theme === "dark" : matchMedia("(prefers-color-scheme: dark)").matches;
    root.dataset.theme = dark ? "light" : "dark";
    localStorage.setItem("tg-theme", root.dataset.theme);
  };
  window.addCopy = (scope) => scope.querySelectorAll(".codebox").forEach((box) => {
    if (box.querySelector(".copy")) return;
    const b = document.createElement("button");
    b.className = "copy"; b.type = "button"; b.textContent = "Copy";
    b.onclick = () => navigator.clipboard.writeText(box.querySelector("pre").innerText).then(() => { b.textContent = "Copied"; setTimeout(() => (b.textContent = "Copy"), 1400); });
    box.appendChild(b);
  });

  const still = matchMedia("(prefers-reduced-motion: reduce)").matches;
  const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c]));
  const md = (s) => esc(s).replace(/`([^`]+)`/g, "<code>$1</code>").replace(/\*\*([^*]+)\*\*/g, "<b>$1</b>");
  const box = (x, y, w, h, t, sub, cls, attr) =>
    `<g ${attr || ""}><rect class="box ${cls || ""}" x="${x}" y="${y}" width="${w}" height="${h}" rx="4"/>` +
    `<text class="t" x="${x + w / 2}" y="${y + h / 2 + (sub ? -2 : 5)}" text-anchor="middle">${t}</text>` +
    (sub ? `<text x="${x + w / 2}" y="${y + h / 2 + 15}" text-anchor="middle">${sub}</text>` : "") + `</g>`;
  // Dots that travel along a path. With reduced motion they are placed once and left.
  const flow = (svg, sel, n, secs, cls, r, live) => {
    const path = svg.querySelector(sel); if (!path) return;
    const len = path.getTotalLength(), dots = [];
    for (let i = 0; i < n; i++) {
      const c = document.createElementNS("http://www.w3.org/2000/svg", "circle");
      c.setAttribute("r", r); c.setAttribute("class", cls); path.after(c); dots.push(c);
    }
    const put = (t) => dots.forEach((c, i) => {
      const p = path.getPointAtLength(((t / secs + i / n) % 1) * len);
      c.setAttribute("cx", p.x); c.setAttribute("cy", p.y);
      c.style.opacity = live && !live() ? 0 : 1;
    });
    put(0);
    if (!still) { const tick = (ms) => { put(ms / 1000); requestAnimationFrame(tick); }; requestAnimationFrame(tick); }
  };
  // A list of steps with previous/next, arrow keys and click; calls show(i) on every move.
  const stepper = (host, steps, show) => {
    host.innerHTML = `<ol class="steplist">${steps.map((s) => `<li tabindex="0"><span>${md(s.text)}</span></li>`).join("")}</ol>` +
      `<div class="stepper" style="margin-top:12px"><button type="button" aria-label="Previous step">←</button><button type="button" aria-label="Next step">→</button><span class="cap"></span></div>`;
    const lis = [...host.querySelectorAll("li")], cap = host.querySelector(".cap"); let cur = 0;
    const go = (i) => {
      cur = Math.max(0, Math.min(steps.length - 1, i));
      lis.forEach((li, j) => { li.className = j === cur ? "on " + (steps[j].cls || "") : ""; });
      cap.textContent = `step ${cur + 1} of ${steps.length}`;
      show(steps[cur], cur);
    };
    lis.forEach((li, j) => { li.onclick = () => go(j); li.onkeydown = (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); go(j); } }; });
    const [prev, next] = host.querySelectorAll(".stepper button");
    prev.onclick = () => go(cur - 1); next.onclick = () => go(cur + 1);
    go(0);
  };
  const seg = (host, names, pick) => {
    host.innerHTML = names.map((n, i) => `<button type="button" aria-pressed="${i === 0}">${n}</button>`).join("");
    host.onclick = (e) => {
      const b = e.target.closest("button"); if (!b) return;
      [...host.children].forEach((x) => x.setAttribute("aria-pressed", x === b));
      pick([...host.children].indexOf(b));
    };
    pick(0);
  };

  const D = (window.TGD = { md, esc });

  /* (b) Two paths: requests below, decisions above. The switch stops Tokengrid; requests keep flowing. */
  D.paths = (el) => {
    const stack = [["apps", 12, 70, "Apps", ""], ["gw", 98, 88, "Gateway", "LiteLLM"], ["rt", 202, 80, "Router", "llm-d"], ["sv", 298, 84, "Servers", "vLLM"], ["bq", 398, 70, "Batch", "Kueue"]];
    const writes = [[142, "weights"], [242, "scorer"], [326, "replicas"], [433, "quota"]];
    el.innerHTML = `<svg class="dg" viewBox="0 0 480 336" role="img" aria-label="Two separate paths. Requests go from apps through the gateway and router to the model servers. Tokengrid sits above: it reads metrics and writes weights, scorer settings, replicas and batch quota. No request passes through it.">
      <text class="acc" x="12" y="16">DECISION PATH</text>
      <g class="tgp"><rect class="plane" x="12" y="26" width="456" height="92" rx="4"/>
        <text class="t" x="26" y="50">tokengrid</text><text x="454" y="50" text-anchor="end">every write verified · reversible · journaled</text>
        ${["Observe", "Measure", "Decide", "Act"].map((s, i) => `<rect class="box" x="${26 + i * 107}" y="62" width="102" height="42" rx="3"/><text class="t" x="${77 + i * 107}" y="88" text-anchor="middle">${s}</text>`).join("")}
        ${writes.map(([x, l], i) => `<path class="dc" id="w${i}" d="M${x} 118V230"/><text class="acc" x="${i === 2 ? x - 7 : x + 7}" y="${160 + (i % 2) * 18}" ${i === 2 ? 'text-anchor="end"' : ""}>${l}</text>`).join("")}
      </g>
      <path class="rd" id="mt" d="M370 230V118"/><text x="377" y="212">metrics</text>
      <path class="rq" id="rail" d="M47 282V300H340V282"/>
      ${stack.map((b) => box(b[1], 230, b[2], 52, b[3], b[4])).join("")}
      <text x="12" y="326">REQUEST PATH · yours, unchanged · none of it crosses Tokengrid</text>
    </svg>
    <div style="display:flex;flex-wrap:wrap;gap:10px 14px;align-items:center;margin-top:12px">
      <button type="button" class="btn ghost small" aria-pressed="false">Stop Tokengrid</button>
      <span class="cap" aria-live="polite"></span>
    </div>`;
    const svg = el.querySelector("svg"), b = el.querySelector("button"), cap = el.querySelector(".cap");
    let up = true;
    const paint = () => {
      svg.querySelector(".tgp").classList.toggle("dim", !up);
      b.textContent = up ? "Stop Tokengrid" : "Start Tokengrid"; b.setAttribute("aria-pressed", !up);
      cap.innerHTML = up ? "Blue: decisions. Grey: your requests." : "<b>Stopped.</b> Requests still flow: the last applied plan keeps serving.";
    };
    b.onclick = () => { up = !up; paint(); }; paint();
    flow(svg, "#rail", 4, 5, "rqdot", 3.5);
    writes.forEach((_, i) => flow(svg, "#w" + i, 1, 3 + i * .7, "dcdot", 3, () => up));
    flow(svg, "#mt", 1, 2.6, "rqdot", 2, () => up);
  };

  /* (a) The loop. stages: [{k, name, line, reads, writes, guard, rec, adapters:[...], cmd}] */
  D.loop = (el, stages) => {
    const at = [[20, 24], [310, 24], [310, 196], [20, 196]];
    el.innerHTML = `<div class="duo"><div class="dgwrap gridbg"><svg class="dg" viewBox="0 0 480 276" role="group" aria-label="The loop: observe, measure, decide, act, then observe again">
      <path class="dc" id="ring" d="M95 52H385V224H95Z"/>
      <text class="t" x="240" y="132" text-anchor="middle">one cycle</text>
      <text x="240" y="152" text-anchor="middle">every 5 minutes</text>
      <text x="240" y="170" text-anchor="middle">fast path between cycles</text>
      ${stages.map((s, i) => box(at[i][0], at[i][1], 150, 56, `${i + 1} · ${s.name}`, s.line, "", `data-k="${i}" tabindex="0" role="button" aria-label="${s.name}: ${esc(s.line)}"`)).join("")}
    </svg></div><div class="loopd" aria-live="polite"></div></div>`;
    const svg = el.querySelector("svg"), out = el.querySelector(".loopd"), gs = [...svg.querySelectorAll("[data-k]")];
    let auto = !still, cur = 0;
    const pick = (i) => {
      cur = i; const s = stages[i];
      gs.forEach((g, j) => g.querySelector("rect").classList.toggle("on", j === i));
      out.innerHTML = `<h3 style="margin-bottom:12px">${i + 1} · ${s.name}</h3><div class="kv">
        <div><small>Reads</small><span>${md(s.reads)}</span></div><div><small>Writes</small><span>${md(s.writes)}</span></div>
        <div><small>Guard</small><span>${md(s.guard)}</span></div><div class="rec"><small>Recorded</small><span>${md(s.rec)}</span></div></div>
        <p style="display:flex;flex-wrap:wrap;gap:6px;margin:12px 0">${s.adapters.map((a) => `<span class="chip">${a}</span>`).join("")}</p>
        <div class="codebox"><pre>${esc(s.cmd)}</pre></div>`;
      window.addCopy(out);
    };
    gs.forEach((g, i) => {
      g.onclick = () => { auto = false; pick(i); };
      g.onkeydown = (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); auto = false; pick(i); } };
    });
    pick(0); flow(svg, "#ring", 1, 14, "dcdot", 4);
    setInterval(() => { if (auto && !el.matches(":hover") && !el.contains(document.activeElement)) pick((cur + 1) % stages.length); }, 3500);
  };

  /* (c) The fleet: a hub, two clusters and a gateway. scenarios: [{name, steps:[{text, cls, e, w, pend, ge, hit}]}]
     e / w are replica counts (null: unchanged, not drawn), ge is the east share of traffic in percent. */
  D.fleet = (el, scenarios, names) => {
    el.innerHTML = `<div class="duo flip"><div class="dgwrap gridbg"><svg class="dg" viewBox="0 0 480 322" role="img"></svg></div>
      <div style="display:grid;gap:14px"><div class="seg" role="group" aria-label="Scenario"></div><div class="fl-steps"></div></div></div>`;
    const svg = el.querySelector("svg");
    const tiles = (x, n, pend) => n == null ? `<text x="${x + 105}" y="188" text-anchor="middle">unchanged</text>`
      : [0, 1, 2, 3].map((i) => `<rect x="${x + 20 + i * 44}" y="160" width="36" height="36" rx="3" class="${i < n ? "fill-serve" : "fill-idle"}" ${i >= n && i < n + (pend || 0) ? 'style="stroke:var(--accent);stroke-dasharray:3 3"' : ""}/>`).join("") +
        `<text x="${x + 105}" y="216" text-anchor="middle">${n} running${pend ? ` · ${pend} pending` : ""}</text>`;
    const draw = (s) => {
      const c = (k) => (s.hit === k ? (s.cls === "bad" ? "bad" : s.cls === "ok" ? "ok" : "on") : "");
      svg.setAttribute("aria-label", s.text.replace(/[*`]/g, ""));
      svg.innerHTML = `<path class="dc" d="M200 60V84H119V100M280 60V84H361V100M240 60V252"/>
        <rect class="plane ${s.hit === "hub" ? "" : ""}" x="170" y="14" width="140" height="46" rx="4" ${s.hit === "hub" ? 'style="stroke:var(--coral)"' : ""}/>
        <text class="t" x="240" y="35" text-anchor="middle">hub</text><text x="240" y="51" text-anchor="middle">operate-fleet</text>
        <rect class="box ${c("east")}" x="14" y="100" width="210" height="128" rx="4"/><text class="t" x="28" y="124">${names[0]}</text>
        <rect class="box ${c("west")}" x="256" y="100" width="210" height="128" rx="4"/><text class="t" x="270" y="124">${names[1]}</text>
        ${s.cordon ? `<text class="bad" x="452" y="124" text-anchor="end">cordoned</text>` : ""}
        ${tiles(14, s.e)}${tiles(256, s.w, s.pend)}
        <rect class="box ${c("gw")}" x="110" y="252" width="260" height="58" rx="4"/><text class="t" x="124" y="275">gateway</text>
        ${s.ge == null ? `<text x="356" y="275" text-anchor="end">weights unchanged</text>`
          : `<text x="356" y="275" text-anchor="end">east ${s.ge} : ${100 - s.ge} west</text><rect class="fill-idle" x="124" y="286" width="232" height="10" rx="2"/><rect class="fill-serve" x="124" y="286" width="${2.32 * s.ge}" height="10" rx="2" style="transition:width .6s"/>`}`;
    };
    seg(el.querySelector(".seg"), scenarios.map((s) => s.name), (i) => stepper(el.querySelector(".fl-steps"), scenarios[i].steps, draw));
  };

  /* (d) The gate. scenarios: [{name, steps:[{text, cls, pos, checks:[..], msg}]}]; pos is the stage reached. */
  D.gate = (el, scenarios) => {
    const stages = ["Agent", "Gate", "Apply", "Verify", "Journal"];
    const checks = ["from the plan, or a range you allowed", "in the plan's order", "changes left in this run", "no rollback so far in this run"];
    el.innerHTML = `<div class="duo"><div style="display:grid;gap:14px"><div class="seg" role="group" aria-label="Scenario"></div><div class="gt-steps"></div></div>
      <div class="dgwrap gridbg"><svg class="dg" viewBox="0 0 480 286" role="img"></svg></div></div>`;
    const svg = el.querySelector("svg");
    const draw = (s) => {
      const x = (i) => 10 + i * 96;
      svg.setAttribute("aria-label", s.text.replace(/[*`]/g, ""));
      svg.innerHTML = `<path class="hair" d="M50 62H430"/>` +
        stages.map((n, i) => box(x(i), 36, 76, 52, n, "", i === s.pos ? (s.cls || "on") : i < s.pos && !s.stop ? "ok" : i > s.pos ? "dim" : "")).join("") +
        `<circle class="${s.cls === "bad" ? "fill-bad" : s.cls === "ok" ? "fill-ok" : "fill-acc"}" r="5" cy="22" cx="${x(s.pos) + 38}" style="transition:cx .5s"/>` +
        `<text x="10" y="124">THE GATE IS CODE. IT CHECKS:</text>` +
        checks.map((c, i) => {
          const v = s.checks ? s.checks[i] : null;
          return `<text class="${v === 1 ? "ok" : v === 0 ? "bad" : ""}" x="10" y="${150 + i * 24}">${v === 1 ? "✓" : v === 0 ? "✗" : "·"}</text><text class="${v === 0 ? "bad" : ""}" x="30" y="${150 + i * 24}" ${v == null ? 'opacity=".55"' : ""}>${c}</text>`;
        }).join("") +
        `<path class="hair" d="M10 244H470"/><text class="${s.cls || "acc"}" x="10" y="268">${esc(s.msg || "")}</text>`;
    };
    seg(el.querySelector(".seg"), scenarios.map((s) => s.name), (i) => stepper(el.querySelector(".gt-steps"), scenarios[i].steps, draw));
  };

  /* (e) The soak timeline. d: {from, to, sleeps:[hh:mm], wakes:[hh:mm], bursts:[hh:mm]} on one night. */
  D.soak = (el, d) => {
    const min = (t) => { const [h, m] = t.split(":").map(Number); return ((h < 12 ? h + 24 : h) * 60 + m); };
    const t0 = min(d.from) - 6, t1 = min(d.to) + 4, X = (t) => 16 + ((min(t) - t0) / (t1 - t0)) * 448;
    const ev = [...d.sleeps.map((t) => [t, "sleep"]), ...d.wakes.map((t) => [t, "wake"])].sort((a, b) => min(a[0]) - min(b[0]));
    const spans = []; let prev = d.from, awake = true;
    ev.forEach(([t]) => { spans.push([prev, t, awake]); prev = t; awake = !awake; }); spans.push([prev, d.to, awake]);
    const fmt = (m) => `${String(Math.floor(m / 60) % 24).padStart(2, "0")}:${String(m % 60).padStart(2, "0")}`;
    el.innerHTML = `<div class="dgwrap gridbg"><svg class="dg" viewBox="0 0 480 196" role="img" aria-label="Timeline of the soak: ${ev.map(([t, k]) => k + " at " + t).join(", ")}; bursts at ${d.bursts.join(" and ")}">
      <defs><pattern id="hatch" width="7" height="7" patternUnits="userSpaceOnUse" patternTransform="rotate(45)"><path d="M0 0V7" stroke="var(--mute)" stroke-width="1.2" opacity=".55"/></pattern></defs>
      <text x="16" y="16">REQUESTS</text>
      ${d.bursts.map((t) => `<path d="M${X(t)} 26V78" stroke="var(--serve)" stroke-width="3"/><text class="t" x="${X(t)}" y="42" text-anchor="${X(t) > 300 ? "end" : "start"}" dx="${X(t) > 300 ? -8 : 8}">burst ${t}</text>`).join("")}
      ${spans.map(([a, b, on]) => `<rect x="${X(a)}" y="78" width="${X(b) - X(a)}" height="30" class="${on ? "fill-serve" : ""}" ${on ? "" : 'fill="url(#hatch)" stroke="var(--line)"'}/><text x="${(X(a) + X(b)) / 2}" y="97" text-anchor="middle" ${on ? 'style="fill:var(--on-serve)"' : ""}>${X(b) - X(a) > 56 ? (on ? "awake" : "asleep") : ""}</text>`).join("")}
      ${ev.map(([t, k]) => `<path d="M${X(t)} 108V136" stroke="var(--accent)" stroke-width="1.5"/><circle class="fill-acc" cx="${X(t)}" cy="136" r="3.5"/><text class="acc" x="${X(t)}" y="156" text-anchor="middle">${k}</text><text x="${X(t)}" y="172" text-anchor="middle">${t}</text>`).join("")}
      <text x="16" y="190">DECISIONS</text>
      <path id="head" d="M0 22V140" stroke="var(--ink)" stroke-width="1"/>
    </svg>
    <div style="display:grid;grid-template-columns:1fr;gap:6px;margin-top:10px"><input type="range" min="${min(d.from)}" max="${min(d.to)}" value="${min(d.from)}" aria-label="Move through the soak" style="width:100%;accent-color:var(--accent)"><span class="cap" aria-live="polite"></span></div></div>`;
    const head = el.querySelector("#head"), rng = el.querySelector("input"), cap = el.querySelector(".cap");
    const put = () => {
      const m = +rng.value, t = fmt(m), sp = spans.find(([a, b]) => m >= min(a) && m < min(b)) || spans[spans.length - 1];
      const nb = d.bursts.map(min).filter((b) => b >= m)[0];
      head.setAttribute("transform", `translate(${16 + ((m - t0) / (t1 - t0)) * 448})`);
      cap.innerHTML = `<b>${t}</b> · ${sp[2] ? "awake" : "asleep, its GPU free"}${nb != null ? ` · next burst in ${nb - m} min` : ""}`;
    };
    rng.oninput = put; put();
  };

  /* The two recorded fleet runs, built from facts.json (viz.fleet and fleetHalt). */
  D.fleetRecorded = (el, F) => {
    const fv = (F.viz || {}).fleet, halt = /(\d+) to (\d+) replicas/.exec(F.fleetHalt || "");
    if (!fv) return;
    const [ge, , re, rw] = fv, scen = [{ name: "Move a model", steps: [
      { text: "One model, two clusters, traffic split evenly.", e: re[1], w: rw[1], ge: ge[1] },
      { text: `Gateway weights east : west **${ge[1]} : ${100 - ge[1]} → ${ge[2]} : ${100 - ge[2]}**, verified.`, cls: "ok", hit: "gw", e: re[1], w: rw[1], ge: ge[2] },
      { text: `East **${re[1]} → ${re[2]}** replicas, verified in east.`, cls: "ok", hit: "east", e: re[2], w: rw[1], ge: ge[2] },
      { text: `West **${rw[1]} → ${rw[2]}**, verified in west. Four changes, two clusters, one run.`, cls: "ok", hit: "west", e: re[2], w: rw[2], ge: ge[2] },
    ] }];
    if (halt) scen.push({ name: "Forced halt", steps: [
      { text: "The destination cluster is cordoned: nothing new can schedule there.", cordon: 1, e: null, w: +halt[1], ge: null },
      { text: `The agent's first step: west **${halt[1]} → ${halt[2]}**. It is the plan's first step, so the gate allows it.`, hit: "west", cordon: 1, e: null, w: +halt[1], pend: +halt[2], ge: null },
      { text: "The pods stay pending. The check cannot pass.", cls: "bad", hit: "west", cordon: 1, e: null, w: +halt[1], pend: +halt[2], ge: null },
      { text: `**Rolled back** to ${halt[1]}, with the scheduler's reason in the journal.`, cls: "bad", hit: "west", cordon: 1, e: null, w: +halt[1], ge: null },
      { text: "Every further change is refused. Replicas and weights in both clusters are as before.", cls: "bad", hit: "hub", cordon: 1, e: null, w: +halt[1], ge: null },
    ] });
    D.fleet(el, scen, ["east · L40S", "west · L4"]);
  };

  /* Trust boundaries: what may cross each line around the process. */
  D.trust = (el) => {
    const steps = [
      { text: "**Model to code.** Model output is untrusted. The agent can only call tools, and every tool that writes goes through the gate, which is ordinary code.", hit: ["ag", "gt"] },
      { text: "**Process to cluster.** The service account may get, list and patch the kinds it scales. It cannot read Secrets, create pods or delete anything.", hit: ["k8"] },
      { text: "**Cluster to cluster.** The hub holds one kubeconfig per cluster, each limited to its own namespace. A rollback in one stops changes in all.", hit: ["k8"] },
      { text: "**Metrics in.** Prometheus and the gateway's counters are read-only inputs. A metric cannot authorise a change; it can only fail a check.", hit: ["pm"] },
      { text: "**Model API out.** The Claude API receives the goal, reports and tool results. It is never given cluster credentials, and your users' requests never pass through Tokengrid.", hit: ["cl"] },
      { text: "**You.** The goal, the allowed ranges, the change limit and `--approve` come only from the person who starts it. Without `--approve` every change is a dry run.", hit: ["you", "gt"] },
    ];
    el.innerHTML = `<div class="duo flip"><div class="dgwrap gridbg"><svg class="dg" viewBox="0 0 480 326" role="img"></svg></div><div class="tr-steps"></div></div>`;
    const svg = el.querySelector("svg");
    stepper(el.querySelector(".tr-steps"), steps, (s) => {
      const on = (k) => (s.hit.includes(k) ? "on" : "");
      svg.setAttribute("aria-label", s.text.replace(/[*`]/g, ""));
      svg.innerHTML = `<path class="dc" d="M74 58V118M176 58V118M285 188V260M320 188V232H401V260"/><path class="rd" d="M79 260V232H250V188"/>
        ${box(14, 14, 120, 44, "Claude API", "model", on("cl"))}${box(150, 14, 150, 44, "You", "goal · ranges · approve", on("you"))}
        <rect class="plane" x="14" y="84" width="452" height="120" rx="4"/><text class="acc" x="26" y="104">TOKENGRID PROCESS</text>
        ${box(26, 118, 96, 70, "Agent", "untrusted", on("ag"))}${box(136, 118, 80, 70, "Gate", "code", on("gt"))}${box(230, 118, 110, 70, "Apply", "verify · undo")}${box(354, 118, 100, 70, "Journal", "hash chain")}
        ${box(14, 260, 130, 52, "Prometheus", "read only", on("pm"))}${box(175, 260, 130, 52, "Kubernetes API", "RBAC", on("k8"))}${box(336, 260, 130, 52, "Gateway", "weights")}`;
    });
  };
  /* The stack: five systems that each decide alone, then the plan above them. seg holds the three state buttons. */
  D.stack = (el, seg) => {
  const pilots = [
    ["Gateway", "LiteLLM", "which route gets this request", "which cluster serves a token cheapest right now", "route weights"],
    ["Router", "llm-d", "which pod gets this request", "whether half those pods should exist", "one scorer weight"],
    ["Autoscaler", "HPA · KEDA", "how many replicas, from one metric", "what a replica can really serve, or what other models need", "its floor and ceiling"],
    ["Model servers", "vLLM · Dynamo", "nothing: they run the count they are given", "the burst that is due in twenty minutes", "replicas; zero is sleep"],
    ["Batch queue", "Kueue", "which job is admitted, inside a quota", "the GPUs serving is not using", "quota per GPU type"],
  ];
  const says = {
    today: ["No one decides across these five.", "Each system is correct inside its own view. The fleet-wide questions have no owner: which model sleeps, which GPU type serves which model, when batch gets the spare GPUs."],
    with: ["tokengrid", "Measures the fleet, makes one plan, and writes it into each system as an ordinary setting. Every write is checked against your latency target and undone on a miss."],
    off: ["tokengrid · stopped", "Nothing breaks. Each system keeps the last value it was given and requests are served as before. Tokengrid was never in their path."],
  };
  el.innerHTML = `<div class="plane"><div><b class="stk-h"></b><p class="stk-p"></p></div><ol><li>Observe</li><li>Measure</li><li>Decide</li><li>Act</li></ol></div>
    <div class="pilots">${pilots.map(([n, tool, dec, blind, set]) => `<div class="pilot"><i class="wire" aria-hidden="true"></i>
      <header><b>${n}</b><span>${tool}</span></header>
      <p><small>Decides</small>${dec}</p>
      <p class="s-today"><small>Cannot see</small>${blind}</p>
      <p class="s-with"><small>Tokengrid sets</small>${set}</p>
      <p class="s-off"><small>Tokengrid stopped</small>keeps ${set.replace("its ", "the last ").replace(/^(route|one|replicas|quota)/, "the last $1")}</p></div>`).join("")}</div>
    <div class="rail" aria-hidden="true"><span>apps</span><i></i><span>request path · yours · it never crosses Tokengrid</span></div>`;
  const set = (k) => {
    el.dataset.state = k;
    el.querySelector(".stk-h").textContent = says[k][0]; el.querySelector(".stk-p").textContent = says[k][1];
    [...seg.children].forEach((b) => b.setAttribute("aria-pressed", b.dataset.k === k));
  };
  seg.onclick = (e) => { const b = e.target.closest("button"); if (b) set(b.dataset.k); };
  set("today");
  };
  /* The same diagrams with the recorded numbers filled in, for any page that loads data/run.js. */
  D.loopRecorded = (el) => {
    const TG = window.TG || {}, F = TG.facts || {}, r = TG.report, bt = TG.backtest, op = TG.operate && TG.operate.operate, pct = (x) => Math.round(100 * x) + "%";
  const done = op ? op.changes.map((c) => `\`${c.step.target}\` ${c.step.from} → ${c.step.to} ${c.outcome.replace("_", " ")}`).join("; ") + "." : "";
  D.loop(el, [
    { name: "Observe", line: "read the metrics",
      reads: "GPU use and type from the NVIDIA DCGM exporter; tokens and first-token latency from vLLM; requests per route from the gateway. All through your Prometheus.",
      writes: "Nothing.", guard: "Read-only. `doctor` tells you which metric or label is missing before anything else runs.",
      rec: r ? `**${r.gpu_hours.toFixed(1)}** reserved GPU-hours sorted into five buckets: **${pct(r.hours.working / r.gpu_hours)}** were working.` : "",
      adapters: ["Prometheus", "DCGM exporter", "vLLM metrics", "LiteLLM metrics"], cmd: "tokengrid prom --url $PROM --hours 24" },
    { name: "Measure", line: "load test → curve",
      reads: "A stepped load test of one model on one GPU type: tokens per second against first-token latency.",
      writes: "A capacity curve: a file, or a ConfigMap when the test runs as a Job in the cluster.", guard: "The Job has a 30-minute limit and is deleted afterwards. A model with no curve is never resized on a guess.",
      rec: F.measureJob || F.measure || "", adapters: ["inference-perf", "Kubernetes Job", "ConfigMap"],
      cmd: "tokengrid curve sweep/hot --model lab/hot --gpu-type NVIDIA-A100 > curves/hot.json" },
    { name: "Decide", line: "plan, replayed",
      reads: "Curves, the demand forecast, prices, and the journal of earlier runs.",
      writes: "A plan: a JSON file you can read. Nothing in the cluster.", guard: "The plan is replayed against real traffic and refused if it would serve demand worse than today (exit 4).",
      rec: bt ? `**${bt.groups.length}** model and GPU pairs replayed, **${bt.regressions}** regressions. ` + (F.xc || "") : F.xc || "",
      adapters: ["forecast", "replay", "placement", "operator agent"], cmd: "tokengrid --advise curves/ prom --url $PROM --backtest > advice.json" },
    { name: "Act", line: "verified change",
      reads: "The live value from the cluster, never a lagging metric.",
      writes: "Replicas (zero is sleep), HPA and KEDA bounds, Kueue quota, an llm-d scorer weight, a Dynamo service's replicas, gateway route weights.",
      guard: "One change at a time. Wait, read p95 first-token latency, roll back on a miss. Every step is appended to a hash-chained journal.",
      rec: done, adapters: ["Deployments", "HPA · KEDA", "Kueue", "llm-d", "NVIDIA Dynamo", "LiteLLM"],
      cmd: "tokengrid apply advice.json --namespace models --prom $PROM --journal journal.jsonl --approve" },
  ]);

  };
  D.gateRecorded = (el) => {
    const TG = window.TG || {}, F = TG.facts || {}, r = TG.report, bt = TG.backtest, op = TG.operate && TG.operate.operate, pct = (x) => Math.round(100 * x) + "%";
  /* The gate. The first and third scenarios are recorded runs; the second is the gate's unit test. */
  const first = op && op.changes[1] ? op.changes[1].step : { target: "hot", from: 3, to: 2 };
  const ask = `\`${first.target}\` ${first.from} → ${first.to}`;
  D.gate(el, [
    { name: "Accepted", steps: [
      { text: `The agent proposes ${ask} and gives its reason.`, pos: 0, msg: "proposed" },
      { text: "The gate checks the step. All four hold.", pos: 1, checks: [1, 1, 1, 1], msg: "allowed" },
      { text: "Applied: one Deployment patched, nothing else.", pos: 2, checks: [1, 1, 1, 1], msg: "applied" },
      { text: "Verified: p95 first-token latency stayed inside the 1.0 s target.", pos: 3, cls: "ok", checks: [1, 1, 1, 1], msg: "verified" },
      { text: "Journaled, chained to the entry before it. The agent gets the result and decides the next step.", pos: 4, cls: "ok", checks: [1, 1, 1, 1], msg: "recorded · hash chained" },
    ] },
    { name: "Out of order", steps: [
      { text: "The plan for `lab/xc` has ordered steps: grow where traffic is going, move the weights, then shrink.", pos: 0, msg: "plan: grow → move → shrink" },
      { text: "The agent asks for the last step first: shrink east.", pos: 0, msg: "proposed out of order" },
      { text: "The gate refuses. Nothing was written.", pos: 1, cls: "bad", stop: 1, checks: [1, 0, 1, 1], msg: "refused: the plan's steps for lab/xc go in order" },
      { text: "The agent is told why and asks for the first step instead.", pos: 0, checks: [1, 1, 1, 1], msg: "proposed in order" },
    ] },
    { name: "After a rollback", steps: [
      { text: "Told to run an overloaded model on one replica, the agent proposes the shrink. It is inside the range the goal allowed.", pos: 1, checks: [1, 1, 1, 1], msg: "allowed" },
      { text: "Applied.", pos: 2, checks: [1, 1, 1, 1], msg: "applied" },
      { text: "Verify: latency misses the target.", pos: 3, cls: "bad", stop: 1, checks: [1, 1, 1, 1], msg: "missed the latency target" },
      { text: "Rolled back to the value before, and journaled as rolled back.", pos: 4, cls: "bad", stop: 1, checks: [1, 1, 1, 0], msg: "rolled back" },
      { text: "The agent asks for another change. The gate refuses every change for the rest of the run.", pos: 1, cls: "bad", stop: 1, checks: [1, 1, 1, 0], msg: "refused: a change was rolled back in this run" },
      { text: "The next cycle is a dry run, until a person restarts it.", pos: 0, checks: [null, null, null, 0], msg: "dry run only" },
    ] },
  ]);

  };
  D.soakRecorded = (el) => {
    const TG = window.TG || {}, F = TG.facts || {}, r = TG.report, bt = TG.backtest, op = TG.operate && TG.operate.operate, pct = (x) => Math.round(100 * x) + "%";
  /* The soak: sleep and wake times from the recorded run; the burst time is from its request log. */
  const sk = /slept at (\d\d:\d\d), was woken at (\d\d:\d\d).*?slept again at (\d\d:\d\d)/.exec(F.soakDoc || "");
  if (sk) D.soak(el, { from: "23:21", to: "00:16", sleeps: [sk[1], sk[3]], wakes: [sk[2]], bursts: ["23:18", "23:58"] });
  };
})();
