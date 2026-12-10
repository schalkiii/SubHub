const ADMIN_TOKEN_KEY = "subhub_admin_token";
const readAdminToken = () => {
  try {
    return sessionStorage.getItem(ADMIN_TOKEN_KEY) || "";
  } catch {
    return "";
  }
};
const saveAdminToken = (token) => {
  try {
    if (token) sessionStorage.setItem(ADMIN_TOKEN_KEY, token);
    else sessionStorage.removeItem(ADMIN_TOKEN_KEY);
  } catch {
    // 浏览器禁用存储时仍可使用本次输入的令牌，不影响当前请求。
  }
};
const withAdminAuth = (opts = {}) => {
  const headers = new Headers(opts.headers || {});
  headers.set("X-SubHub-Request", "1");
  const token = readAdminToken();
  if (token) headers.set("Authorization", `Bearer ${token}`);
  return { ...opts, headers };
};
// 所有浏览器请求统一走这里；401 仅提示并重试一次，避免无限弹窗。
const fetchWithAdminAuth = async (path, opts) => {
  let res = await fetch(path, withAdminAuth(opts));
  if (res.status !== 401) return res;
  const entered = window.prompt("远程管理需要令牌，请输入：");
  if (entered === null) throw new Error("已取消远程管理认证");
  const token = entered.trim();
  saveAdminToken(token);
  if (!token) throw new Error("未输入远程管理令牌");
  res = await fetch(path, withAdminAuth(opts));
  return res;
};

const api = async (path, opts) => {
  const res = await fetchWithAdminAuth(path, opts);
  if (!res.ok) {
    const body = await res.text();
    throw new Error(`HTTP ${res.status}: ${body}`);
  }
  const ct = res.headers.get("content-type") || "";
  return ct.includes("application/json") ? res.json() : res.text();
};

// 只读轮询接口的条件请求缓存：服务端返回 ETag 后，下次带 If-None-Match；
// 304 时直接复用上次解析好的数据，不再下载/解析整份 JSON。
// 只用于 GET 轮询，写操作后服务端会换 ETag，旧标签不会误命中。
const _conditionalCache = new Map();
const CONDITIONAL_CACHE_LIMIT = 32;
const apiConditional = async (path, opts = {}) => {
  const cached = _conditionalCache.get(path);
  const headers = new Headers(opts.headers || {});
  if (cached) headers.set("If-None-Match", cached.etag);
  const res = await fetchWithAdminAuth(path, { ...opts, headers });
  if (res.status === 304) {
    if (cached) return cached.data;
    throw new Error("HTTP 304 without a cached response");
  }
  if (!res.ok) {
    const body = await res.text();
    throw new Error(`HTTP ${res.status}: ${body}`);
  }
  const ct = res.headers.get("content-type") || "";
  const data = ct.includes("application/json") ? await res.json() : await res.text();
  const etag = res.headers.get("ETag");
  if (etag) {
    if (_conditionalCache.size >= CONDITIONAL_CACHE_LIMIT) {
      _conditionalCache.delete(_conditionalCache.keys().next().value);
    }
    _conditionalCache.set(path, { etag, data });
  } else {
    _conditionalCache.delete(path);
  }
  return data;
};

const postJson = (path, body) =>
  api(path, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });

const patchJson = (path, body) =>
  api(path, {
    method: "PATCH",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });

const del = (path) => api(path, { method: "DELETE" });

// ---- global progress / hint banner ----
// Shows an indeterminate progress bar + descriptive text during long
// operations (add / import / refresh / detect / cleanup). The backend runs
// each op synchronously and returns once done, so this is an indeterminate
// indicator with a clear, operation-specific hint.
function showProgress(text) {
  const el = document.getElementById("progress");
  document.getElementById("progress-text").textContent = text;
  el.classList.remove("hidden");
}
function hideProgress() {
  document.getElementById("progress").classList.add("hidden");
  // 收起测速专用的实时进度区（仅测速时短暂显示）
  const detail = document.getElementById("progress-detail");
  if (detail) detail.classList.add("hidden");
  document.body.classList.remove("has-progress");
}
// 测速进度状态：记录已见过的“最大完成数”与首次确定的总数，保证进度条
// 只增不减——后端各阶段（tcp/http）回调时 done 可能乱序到达，
// 直接按 done/total 算百分比会导致进度条来回跳。
const _speedState = { maxDone: 0, total: 0, seenTotal: false };

// 测速实时结果缓存：fingerprint -> { tcpAvail, tcpLat, httpAvail, httpLat }
// 每收到一个 SSE Progress 就更新对应条目，用于就地 patch 表格行 + 实时刷新仪表盘。
// 测速开始时清空，测速结束后由 loadNodes()/loadDashboard() 的全量重拉覆盖。
const _liveResults = new Map();

// 测速专用：显示实时进度条 + 当前被测节点区，并重置进度
function showSpeedProgress(text) {
  showProgress(text);
  // 标记 body，让 CSS 给内容区顶部留出避让空间（见 style.css 的 body.has-progress）
  document.body.classList.add("has-progress");
  const detail = document.getElementById("progress-detail");
  if (detail) detail.classList.remove("hidden");
  const fill = document.getElementById("progress-fill");
  if (fill) fill.style.width = "0%";
  const cur = document.getElementById("progress-current");
  if (cur) cur.textContent = "";
  _speedState.maxDone = 0;
  _speedState.total = 0;
  _speedState.seenTotal = false;
  _liveResults.clear();
}
// 根据单个 Progress 事件刷新进度条与“当前节点”行
function updateSpeedProgress(ev) {
  const { done, total, name, available, latency_ms, phase, server } = ev;
  // 总数只在首次确定（后端按实际阶段计算 unit_total，阶段间保持不变），
  // 后续事件即使 total 偶发为 0 也以首个有效值为准，避免分母跳变。
  if (total > 0 && !_speedState.seenTotal) {
    _speedState.total = total;
    _speedState.seenTotal = true;
  }
  // 进度单调：取“已完成数”与历史最大值的最大值，杜绝回退观感。
  if (done > _speedState.maxDone) _speedState.maxDone = done;
  const effTotal = _speedState.total || total || 1;
  const pct = Math.min(100, Math.round((_speedState.maxDone / effTotal) * 100));
  const fill = document.getElementById("progress-fill");
  if (fill) fill.style.width = pct + "%";
  const cur = document.getElementById("progress-current");
  if (cur) {
    // phase 标明当前进度来自哪一阶段：tcp / http。非 tcp 阶段节点尚在
    // 测量中，不可用“超时 / —”误导用户以为节点已失败。
    const stage = phase === "http" ? "测 HTTP 延迟" : "";
    const lat = latency_ms != null ? latency_ms + " ms" : (phase === "tcp" ? "超时" : "测量中");
    // 带宽已不再展示：带宽探测已关闭（仅做 HTTP 连通校验），TCP 吞吐估算
    // 并非真实代理速度。进度条只保留节点名 + 阶段 + 延迟。
    const loopback = isLoopback(server);
    const status = available ? "✓" : (phase === "tcp" ? "✗" : "…");
    const tail = loopback ? " · 回环不适用" : "";
    cur.textContent = `(${_speedState.maxDone}/${effTotal}) ${status} ${name}${stage ? " · " + stage : ""} · ${lat}${tail}`;
  }

  // ---- 实时就地 patch：测完一个节点就更新表格行 + 仪表盘 ----
  const fp = ev.fingerprint;
  if (fp) {
    const entry = _liveResults.get(fp) || { tcpAvail: null, tcpLat: null, httpAvail: null, httpLat: null };
    if (phase === "tcp") {
      entry.tcpAvail = available;
      entry.tcpLat = ev.tcp_latency_ms != null ? ev.tcp_latency_ms : latency_ms;
    } else if (phase === "http") {
      entry.httpAvail = available;
      entry.httpLat = ev.http_latency_ms != null ? ev.http_latency_ms : latency_ms;
    }
    _liveResults.set(fp, entry);
    patchNodeRow(fp, entry);
    refreshLiveDashboard();
  }
}

// 就地 patch 单个表格行：根据 fingerprint 定位 <tr>，更新 TCP/HTTP 延迟列 + 状态点。
// 避免测速期间整表重渲染（会丢失滚动位置、checkbox 状态、闪烁）。
function patchNodeRow(fp, entry) {
  const row = document.querySelector(`#nodes-table tbody tr[data-fp="${CSS.escape(fp)}"]`);
  if (!row) return; // 节点不在当前页，跳过（DB 最终一致会在测速后 loadNodes 覆盖）
  const cells = row.children;
  // cells[8] = TCP 延迟列, cells[9] = HTTP 延迟列, cells[11] = 状态点列
  if (cells[8]) {
    const tcpLat = entry.tcpLat != null ? `${entry.tcpLat} ms` : "—";
    cells[8].textContent = tcpLat;
    cells[8].className = latencyClass(entry.tcpLat);
  }
  if (cells[9]) {
    const httpLat = entry.httpLat != null ? `${entry.httpLat} ms` : "—";
    cells[9].textContent = httpLat;
    cells[9].className = `bw-cell ${latencyClass(entry.httpLat)}`;
  }
  if (cells[11]) {
    // 状态点：HTTP 阶段结果优先（引擎实测），否则用 TCP 阶段（未实测）。
    const engineConfigured = !!G_SETTINGS.engine_bin;
    let dotHtml;
    if (entry.httpAvail === true) {
      dotHtml = '<span class="dot up" title="经测速引擎实测可用"></span>可用';
    } else if (entry.httpAvail === false) {
      dotHtml = '<span class="dot down" title="不可用（引擎实测 HTTP 不通）"></span>不可用';
    } else if (entry.tcpAvail === true) {
      // TCP 通了但还没跑引擎（或引擎未配置）
      dotHtml = engineConfigured
        ? '<span class="dot warn" title="仅 TCP 连通，等待引擎实测"></span>可用·待测'
        : '<span class="dot up" title="TCP 可达"></span>可用';
    } else if (entry.tcpAvail === false) {
      dotHtml = '<span class="dot down" title="TCP 不可达"></span>不可用';
    } else {
      dotHtml = '<span class="dot"></span>未测';
    }
    cells[11].innerHTML = dotHtml;
  }
}

// 从 _liveResults 聚合实时仪表盘数字（可用/不可用/平均延迟/最佳延迟）。
// 只更新测速期间会变的卡片，节点总数/订阅数不变（测速后 loadDashboard 全量覆盖）。
function refreshLiveDashboard() {
  const cards = document.getElementById("dash-cards");
  if (!cards) return; // 不在仪表盘页，无需更新
  let avail = 0, unavail = 0;
  const tcpLats = [], httpLats = [];
  for (const [, e] of _liveResults) {
    // 可用性优先取引擎 HTTP 实测结果；HTTP 阶段尚未跑到（httpAvail === null）
    // 时回退 TCP 结果，保证 TCP 阶段就有计数增长，而不是卡在 0/0。
    const state = e.httpAvail !== null && e.httpAvail !== undefined
      ? e.httpAvail
      : e.tcpAvail;
    if (state === true) avail++;
    else if (state === false) unavail++;
    if (e.tcpLat != null) tcpLats.push(e.tcpLat);
    if (e.httpLat != null) httpLats.push(e.httpLat);
  }
  const avg = (a) => (a.length ? Math.round(a.reduce((x, y) => x + y, 0) / a.length) : null);
  const best = (a) => (a.length ? Math.min(...a) : null);
  const latTxt = (v) => (v == null ? "—" : `${v} ms`);
  const num = (sel) => cards.querySelector(sel);
  // 卡片顺序：总数 / 订阅数 / 可用 / 不可用 / 平均延迟 / 最佳延迟 / 平均HTTP延迟 / 最佳HTTP延迟
  const nums = cards.querySelectorAll(".num");
  if (nums.length >= 7) {
    // 实时统计只覆盖「本轮参与测速的节点」，与全量 4266 个节点的口径不同。
    // 把「节点总数」卡片改标为「本轮已测」，避免用户把下面的实时数字误读成全量。
    const labels = cards.querySelectorAll(".label");
    if (labels[0]) labels[0].textContent = "本轮已测";
    if (nums[0]) nums[0].textContent = _liveResults.size;
    if (nums[2]) nums[2].textContent = avail;
    if (nums[3]) nums[3].textContent = unavail;
    if (nums[4]) nums[4].textContent = latTxt(avg(tcpLats));
    if (nums[5]) nums[5].textContent = latTxt(best(tcpLats));
    if (nums[6]) nums[6].textContent = latTxt(avg(httpLats));
    if (nums[7]) nums[7].textContent = latTxt(best(httpLats));
  }
}

// ---- nav ----
document.querySelectorAll(".nav-item").forEach((el) => {
  el.addEventListener("click", () => {
    document.querySelectorAll(".nav-item").forEach((n) => n.classList.remove("active"));
    document.querySelectorAll(".view").forEach((v) => v.classList.remove("active"));
    el.classList.add("active");
    document.getElementById("view-" + el.dataset.view).classList.add("active");
    if (el.dataset.view === "dashboard") loadDashboard();
    if (el.dataset.view === "nodes") loadNodes();
    if (el.dataset.view === "subscriptions") loadSubs("sub-list-manage", true);
    if (el.dataset.view === "merge") {
      ensureFilterRow();
      document.getElementById("btn-gen-url").click();
    }
  });
});

// ---- status ----
async function checkStatus() {
  try {
    await api("/api/health");
    const s = document.getElementById("status");
    s.textContent = "● 已连接";
    s.style.color = "var(--accent-2)";
  } catch {
    const s = document.getElementById("status");
    s.textContent = "● 离线";
    s.style.color = "var(--danger)";
  }
}

// ---- dashboard ----
const TYPE_COLORS = {
  ss: "#4f8cff",
  trojan: "#16a34a",
  vmess: "#d97706",
  vless: "#a855f7",
  hysteria2: "#06b6d4",
  tuic: "#ec4899",
  socks5: "#64748b",
  http: "#64748b",
  wireguard: "#64748b",
  other: "#64748b",
};

// Fallback palette for region slices (alpha-2 country codes like US/HK/JP).
// Slices beyond the listed set cycle through the tail colors.
const REGION_COLORS = {
  US: "#4f8cff",
  HK: "#16a34a",
  JP: "#d97706",
  SG: "#a855f7",
  TW: "#06b6d4",
  KR: "#ec4899",
  CN: "#ef4444",
  GB: "#f59e0b",
  DE: "#10b981",
  NL: "#8b5cf6",
  FR: "#0ea5e9",
  CA: "#e11d48",
  RU: "#22c55e",
  AU: "#84cc16",
  OTHER: "#64748b",
};

const REGION_PALETTE = [
  "#4f8cff", "#16a34a", "#d97706", "#a855f7", "#06b6d4", "#ec4899",
  "#ef4444", "#f59e0b", "#10b981", "#8b5cf6", "#0ea5e9", "#e11d48",
  "#22c55e", "#84cc16", "#64748b",
];

// Render a conic-gradient donut + legend from a {label: count} map.
// Stashes per-slice geometry on the element (donut._segs) so the shared
// hover handler (ensureDonutTooltip) can show "US 1032 (37%)" on hover.
function renderDonut(donutId, legendId, obj, colorMap) {
  const entries = Object.entries(obj || {}).sort((a, b) => b[1] - a[1]);
  const total = Math.max(1, entries.reduce((s, [, v]) => s + v, 0));
  let acc = 0;
  const segments = entries.map(([k, v], i) => {
    const start = (acc / total) * 360;
    acc += v;
    const end = (acc / total) * 360;
    const color = colorMap[k] || REGION_PALETTE[i % REGION_PALETTE.length];
    return { label: k, value: v, color, start, end, pct: Math.round((v / total) * 100) };
  });
  const donut = document.getElementById(donutId);
  const segsStr = segments
    .map((s) => `${s.color} ${s.start}deg ${s.end}deg`)
    .join(", ");
  donut.style.background = `conic-gradient(${segsStr || "#272d3a 0deg 360deg"})`;
  donut._segs = segments;
  document.getElementById(legendId).innerHTML = segments
    .map(
      (s) =>
        `<div class="legend-row" data-label="${escapeHtml(s.label)}"><span class="dotc" style="background:${s.color}"></span>${escapeHtml(
          s.label
        )}<b>${s.value}</b></div>`
    )
    .join("");
  ensureDonutTooltip();
}

// Shared hover tooltip for donut slices (bound once to both dashboard donuts).
// Computes the pointer angle from the donut center, maps it to a segment, and
// shows its label/count/pct; also highlights the matching legend row.
let _donutTipReady = false;
function ensureDonutTooltip() {
  if (_donutTipReady) return;
  _donutTipReady = true;
  const tip = document.createElement("div");
  tip.className = "donut-tip";
  document.body.appendChild(tip);
  const hideTip = () => {
    tip.style.display = "none";
    document.querySelectorAll(".legend-row.active").forEach((n) => n.classList.remove("active"));
  };
  ["type-donut", "region-donut"].forEach((id) => {
    const el = document.getElementById(id);
    if (!el) return;
    el.addEventListener("mousemove", (ev) => {
      const segs = el._segs;
      if (!segs || !segs.length) return hideTip();
      const r = el.getBoundingClientRect();
      const cx = r.left + r.width / 2;
      const cy = r.top + r.height / 2;
      const dx = ev.clientX - cx;
      const dy = ev.clientY - cy;
      const radius = Math.hypot(dx, dy);
      // only react inside the visible ring (between the center hole and the rim)
      if (radius < 28 || radius > r.width / 2 + 2) return hideTip();
      // conic-gradient 0deg is at top, increasing clockwise
      let a = (Math.atan2(dx, -dy) * 180) / Math.PI;
      if (a < 0) a += 360;
      const seg = segs.find((s) => a >= s.start && a < s.end) || segs[segs.length - 1];
      if (!seg) return hideTip();
      tip.textContent = `${seg.label}  ${seg.value}  (${seg.pct}%)`;
      tip.style.display = "block";
      tip.style.left = ev.clientX + 12 + "px";
      tip.style.top = ev.clientY + 12 + "px";
      const legend = el.parentElement.querySelector(".legend");
      if (legend) {
        legend.querySelectorAll(".legend-row").forEach((n) => {
          n.classList.toggle("active", n.dataset.label === seg.label);
        });
      }
    });
    el.addEventListener("mouseleave", hideTip);
  });
}

async function loadDashboard() {
  let d;
  try {
    d = await apiConditional("/api/dashboard");
  } catch (e) {
    // Dashboard summary failed (server error / non-JSON). Don't let that
    // break the whole tab: show an error card and still load the subscription
    // list + trend so the rest of the UI stays usable.
    const cards = document.getElementById("dash-cards");
    if (cards) {
      cards.innerHTML = `<div class="card err">仪表盘加载失败: ${escapeHtml(
        (e && e.message) || String(e)
      )}</div>`;
    }
    const donut = document.getElementById("type-donut");
    if (donut) donut.style.background = "#272d3a";
    loadSubs("sub-list", false);
    loadTrends();
    return;
  }
  const cards = document.getElementById("dash-cards");
  const latTxt = (v) => (v == null ? "—" : `${v} ms`);
  cards.innerHTML = `
    <div class="card"><div class="num">${d.total}</div><div class="label">节点总数</div></div>
    <div class="card"><div class="num">${d.subscriptions}</div><div class="label">订阅数</div></div>
    <div class="card"><div class="num up">${d.available}</div><div class="label">可用</div></div>
    <div class="card"><div class="num down">${d.unavailable}</div><div class="label">不可用</div></div>
    <div class="card"><div class="num">${latTxt(d.avg_latency_ms)}</div><div class="label">平均延迟</div></div>
    <div class="card"><div class="num">${latTxt(d.best_latency_ms)}</div><div class="label">最佳延迟</div></div>
    <div class="card"><div class="num">${latTxt(d.avg_http_latency_ms)}</div><div class="label">平均HTTP延迟</div></div>
    <div class="card"><div class="num">${latTxt(d.best_http_latency_ms)}</div><div class="label">最佳HTTP延迟</div></div>`;

  // type donut + region donut (both pie charts with legends)
  renderDonut("type-donut", "type-legend", d.by_type, TYPE_COLORS);
  renderDonut("region-donut", "region-legend", d.by_region, REGION_COLORS);

  loadSubs("sub-list", false, true);
  loadTrends();
}

// ---- trend chart (vector / SVG, responsive) ----
let _trendPts = [];

async function loadTrends() {
  let pts = [];
  try {
    pts = await api("/api/trends");
  } catch {
    pts = [];
  }
  _trendPts = pts;
  drawTrend(pts);
  document.getElementById("trend-info").textContent =
    pts.length > 0 ? `${pts.length} 个采样点` : "暂无数据（先添加订阅或测速）";
}

function drawTrend(pts) {
  const svg = document.getElementById("trend-svg");
  const H = 220;
  // viewBox width tracks the rendered pixel width so the vector never
  // stretches/distorts when the window is resized (1:1 scale).
  const W = Math.max(320, Math.floor(svg.parentElement.clientWidth) - 36);
  svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
  svg.setAttribute("width", "100%");
  svg.setAttribute("height", String(H));

  if (pts.length < 2) {
    svg.innerHTML = `<text x="${W / 2}" y="${H / 2}" fill="#7a8499" font-size="14" text-anchor="middle">数据不足，执行一次测速或刷新后即有趋势。</text>`;
    document.getElementById("trend-legend").innerHTML = "";
    return;
  }

  const padL = 44,
    padR = 16,
    padT = 16,
    padB = 28;
  const plotW = W - padL - padR;
  const plotH = H - padT - padB;
  const n = pts.length;
  const maxTotal = Math.max(1, ...pts.map((p) => p.total));
  const maxLat = Math.max(1, ...pts.map((p) => p.avg_latency_ms || 0));
  const x = (i) => padL + (plotW * i) / (n - 1);
  const yOf = (v, max) => padT + plotH - (plotH * Math.min(v, max)) / max;

  const parts = [];

  // grid + y axis (node count)
  for (let g = 0; g <= 4; g++) {
    const y = padT + (plotH * g) / 4;
    parts.push(`<line x1="${padL}" y1="${y}" x2="${W - padR}" y2="${y}" stroke="rgba(255,255,255,0.08)"/>`);
    const val = Math.round((maxTotal * (4 - g)) / 4);
    parts.push(`<text x="8" y="${y + 4}" fill="#7a8499" font-size="11">${val}</text>`);
  }

  const poly = (key, max, color, dash) =>
    `<polyline points="${pts
      .map((p, i) => `${x(i).toFixed(1)},${yOf(p[key] || 0, max).toFixed(1)}`)
      .join(" ")}" fill="none" stroke="${color}" stroke-width="2" ${
      dash ? 'stroke-dasharray="4 4"' : ""
    }/>`;

  parts.push(poly("total", maxTotal, "#1470ff", false));
  parts.push(poly("available", maxTotal, "#048867", false));
  parts.push(poly("untested", maxTotal, "#af7b00", false));
  // average latency (right axis, dashed)
  parts.push(poly("avg_latency_ms", maxLat, "#c33a2f", true));

  svg.innerHTML = parts.join("");

  // legend (HTML below the SVG)
  const legend = [
    ["总节点", "#1470ff"],
    ["可用", "#048867"],
    ["未测", "#af7b00"],
    ["平均延迟", "#c33a2f"],
  ];
  document.getElementById("trend-legend").innerHTML = legend
    .map(([t, c]) => `<span class="lg-item"><i style="background:${c}"></i>${t}</span>`)
    .join("");
}

// redraw trend on window resize (vector stays crisp, no stretch)
let _trendResizeTimer = null;
window.addEventListener("resize", () => {
  clearTimeout(_trendResizeTimer);
  _trendResizeTimer = setTimeout(() => {
    if (_trendPts.length) drawTrend(_trendPts);
  }, 150);
});

// ---- subscriptions (per-subscription health) ----
const STATUS_META = {
  healthy:  { label: "健康",     cls: "st-healthy" },
  degraded: { label: "部分可用", cls: "st-degraded" },
  down:     { label: "无可用节点", cls: "st-down" },
  error:    { label: "拉取失败",  cls: "st-error" },
  empty:    { label: "无节点",   cls: "st-empty" },
  untested: { label: "未测速",   cls: "st-pending" },
  disabled: { label: "已禁用",   cls: "st-disabled" },
  pending:  { label: "待检测",   cls: "st-pending" },
};

// Colour class for the per-subscription health-degree bar.
function healthPctCls(v) {
  if (v == null) return "hp-unknown";
  if (v >= 80) return "hp-good";
  if (v >= 50) return "hp-mid";
  return "hp-bad";
}
// Bar width (%) — 0 when unknown so the track shows empty.
function healthPctWidth(v) {
  const n = Number(v);
  return Number.isFinite(n) ? Math.max(0, Math.min(100, n)) : 0;
}

// ---- traffic usage rendering (clash info block / Subscription-Userinfo) ----
function formatBytes(n) {
  if (n == null) return "—";
  const u = ["B", "KB", "MB", "GB", "TB", "PB"];
  let i = 0;
  let v = n;
  while (v >= 1024 && i < u.length - 1) {
    v /= 1024;
    i++;
  }
  return (i === 0 ? v : v.toFixed(v < 10 ? 2 : 1)) + " " + u[i];
}

function formatExpire(ms) {
  if (!ms) return null;
  const d = new Date(ms);
  if (isNaN(d.getTime())) return null;
  const pad = (x) => String(x).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

// Build the usage card block for a subscription, or "" when there is no usage
// info (pasted/local sources, or a sub that doesn't report usage).
function usageHtml(s) {
  const hasTotal = s.total != null;
  const hasUsed = s.download != null || s.upload != null;
  if (!hasTotal && !hasUsed) return "";

  const used = (s.download || 0) + (s.upload || 0);
  const total = s.total;
  let pct = 0;
  let totalStr;
  if (total === 0) {
    // Some providers report total=0 to mean "unlimited".
    totalStr = "无限流量";
  } else if (total != null) {
    pct = Math.min(100, Math.round((used / total) * 100));
    totalStr = formatBytes(total);
  } else {
    totalStr = "";
  }
  const usedStr = formatBytes(used);
  const cls = pct >= 90 ? "ub-bad" : pct >= 70 ? "ub-mid" : "ub-good";
  const expireStr = formatExpire(s.expire);

  return `
    <div class="sub-usage">
      <div class="usage-bar-wrap" title="已用 ${usedStr}${total != null && total > 0 ? " / 共 " + totalStr : ""}">
        <div class="usage-bar ${cls}" style="width:${pct}%"></div>
      </div>
      <div class="usage-meta">
        <span>${usedStr}${totalStr ? " / " + totalStr : ""}</span>
        ${expireStr ? `<span class="usage-expire">到期 ${expireStr}</span>` : ""}
      </div>
    </div>`;
}


// Mirror of Rust-side ProxyUnlock::summary() — builds a compact text like
// "TT✓HK NF✗ YT✓US" from a JSON-serialized unlock result.
const UNLOCK_SHORT = [
  ["tiktok", "TT"],
  ["netflix", "NF"],
  ["disney", "DS"],
  ["youtube", "YT"],
  ["chatgpt", "GPT"],
];
function summaryUnlock(u) {
  const s = u.services;
  if (!s || typeof s !== "object") return "—";
  const parts = [];
  for (const [id, short] of UNLOCK_SHORT) {
    const r = s[id];
    if (!r) continue;
    switch (r.status) {
      case "unlocked": parts.push(short + "✓" + (r.region || "")); break;
      case "blocked": parts.push(short + "✗"); break;
      case "failed": parts.push(short + "?"); break;
    }
  }
  return parts.length ? parts.join("  ") : "—";
}

function relTime(ms) {
  if (!ms) return "—";
  const diff = Date.now() - ms;
  if (diff < 0) return "刚刚";
  const s = Math.floor(diff / 1000);
  if (s < 60) return `${s} 秒前`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m} 分钟前`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h} 小时前`;
  return `${Math.floor(h / 24)} 天前`;
}

async function loadSubs(targetId, withManage, compact) {
  let list = [];
  let loadError = null;
  try {
    const params = new URLSearchParams();
    const sq = document.getElementById("sub-q");
    if (sq && sq.value.trim()) params.set("q", sq.value.trim());
    const qs = params.toString();
    list = await api("/api/subscriptions" + (qs ? "?" + qs : ""));
  } catch (err) {
    loadError = err;
  }
  const el = document.getElementById(targetId);
  // Distinguish "request failed" from "no subscriptions": showing the empty
  // state on a server error hides a real problem (and looks like data loss).
  if (loadError) {
    el.innerHTML = `<div class="empty err">订阅列表加载失败：${escapeHtml(
      loadError.message || String(loadError)
    )}（可切换页面或刷新重试）</div>`;
    return;
  }
  // Sort by health degree (health_pct) descending — healthiest first.
  // Untracked subscriptions (health_pct == null) sink to the bottom.
  list.sort((a, b) => (b.health_pct ?? -1) - (a.health_pct ?? -1));
  if (!list.length) {
    el.innerHTML = `<div class="empty">还没有订阅，先在「订阅管理」添加或粘贴。</div>`;
    return;
  }
  const lat = (v) => (v == null ? "—" : `${v} ms`);
  el.innerHTML = list
    .map((s) => {
      const meta = STATUS_META[s.status] || STATUS_META.pending;
      return `
      <div class="sub-card${compact ? " compact" : ""}" data-id="${s.id}">
        <div class="sub-card-top">
          <span class="dot ${meta.cls}"></span>
          <div class="sub-name">${escapeHtml(s.name)}</div>
          <span class="badge">${s.source_type === "remote" ? "远程" : "本地"}</span>
          <span class="badge ${meta.cls}">${meta.label}</span>
        </div>
        <div class="sub-card-meta">${escapeHtml(s.source)}</div>
        <div class="sub-card-stats">
          <div><b>${s.count}</b><span>节点</span></div>
          <div><b class="up">${s.healthy}</b><span>可用</span></div>
          <div><b>${s.unknown}</b><span>未测</span></div>
          <div><b>${lat(s.avg_latency_ms)}</b><span>平均延迟</span></div>
          <div><b>${lat(s.best_latency_ms)}</b><span>最佳延迟</span></div>
        </div>
        <div class="health-bar-wrap" title="健康度 = 可用节点 / 节点总数">
          <div class="health-bar ${healthPctCls(s.health_pct)}" style="width:${healthPctWidth(s.health_pct)}%"></div>
          <span class="health-pct">${s.health_pct == null ? "—" : s.health_pct + "%"}</span>
        </div>
        ${usageHtml(s)}
        ${
          compact
            ? ""
            : `<div class="sub-card-foot">
          <span>检测 ${relTime(s.last_checked_at)}</span>
          <span>更新 ${relTime(s.last_updated_at)}</span>
        </div>
        ${s.last_error ? `<div class="sub-err">⚠ ${escapeHtml(s.last_error)}</div>` : ""}`
        }
        ${
          withManage
            ? `<div class="sub-card-actions">
                 <button class="btn sub-refresh" data-id="${s.id}">刷新</button>
                 <button class="btn sub-test" data-id="${s.id}">测速</button>
                 <button class="btn sub-rename" data-id="${s.id}" data-name="${escapeHtml(
                s.name
              )}">重命名</button>
                 <button class="btn sub-del" data-id="${s.id}">删除</button>
               </div>`
            : ""
        }
      </div>`;
    })
    .join("");

  if (withManage) {
    el.querySelectorAll(".sub-del").forEach((b) =>
      b.addEventListener("click", async () => {
        const sub = list.find((item) => item.id === b.dataset.id);
        const scope = sub ? `「${sub.name}」及其 ${sub.count} 个节点` : "该订阅";
        if (!confirm(`确定永久删除 ${scope}？此操作不可撤销。`)) return;
        await del("/api/subscriptions/" + b.dataset.id);
        loadSubs(targetId, true);
        loadDashboard();
      })
    );
    el.querySelectorAll(".sub-refresh").forEach((b) =>
      b.addEventListener("click", async () => {
        b.disabled = true;
        const old = b.textContent;
        b.textContent = "刷新中…";
        try {
          await postJson("/api/subscriptions/" + b.dataset.id + "/refresh", {});
        } catch (e) {
          // 刷新失败（含 404 已被删除）需要在界面上可见，不能只写控制台。
          alert("刷新失败：" + e.message);
        }
        loadSubs(targetId, true);
        loadDashboard();
      })
    );
    el.querySelectorAll(".sub-test").forEach((b) =>
      b.addEventListener("click", async () => {
        b.disabled = true;
        const old = b.textContent;
        b.textContent = "测速中…";
        const resultEl = document.getElementById("speedtest-result");
        showSpeedProgress(`正在测速该订阅的节点（TCP 延迟 → 引擎 HTTP 延迟）…`);
        const params = new URLSearchParams({ timeout_ms: 4000, concurrency: 20 });
        try {
          const summary = await runSpeedtest(
            params,
            "/api/subscriptions/" + b.dataset.id + "/speedtest"
          );
          await loadSubs(targetId, true);
          loadDashboard();
          if (resultEl && summary) resultEl.textContent = speedSummaryText(summary);
        } catch (e) {
          console.error(e);
          alert("测速失败: " + e.message);
        } finally {
          hideProgress();
          b.disabled = false;
          b.textContent = old;
        }
      })
    );
    el.querySelectorAll(".sub-rename").forEach((b) =>
      b.addEventListener("click", () => startRename(b.dataset.id, b.dataset.name, el, targetId))
    );
  }
}

// Inline rename for a subscription card. Swaps the name text for an input
// with 保存/取消; commits via PATCH /api/subscriptions/:id and re-renders.
function startRename(id, currentName, container, targetId) {
  const card = container.querySelector(`.sub-card[data-id="${id}"]`);
  if (!card) return;
  const nameEl = card.querySelector(".sub-name");
  if (!nameEl || card.querySelector(".sub-rename-input")) return;

  const input = document.createElement("input");
  input.className = "sub-rename-input";
  input.type = "text";
  input.value = currentName;
  input.maxLength = 64;
  nameEl.replaceWith(input);
  input.focus();
  input.select();

  const save = document.createElement("button");
  save.className = "btn sub-rename-save";
  save.textContent = "保存";
  const cancel = document.createElement("button");
  cancel.className = "btn sub-rename-cancel";
  cancel.textContent = "取消";

  const actions = card.querySelector(".sub-card-actions");
  actions.prepend(cancel);
  actions.prepend(save);

  const commit = async () => {
    const newName = input.value.trim();
    if (!newName) {
      input.focus();
      return;
    }
    save.disabled = true;
    cancel.disabled = true;
    try {
      await patchJson("/api/subscriptions/" + id, { name: newName });
      loadSubs(targetId, true);
      loadDashboard();
    } catch (e) {
      alert("重命名失败：" + e.message);
      save.disabled = false;
      cancel.disabled = false;
    }
  };

  save.addEventListener("click", commit);
  input.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter") commit();
    else if (ev.key === "Escape") loadSubs(targetId, true);
  });
  cancel.addEventListener("click", () => loadSubs(targetId, true));
}

// ---- subscriptions add / import ----
document.getElementById("btn-add").addEventListener("click", async () => {
  const urls = document
    .getElementById("sub-urls")
    .value.split("\n")
    .map((s) => s.trim())
    .filter(Boolean);
  if (!urls.length) return;
  const proxy = document.getElementById("sub-proxy").value.trim();
  const useProxy = document.getElementById("use-proxy").checked;
  const btn = document.getElementById("btn-add");
  btn.disabled = true;
  showProgress(
    `正在拉取并解析 ${urls.length} 个订阅${
      useProxy && proxy ? "（走代理）" : ""
    }，并完成自动测速…`
  );
  try {
    const r = await postJson("/api/subscriptions", {
      urls,
      fetch_proxy: proxy ? proxy : undefined,
    });
    document.getElementById("add-result").textContent =
      `已添加 ${r.added} 个节点，共 ${r.total} 个（${r.subscriptions} 个订阅），已自动测速`;
    loadSubs("sub-list-manage", true);
    loadDashboard();
  } catch (e) {
    document.getElementById("add-result").textContent = "添加失败：" + e.message;
  } finally {
    hideProgress();
    btn.disabled = false;
  }
});

document.getElementById("btn-import").addEventListener("click", async () => {
  const content = document.getElementById("raw-nodes").value;
  if (!content.trim()) return;
  const name = document.getElementById("import-name").value.trim();
  const btn = document.getElementById("btn-import");
  btn.disabled = true;
  showProgress("正在解析并导入节点，并完成自动测速…");
  try {
    const r = await postJson("/api/import", {
      content,
      name: name ? name : undefined,
    });
    document.getElementById("import-result").textContent =
      `已导入 ${r.added} 个节点，共 ${r.total} 个（${r.subscriptions} 个订阅），已自动测速`;
    loadSubs("sub-list-manage", true);
    loadDashboard();
  } catch (e) {
    document.getElementById("import-result").textContent = "导入失败：" + e.message;
  } finally {
    hideProgress();
    btn.disabled = false;
  }
});

// export the full subscription list (with node results) as a JSON file
document.getElementById("btn-export-subs").addEventListener("click", async () => {
  const btn = document.getElementById("btn-export-subs");
  btn.disabled = true;
  showProgress("正在导出订阅列表…");
  try {
    const r = await api("/api/subscriptions/export");
    const text = JSON.stringify(r, null, 2);
    const blob = new Blob([text], { type: "application/json" });
    const a = document.createElement("a");
    a.href = URL.createObjectURL(blob);
    a.download = `subhub-subscriptions.json`;
    a.click();
    document.getElementById("export-subs-result").textContent =
      `已导出 ${r.subscriptions.length} 个订阅、共 ${r.subscriptions.reduce(
        (n, s) => n + s.proxies.length,
        0
      )} 个节点`;
  } catch (e) {
    document.getElementById("export-subs-result").textContent =
      "导出失败：" + e.message;
  } finally {
    hideProgress();
    btn.disabled = false;
  }
});

// import a subscription list from a JSON file (merge by source URL)
document.getElementById("btn-import-subs").addEventListener("click", async () => {
  const fileInput = document.getElementById("import-subs-file");
  const file = fileInput.files && fileInput.files[0];
  if (!file) {
    document.getElementById("import-subs-result").textContent = "请先选择导出的 JSON 文件";
    return;
  }
  const btn = document.getElementById("btn-import-subs");
  btn.disabled = true;
  showProgress("正在导入订阅列表…");
  try {
    const text = await file.text();
    const doc = JSON.parse(text);
    const subs = Array.isArray(doc.subscriptions) ? doc.subscriptions : doc;
    const r = await postJson("/api/subscriptions/import", { subscriptions: subs });
    document.getElementById("import-subs-result").textContent =
      `已新增 ${r.added} 个、更新 ${r.replaced} 个订阅，共 ${r.subscriptions} 个订阅 / ${r.total} 个节点`;
    loadSubs("sub-list-manage", true);
    loadDashboard();
  } catch (e) {
    document.getElementById("import-subs-result").textContent =
      "导入失败：" + e.message;
  } finally {
    hideProgress();
    btn.disabled = false;
    fileInput.value = "";
  }
});

// test the configured pull-proxy before using it
document.getElementById("btn-proxy-test").addEventListener("click", async (e) => {
  const proxy = document.getElementById("sub-proxy").value.trim();
  if (!proxy) {
    alert("请先填写代理地址，例如 http://127.0.0.1:7890");
    return;
  }
  const btn = e.currentTarget;
  btn.disabled = true;
  showProgress(`正在通过 ${proxy} 测试连通性…`);
  try {
    const r = await postJson("/api/proxy-test", { proxy });
    if (r.ok) {
      alert(`代理可用 ✓（探测状态码 ${r.status}）`);
    } else {
      alert("代理不可用：\n" + (r.error || "未知错误"));
    }
  } catch (err) {
    alert("测试失败：" + err.message);
  } finally {
    hideProgress();
    btn.disabled = false;
  }
});

// ---- global "use proxy" master switch ----
// Backend is the source of truth: we load the current value on startup and
// push changes to /api/settings (persisted to the SQLite meta table).
// 跨函数共享的本机设置快照（生成订阅网址时要用到外部地址 / 局域网 IP / 监听地址）。
const G_SETTINGS = { external_host: "", lan_ip: "", bind_addr: "", engine_bin: "" };

async function loadSettings() {
  try {
    const s = await api("/api/settings");
    document.getElementById("use-proxy").checked = !!s.use_proxy;
    const minInput = document.getElementById("auto-refresh-min");
    if (minInput) minInput.value = Math.round((s.auto_refresh_sec || 0) / 60);
    // Prefill the node-health re-test interval (persisted setting, minutes).
    const healthInput = document.getElementById("health-check-min");
    if (healthInput) healthInput.value = Math.round((s.node_health_check_sec || 0) / 60);
    // Prefill the "pull proxy" box from the server-side default (single source
    // of truth, persisted in the meta table — replaces the old browser-local
    // "remember" checkbox).
    const proxyInput = document.getElementById("sub-proxy");
    if (proxyInput && s.default_fetch_proxy) proxyInput.value = s.default_fetch_proxy;
    // Prefill the global Top-N (persisted setting) into the Settings page —
    // the single place Top-N is configured; it drives both manual export and
    // the standing /sub subscribe URL. top_n = 0 means "all", toggle off.
    const topn = s.top_n != null ? s.top_n : 0;
    const topnEl = document.getElementById("topn");
    const topnOnEl = document.getElementById("topn-on");
    if (topnEl && topn > 0) topnEl.value = topn;
    if (topnOnEl) topnOnEl.checked = topn > 0;
    // Prefill the external speed-test engine binary path (persisted setting).
    const engineBin = document.getElementById("engine-bin");
    if (engineBin) engineBin.value = s.engine_bin || "";
    // Prefill the auto-remove threshold (persisted setting).
    const removeAfter = document.getElementById("remove-after");
    if (removeAfter) removeAfter.value = s.remove_after_fails != null ? s.remove_after_fails : 0;
    // 外部访问地址（生成订阅网址用）：回显已保存值，并记录本机局域网 IP 供预填。
    G_SETTINGS.external_host = s.external_host || "";
    G_SETTINGS.lan_ip = s.lan_ip || "";
    G_SETTINGS.bind_addr = s.bind_addr || "0.0.0.0";
    G_SETTINGS.engine_bin = s.engine_bin || "";
    const extInput = document.getElementById("external-host");
    if (extInput) extInput.value = G_SETTINGS.external_host;
    const lanHint = document.getElementById("lan-ip-hint");
    if (lanHint) lanHint.textContent = G_SETTINGS.lan_ip || "（未检测到）";
    const bindHint = document.getElementById("bind-addr-hint");
    if (bindHint) bindHint.textContent = `${G_SETTINGS.bind_addr}（改后需重启生效）`;
    // GitHub 账号 / token 状态（出于安全，token 明文不回传，只回传是否已配置）。
    const ghUser = document.getElementById("github-user");
    if (ghUser) ghUser.value = s.github_user || "";
    const ghResult = document.getElementById("github-save-result");
    if (ghResult) ghResult.textContent = s.has_github_token ? "（token 已配置）" : "（尚未配置 token）";
    // 预填「连续 N 天无可用则删除订阅」阈值（0 = 关闭）。
    const removeSubDays = document.getElementById("remove-sub-days");
    if (removeSubDays) removeSubDays.value = s.remove_sub_after_days != null ? s.remove_sub_after_days : 0;
  } catch {
    /* keep default (checked) if the API is unreachable */
  }
}

document.getElementById("use-proxy").addEventListener("change", async (e) => {
  const v = e.currentTarget.checked;
  try {
    await postJson("/api/settings", { use_proxy: v });
  } catch (err) {
    alert("保存代理开关失败：" + err.message);
  }
});

// Save the auto-refresh interval (minutes -> seconds) to the backend. The
// scheduler reads /api/settings live, so no restart is needed.
document.getElementById("btn-save-refresh").addEventListener("click", async () => {
  const min = parseInt(document.getElementById("auto-refresh-min").value, 10);
  const sec = (isNaN(min) ? 0 : Math.max(0, min)) * 60;
  const useProxy = document.getElementById("use-proxy").checked;
  const el = document.getElementById("refresh-save-result");
  try {
    const r = await postJson("/api/settings", {
      use_proxy: useProxy,
      auto_refresh_sec: sec,
    });
    el.style.color = "";
    el.textContent =
      r.auto_refresh_sec > 0
        ? `已保存：每 ${Math.round(r.auto_refresh_sec / 60)} 分钟自动刷新`
        : "已保存：已关闭定时刷新";
  } catch (err) {
    el.style.color = "var(--danger, #ef4444)";
    el.textContent = "保存失败：" + err.message;
  }
});

// Save the node-health periodic re-test interval (minutes -> seconds). A
// separate, independent toggle from subscription auto-refresh; the scheduler
// reads /api/settings live, so no restart is needed.
document.getElementById("btn-save-health").addEventListener("click", async () => {
  const min = parseInt(document.getElementById("health-check-min").value, 10);
  const sec = (isNaN(min) ? 0 : Math.max(0, min)) * 60;
  const el = document.getElementById("health-save-result");
  try {
    const r = await postJson("/api/settings", { node_health_check_sec: sec });
    el.style.color = "";
    el.textContent =
      r.node_health_check_sec > 0
        ? `已保存：每 ${Math.round(r.node_health_check_sec / 60)} 分钟自动重测节点健康`
        : "已保存：已关闭节点健康定时重测";
  } catch (err) {
    el.style.color = "var(--danger, #ef4444)";
    el.textContent = "保存失败：" + err.message;
  }
});

// Global Top-N — configured only on the Settings page. Any change is persisted
// immediately (top_n = 0 when the toggle is off = export/subscribe everything)
// and drives BOTH the manual export (/api/export) and the standing subscribe
// URL (/sub). A /sub URL or /api/export body may still pass top_n to override
// it for a one-off.
async function saveTopN() {
  const on = document.getElementById("topn-on").checked;
  const n = parseInt(document.getElementById("topn").value, 10);
  const nn = on && !isNaN(n) && n > 0 ? n : 0;
  const el = document.getElementById("topn-save-result");
  try {
    const r = await postJson("/api/settings", { top_n: nn });
    if (el) {
      el.style.color = "";
      el.textContent = r.top_n > 0 ? `已保存：Top-${r.top_n}` : "已保存：不限制（全部节点）";
    }
  } catch (err) {
    // A silent failure here means the user believes Top-N is active while the
    // /sub URL still exports everything — always surface the error.
    if (el) {
      el.style.color = "var(--danger, #ef4444)";
      el.textContent = "保存失败：" + err.message;
    }
  }
}
document.getElementById("topn-on").addEventListener("change", saveTopN);
document.getElementById("topn").addEventListener("change", saveTopN);

// Save the external speed-test engine binary path to the backend (persisted to
// the SQLite meta table). Empty value clears it (engine disabled → basic TCP
// latency + throughput estimate only). The next speedtest picks it up live.
document.getElementById("btn-save-engine").addEventListener("click", async () => {
  const raw = document.getElementById("engine-bin").value || "";
  const val = raw.trim();
  const el = document.getElementById("engine-save-result");
  try {
    const r = await postJson("/api/settings", { engine_bin: val });
    el.style.color = "";
    el.textContent = r.engine_bin
      ? `已保存引擎：${r.engine_bin}（下次测速生效）`
      : "已保存：已关闭测速引擎（仅基础 TCP 测速）";
  } catch (err) {
    el.style.color = "var(--danger, #ef4444)";
    el.textContent = "保存失败：" + err.message;
  }
});

// Save the auto-remove threshold (persisted to the SQLite meta table). 0
// disables auto-removal. The next speedtest applies it and reports how many
// nodes were removed.
document.getElementById("btn-save-remove").addEventListener("click", async () => {
  const raw = parseInt(document.getElementById("remove-after").value, 10);
  const n = isNaN(raw) ? 0 : Math.max(0, raw);
  const el = document.getElementById("remove-save-result");
  try {
    const r = await postJson("/api/settings", { remove_after_fails: n });
    el.style.color = "";
    el.textContent = r.remove_after_fails > 0
      ? `已保存：连续不可用 ${r.remove_after_fails} 次后自动移除`
      : "已保存：已关闭自动移除";
  } catch (err) {
    el.style.color = "var(--danger, #ef4444)";
    el.textContent = "保存失败：" + err.message;
  }
});

// 保存「外部访问地址」：生成订阅网址时使用的外部可达主机（如 192.168.10.111）。
document.getElementById("btn-save-external").addEventListener("click", async () => {
  const raw = document.getElementById("external-host").value || "";
  const val = raw.trim();
  const el = document.getElementById("external-save-result");
  try {
    const r = await postJson("/api/settings", { external_host: val });
    G_SETTINGS.external_host = r.external_host || "";
    el.style.color = "";
    el.textContent = G_SETTINGS.external_host
      ? `已保存：外部地址 ${G_SETTINGS.external_host}`
      : "已保存：未设置外部地址（生成网址回退到本机 IP）";
  } catch (err) {
    el.style.color = "var(--danger, #ef4444)";
    el.textContent = "保存失败：" + err.message;
  }
});

// 保存 GitHub 账号与 token（token 仅本地保存，不通过接口明文回传）。
document.getElementById("btn-save-github").addEventListener("click", async () => {
  const user = (document.getElementById("github-user").value || "").trim();
  const token = (document.getElementById("github-token").value || "").trim();
  const el = document.getElementById("github-save-result");
  try {
    const payload = { github_user: user };
    if (token) payload.github_token = token;
    const r = await postJson("/api/settings", payload);
    el.style.color = "";
    el.textContent = r.has_github_token ? "已保存 GitHub 凭据（token 已配置）" : "已保存：未配置 token";
    // 清空 token 输入框，避免明文驻留页面
    document.getElementById("github-token").value = "";
  } catch (err) {
    el.style.color = "var(--danger, #ef4444)";
    el.textContent = "保存失败：" + err.message;
  }
});

document.getElementById("btn-clear-github-token").addEventListener("click", async () => {
  if (!confirm("确定清除本机保存的 GitHub Token？")) return;
  const el = document.getElementById("github-save-result");
  try {
    await postJson("/api/settings", { github_token: "" });
    document.getElementById("github-token").value = "";
    el.style.color = "";
    el.textContent = "已清除 GitHub Token";
  } catch (err) {
    el.style.color = "var(--danger, #ef4444)";
    el.textContent = "清除失败：" + err.message;
  }
});

// ---- nodes ----
let _nodes = [];
let _groupBySub = false;
let _page = 1;
let _pageSize = 50;
let _total = 0;
let _sortField = null;   // name | latency | speed | score (null = 默认按 name)
let _sortDesc = false;   // 升序/降序，由 sortNodes 管理

async function loadNodes(page) {
  if (page !== undefined) _page = page;
  const q = document.getElementById("f-q").value;
  const type = document.getElementById("f-type").value;
  const region = document.getElementById("f-region").value;
  const params = new URLSearchParams();
  if (q) params.set("q", q);
  if (type) params.set("type", type);
  if (region) params.set("region", region);
  if (_sortField) params.set("sort", _sortField);
  if (_sortField) params.set("desc", _sortDesc ? "true" : "false");
  params.set("page", _page);
  params.set("page_size", _pageSize);
  let resp;
  try {
    resp = await apiConditional("/api/proxies?" + params.toString());
  } catch (err) {
    // Surface the failure in the table itself instead of leaving a silently
    // blank list (which reads as "you have no nodes").
    const tbody = document.querySelector("#nodes-table tbody");
    if (tbody) {
        tbody.innerHTML =
        `<tr><td colspan="15" style="text-align:center;color:var(--danger,#ef4444);padding:16px">` +
        `节点列表加载失败：${escapeHtml(err.message)}（可点击「刷新」重试）</td></tr>`;
    }
    return;
  }
  _nodes = resp.items || [];
  _total = resp.total || 0;
  // Clamp the page: totals shrink (auto-remove / deleting a subscription /
  // narrower filters), and a stale _page past the last page would render an
  // empty table with working-looking pager buttons.
  const totalPages = Math.max(1, Math.ceil(_total / _pageSize));
  if (_page > totalPages) {
    return loadNodes(totalPages);
  }
  renderNodes(_nodes);
  renderPager();
}

function renderPager() {
  const totalPages = Math.max(1, Math.ceil(_total / _pageSize));
  const startN = _total === 0 ? 0 : (_page - 1) * _pageSize + 1;
  const endN = Math.min(_total, _page * _pageSize);
  document.getElementById("pg-info").textContent =
    `第 ${_page}/${totalPages} 页 · 显示 ${startN}-${endN} / 共 ${_total} 个`;
  document.getElementById("pg-first").disabled = _page <= 1;
  document.getElementById("pg-prev").disabled = _page <= 1;
  document.getElementById("pg-next").disabled = _page >= totalPages;
  document.getElementById("pg-last").disabled = _page >= totalPages;
}

function latencyClass(ms) {
  if (ms == null) return "lat-unknown";
  if (ms < 200) return "lat-good";
  if (ms < 500) return "lat-ok";
  return "lat-bad";
}

function scoreClass(s) {
  if (s == null) return "lat-unknown";
  if (s >= 60) return "lat-good";
  if (s >= 30) return "lat-ok";
  return "lat-bad";
}

function scoreText(s) {
  return s == null ? "—" : Number(s).toFixed(1);
}

function renderNodes(list) {
  const tbody = document.querySelector("#nodes-table tbody");
  const rowHtml = (p) => {
    const tcpLat = p.tcp_latency_ms != null ? `${p.tcp_latency_ms} ms` : "—";
    // 回环节点（127.*/localhost/::1 等）走本地回环，延迟/带宽无意义。
    const loopback = isLoopback(p.server);
    const httpTitle = loopback
      ? "回环/本地地址，测速无意义"
      : "经代理到 Google 204 的 HTTP 往返延迟（实测连通性依据；未测出表示 204 不通）";
    const unlock = p.unlock ? summaryUnlock(p.unlock) : "—";
    // 可用状态区分「引擎实测」与「仅 TCP 连通（未实测）」：已配置测速引擎、但节点
    // 从未被引擎实测（bandwidth_measured=false）的，虽能 TCP 连端口，代理隧道未必通
    // （与 clash 实测常矛盾），不应显示成已验证的绿色，改为琥珀色「可用·未实测」。
    // 未配置引擎时 TCP 即唯一信号，保持绿色「可用」不动。
    const engineConfigured = !!G_SETTINGS.engine_bin;
    const engineVerified = p.bandwidth_measured === true;
    const avail =
      p.available === false ? "down"
        : p.available === true ? (engineConfigured && !engineVerified ? "up-unverified" : "up")
        : "unknown";
    const dot =
      avail === "up"
        ? '<span class="dot up" title="经测速引擎实测可用"></span>可用'
        : avail === "up-unverified"
        ? '<span class="dot warn" title="仅 TCP 连通，未经测速引擎实测，不代表真实可用"></span>可用·未实测'
        : avail === "down"
        ? `<span class="dot down" title="不可用（引擎实测或 TCP 均不通）"></span>不可用${p.consecutive_failures > 0 ? " ×" + p.consecutive_failures : ""}`
        : '<span class="dot"></span>未测';
    return `<tr data-fp="${escapeHtml(p.fingerprint)}">
      <td class="col-check"><input type="checkbox" class="node-check" data-fp="${escapeHtml(p.fingerprint)}" data-name="${escapeHtml(p.name)}" /></td>
      <td>${escapeHtml(p.name)}</td>
      <td class="sub-cell" title="${escapeHtml(p.sub_name || "")}">${escapeHtml(p.sub_name || "—")}</td>
      <td><span class="tag">${p.type_}</span></td>
      <td>${escapeHtml(p.server)}</td>
      <td>${p.port}</td>
      <td>${escapeHtml(p.outbound_country || p.region || "OTHER")}</td>
      <td>${escapeHtml(p.outbound_country || "—")}</td>
      <td class="${latencyClass(p.tcp_latency_ms)}">${tcpLat}</td>
      <td class="bw-cell ${latencyClass(p.http_latency_ms)}" title="${httpTitle}">${httpLatCell(p)}</td>
      <td class="unlock-cell">${escapeHtml(unlock)}</td>
      <td>${dot}</td>
      <td class="${scoreClass(p.score)}">${scoreText(p.score)}</td>
      <td class="lasttest-cell">${formatLastTested(p.last_tested_at)}</td>
      <td class="row-actions"><button class="btn btn-copy-yaml" data-fp="${escapeHtml(p.fingerprint)}" data-name="${escapeHtml(p.name)}" title="复制该节点原始 clash-meta YAML（与测速/导出同源，便于在 clash-verge 中 1:1 比对）">Y</button><button class="btn btn-del-node" data-sub="${escapeHtml(p.sub_id)}" data-fp="${escapeHtml(p.fingerprint)}" data-name="${escapeHtml(p.name)}" title="删除该节点">✕</button></td>
    </tr>`;
  };

  if (_groupBySub) {
    // sub-store grouping: render nodes grouped by their source subscription
    const groups = {};
    for (const p of list) {
      const key = p.sub_name || "—";
      (groups[key] = groups[key] || []).push(p);
    }
    const ordered = Object.keys(groups).sort((a, b) => a.localeCompare(b));
    tbody.innerHTML = ordered
      .map((name) => {
        const rows = groups[name].map(rowHtml).join("");
        return `<tr class="group-row"><td colspan="15">${escapeHtml(name)} · ${groups[name].length} 个节点</td></tr>${rows}`;
      })
      .join("");
  } else {
    tbody.innerHTML = list.map(rowHtml).join("");
  }

  document.getElementById("nodes-count").textContent =
    `本页 ${list.length} 个 · 共 ${_total} 个节点`;

  const sel = document.getElementById("f-type");
  if (sel.options.length <= 1) {
    [...new Set(list.map((p) => p.type_))].forEach((t) => {
      const o = document.createElement("option");
      o.value = t;
      o.textContent = t;
      sel.appendChild(o);
    });
  }
}

document.getElementById("btn-group").addEventListener("click", (e) => {
  _groupBySub = !_groupBySub;
  e.currentTarget.classList.toggle("active", _groupBySub);
  renderNodes(_nodes);
});

function updateSortIndicators() {
  document
    .querySelectorAll("#nodes-table th[data-sort]")
    .forEach((th) => {
      const active = th.dataset.sort === _sortField;
      th.classList.toggle("sorted", active);
      th.classList.toggle("desc", active && _sortDesc);
    });
  document
    .getElementById("btn-sort-latency")
    .classList.toggle("active", _sortField === "latency");
  document
    .getElementById("btn-sort-score")
    .classList.toggle("active", _sortField === "score");
  document
    .getElementById("btn-sort-speed")
    .classList.toggle("active", _sortField === "httplat");
}

function sortNodes(field) {
  if (_sortField === field) {
    _sortDesc = !_sortDesc; // 再次点击同列 → 切换升降序
  } else {
    _sortField = field;
    // 默认方向：评分/速度降序（高在前），延迟/名称升序（低在前）
    _sortDesc = field === "score";
  }
  updateSortIndicators();
  // 全局排序由后端完成：重新拉取第一页即可得到全局最优的前 N 个，
  // 而不是仅对当前页的 50 个本地排序。
  loadNodes(1);
}

document.getElementById("btn-sort-latency").addEventListener("click", () => sortNodes("latency"));
document.getElementById("btn-sort-score").addEventListener("click", () => sortNodes("score"));
document.getElementById("btn-sort-speed").addEventListener("click", () => sortNodes("httplat"));

// clickable column headers (延迟 / 速度 / 评分) for sorting
document.querySelector("#nodes-table thead").addEventListener("click", (e) => {
  const th = e.target.closest("th[data-sort]");
  if (th) sortNodes(th.dataset.sort);
});

// delegated delete handler for the per-node "✕" buttons (rows are re-rendered
// on every load, so we listen on the stable table element instead).
document.getElementById("nodes-table").addEventListener("click", async (e) => {
  // 复制该节点原始 clash-meta YAML：与 SubHub 测速/导出同源，便于在 clash-verge 等
  // 客户端 1:1 比对。若这份 YAML 在 clash-verge 也通，则分歧在其订阅预处理/缓存；
  // 若也不通，则该节点本身在对应核心下确有协议层问题（提供可复现样本）。
  const ybtn = e.target.closest(".btn-copy-yaml");
  if (ybtn) {
    const fp = ybtn.dataset.fp;
    const name = ybtn.dataset.name || "该节点";
    try {
      const r = await api(`/api/proxy-yaml?fp=${encodeURIComponent(fp)}`);
      if (r.yaml) {
        try { await navigator.clipboard.writeText(r.yaml); } catch { /* 退化为 prompt */ }
        window.prompt(`已复制「${name}」的 clash-meta YAML 到剪贴板，也可手动复制：`, r.yaml);
      } else {
        alert("未找到该节点（可能已删除，请刷新列表）。");
      }
    } catch (err) {
      alert("获取节点 YAML 失败：" + err.message);
    }
    return;
  }
  const btn = e.target.closest(".btn-del-node");
  if (!btn) return;
  const name = btn.dataset.name || "该节点";
  if (!confirm(`确定从「${btn.dataset.sub}」删除节点「${name}」？`)) return;
  btn.disabled = true;
  try {
    await postJson("/api/proxies/delete", {
      sub_id: btn.dataset.sub,
      fingerprint: btn.dataset.fp,
    });
    await loadNodes();
    loadDashboard();
  } catch (err) {
    alert("删除失败：" + err.message);
    btn.disabled = false;
  }
});

// 读取 SSE 测速流并推进进度条，返回汇总 summary。「测速」「测速选中」共用。
async function runSpeedtest(params, url = "/api/speedtest") {
  const resp = await fetchWithAdminAuth(`${url}?${params.toString()}`);
  if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
  const reader = resp.body.getReader();
  const decoder = new TextDecoder();
  let buf = "";
  let summary = null;
  while (true) {
    const { value, done } = await reader.read();
    if (done) break;
    buf += decoder.decode(value, { stream: true });
    let idx;
    while ((idx = buf.indexOf("\n\n")) !== -1) {
      const chunk = buf.slice(0, idx);
      buf = buf.slice(idx + 2);
      for (const line of chunk.split("\n")) {
        if (!line.startsWith("data:")) continue;
        const payload = line.slice(5).trim();
        if (!payload) continue;
        let ev;
        try { ev = JSON.parse(payload); } catch { continue; }
        if (ev.type === "Progress") updateSpeedProgress(ev);
        else if (ev.type === "Done") summary = ev;
      }
    }
  }
  // 后端 Done 表示整轮结束（引擎整体起不来时可能没有逐节点 tick），
  // 强制把进度条收尾到 100%，避免停在中间百分比。
  if (summary) {
    const fill = document.getElementById("progress-fill");
    if (fill) fill.style.width = "100%";
    const cur = document.getElementById("progress-current");
    if (cur) cur.textContent = "测速完成";
  }
  return summary;
}

function speedSummaryText(summary) {
  if (!summary) return "";
  const { tested, reachable, avg_latency_ms, with_http, removed, threshold } = summary;
  let msg =
    `测速完成：共 ${tested} 个，可达 ${reachable} 个，` +
    `平均延迟 ${avg_latency_ms != null ? avg_latency_ms + " ms" : "—"}（实测连通 ${with_http} 个）`;
  if (removed > 0) msg += `；已自动移除连续不可用节点 ${removed} 个（阈值 ${threshold} 次）`;
  return msg;
}

document.getElementById("btn-speedtest").addEventListener("click", async (e) => {
  const btn = e.currentTarget;
  const resultEl = document.getElementById("speedtest-result");
  btn.disabled = true;
  if (resultEl) resultEl.textContent = "";
  const mode = document.getElementById("test-mode").value;
  const modeText = mode === "untested" ? "未测过的节点" : mode === "failed" ? "测速失败的节点" : "全部节点";
  showSpeedProgress(`正在测速${modeText}（TCP 延迟 → 引擎 HTTP 延迟，进度条覆盖全程）…`);
  const params = new URLSearchParams({ timeout_ms: 4000, concurrency: 20, mode });
  try {
    const summary = await runSpeedtest(params);
    await loadNodes();
    loadDashboard();
    if (resultEl && summary) resultEl.textContent = speedSummaryText(summary);
  } catch (err) {
    alert("测速失败: " + err.message);
  } finally {
    hideProgress();
    btn.disabled = false;
  }
});

// 选中节点单独测速：收集勾选的 fingerprint 传给 /api/speedtest?ids=...
document.getElementById("btn-speedtest-selected").addEventListener("click", async (e) => {
  const btn = e.currentTarget;
  const resultEl = document.getElementById("speedtest-result");
  const checked = [...document.querySelectorAll("#nodes-table tbody .node-check:checked")];
  const ids = checked.map((cb) => cb.dataset.fp);
  if (ids.length === 0) {
    alert("请先在节点前的复选框勾选要测速的节点（可多选），再点「测速选中」。");
    return;
  }
  btn.disabled = true;
  if (resultEl) resultEl.textContent = "";
  showSpeedProgress(`正在测速选中的 ${ids.length} 个节点（TCP 延迟 → 引擎 HTTP 延迟）…`);
  const params = new URLSearchParams({ timeout_ms: 4000, concurrency: 20 });
  // fingerprint 本身含逗号（常见于 vless+ws 的 path），不能用逗号拼接，
  // 否则服务端按逗号切割会把 fingerprint 切碎、静默匹配不到。改为把选中
  // 的 fingerprint 列表作为一个 URL 编码的 JSON 数组传给 ids 参数。
  params.set("ids", JSON.stringify(ids));
  try {
    const summary = await runSpeedtest(params);
    await loadNodes();
    loadDashboard();
    if (resultEl && summary) resultEl.textContent = speedSummaryText(summary);
  } catch (err) {
    alert("测速失败: " + err.message);
  } finally {
    hideProgress();
    btn.disabled = false;
  }
});

// 全选 / 取消全选本页节点
document.getElementById("check-all").addEventListener("change", (e) => {
  const checked = e.target.checked;
  document.querySelectorAll("#nodes-table tbody .node-check").forEach((cb) => { cb.checked = checked; });
});

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, (c) =>
    ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c])
  );
}

// 与后端 is_loopback_server 对齐：判断节点 host 是否为回环/本地/未指定地址。
// 命中（127.*、::1、0.0.0.0、localhost、[::1] 等）的节点走本地回环，
// 测出的「带宽」只是内存拷贝而非真实代理速度，应在 UI 标注「不适用」。
function isLoopback(server) {
  if (!server) return false;
  let s = String(server).trim().replace(/^\[|\]$/g, "");
  if (s.toLowerCase() === "localhost") return true;
  // IPv4 回环段 127.0.0.0/8，以及未指定的 0.0.0.0
  if (/^127\./.test(s) || s === "0.0.0.0") return true;
  // IPv6 回环 ::1 与未指定 ::
  if (s === "::1" || s === "::") return true;
  return false;
}

// HTTP 延迟单元格：展示经代理到 Google 204 的 HTTP 往返耗时（实测连通性的真实延迟）。
//   回环 = 本地地址，测速无意义；
//   null = 未测出（204 不通 / 未实测）。
// 返回可直接塞进 <td> 的 HTML 片段。
function httpLatCell(p) {
  if (isLoopback(p.server)) {
    return `<span class="bw-tag loopback">回环</span>不适用`;
  }
  if (p.http_latency_ms == null) return "—";
  return `${p.http_latency_ms} ms`;
}

// 上次测速时间戳（epoch 毫秒）→ 本地日期时间；无记录显示「—」
function formatLastTested(ts) {
  if (ts == null) return "—";
  const d = new Date(Number(ts));
  if (isNaN(d.getTime())) return "—";
  const pad = (n) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

document.getElementById("btn-refresh").addEventListener("click", loadNodes);

document.getElementById("btn-geo").addEventListener("click", async (e) => {
  const btn = e.currentTarget;
  btn.disabled = true;
  const mode = document.getElementById("test-mode").value;
  const modeText = mode === "untested" ? "未测过的节点" : mode === "failed" ? "测速失败的节点" : "全部节点";
  showProgress(`正在检测${modeText}的出口地区…`);
  try {
    const countries = await postJson("/api/geo-detect", { timeout_ms: 8000, concurrency: 10, mode });
    await loadNodes();
    if (!countries || countries.length === 0) {
      alert(`当前范围（${modeText}）内没有可检测的节点。`);
    } else {
      // 后端返回字段是 outbound_country（不是 country）。
      const detected = countries.filter((c) => c && c.outbound_country).length;
      if (detected === 0) {
        alert("未检测到任何出口地区。\n出口地区检测需要先在「设置」中配置测速引擎（mihomo / sing-box 路径，即 SUBHUB_ENGINE_BIN）。未配置时该功能不生效。");
      } else {
        document.getElementById("nodes-count").textContent =
          `出口地区检测完成：${detected}/${countries.length} 个节点已识别出口地区（见节点表「出口」列）`;
      }
    }
  } catch (err) {
    alert("出口地区检测失败：请先配置 SUBHUB_ENGINE_BIN（mihomo / sing-box 路径）\n" + err.message);
  } finally {
    hideProgress();
    btn.disabled = false;
  }
});

document.getElementById("btn-unlock").addEventListener("click", async (e) => {
  const btn = e.currentTarget;
  btn.disabled = true;
  const mode = document.getElementById("test-mode").value;
  const modeText = mode === "untested" ? "未测过的节点" : mode === "failed" ? "测速失败的节点" : "全部节点";
  showProgress(`正在检测${modeText}的流媒体解锁情况（需配置 SUBHUB_ENGINE_BIN）…`);
  try {
    const r = await postJson("/api/unlock-detect", { timeout_ms: 8000, mode });
    await loadNodes();
    if (!r || r.length === 0) {
      alert(`当前范围（${modeText}）内没有可检测的节点。`);
    } else {
      const total = r.length;
      // 后端返回的是摘要字符串 `unlock`（ProxyUnlock::summary），不是 services 对象。
      const anyUnlock = r.some((u) => u && u.unlock && u.unlock !== "—");
      if (!anyUnlock) {
        alert("未检测到任何解锁信息。\n解锁检测需要先在「设置」中配置测速引擎（mihomo / sing-box 路径，即 SUBHUB_ENGINE_BIN）。未配置时该功能不生效。");
      } else {
        document.getElementById("nodes-count").textContent =
          `解锁检测完成：${total} 个节点（见节点表「解锁」列）`;
      }
    }
  } catch (err) {
    alert("解锁检测失败：请先配置 SUBHUB_ENGINE_BIN（mihomo / sing-box 路径）\n" + err.message);
  } finally {
    hideProgress();
    btn.disabled = false;
  }
});

document.getElementById("btn-cleanup").addEventListener("click", async (e) => {
  const btn = e.currentTarget;
  if (!confirm("将永久删除所有已测且不可用的节点，未测节点会保留。确定继续？")) return;
  btn.disabled = true;
  showProgress("正在清理不可用节点…");
  try {
    const r = await postJson("/api/nodes/cleanup", {});
    await loadNodes();
    loadDashboard();
    alert(`已清理 ${r.removed} 个不可用节点`);
  } catch (err) {
    alert("清理失败: " + err.message);
  } finally {
    hideProgress();
    btn.disabled = false;
  }
});

document.getElementById("btn-refresh-all").addEventListener("click", async (e) => {
  const btn = e.currentTarget;
  btn.disabled = true;
  try {
    const list = await api("/api/subscriptions");
    const n = list.length;
    for (let i = 0; i < n; i++) {
      const s = list[i];
      showProgress(`正在刷新订阅（${i + 1}/${n}）：${s.name}`);
      await postJson("/api/subscriptions/" + s.id + "/refresh", {}).catch(() => {});
    }
    loadSubs("sub-list-manage", true);
    loadDashboard();
  } catch (err) {
    alert("刷新失败: " + err.message);
  } finally {
    hideProgress();
    btn.disabled = false;
  }
});
["f-q", "f-type", "f-region"].forEach((id) =>
  document.getElementById(id).addEventListener("input", () => {
    clearTimeout(window._t);
    window._t = setTimeout(() => {
      _page = 1;
      loadNodes();
    }, 250);
  })
);

// Subscription quick-search: filter the "当前订阅" list by name / source.
const subQ = document.getElementById("sub-q");
if (subQ) {
  subQ.addEventListener("input", () => {
    clearTimeout(window._tsub);
    window._tsub = setTimeout(() => loadSubs("sub-list-manage", true), 250);
  });
}

// ---- node list pagination ----
document.getElementById("pg-first").addEventListener("click", () => loadNodes(1));
document.getElementById("pg-prev").addEventListener("click", () =>
  loadNodes(Math.max(1, _page - 1))
);
document.getElementById("pg-next").addEventListener("click", () => loadNodes(_page + 1));
document.getElementById("pg-last").addEventListener("click", () => loadNodes(Math.max(1, Math.ceil(_total / _pageSize))));
document.getElementById("pg-size").addEventListener("change", (e) => {
  _pageSize = parseInt(e.target.value, 10) || 50;
  _page = 1;
  loadNodes();
});

// ---- local subscription URL (direct pull) ----
// 构造 /sub 查询参数（不含主机/端口），供「生成地址」与「上传 Gist」复用，
// 保证两种分发渠道生成的订阅完全一致。
function buildSubParams() {
  const format = document.getElementById("exp-format").value;
  const params = new URLSearchParams();
  params.set("format", format);
  let unsupported = false;
  // GET /sub accepts one value per key; a repeated q/region/type would produce
  // a query string the server cannot deserialize (400). Keep the first and
  // flag the rest instead of generating a broken subscribe URL.
  const seenFilterKeys = new Set();
  document.querySelectorAll("#filters .filter-row").forEach((r) => {
    const f = r.querySelector(".f-field").value;
    const mode = r.querySelector(".f-mode").value;
    const m = r.querySelector(".f-match").value;
    const v = r.querySelector(".f-value").value.trim();
    if (!v) return;
    // The GET /sub URL supports include-filters only (name/region contains,
    // type exact). exclude / regex filters can't be encoded in the URL.
    if (mode !== "include") {
      unsupported = true;
      return;
    }
    let key = null;
    if (f === "name" && m === "contains") key = "q";
    else if (f === "region" && m === "contains") key = "region";
    else if (f === "type" && m === "exact") key = "type";
    if (!key) {
      unsupported = true;
      return;
    }
    if (seenFilterKeys.has(key)) {
      unsupported = true;
      return;
    }
    seenFilterKeys.add(key);
    params.set(key, v);
  });
  const sortKey = document.getElementById("op-sort-key").value;
  if (sortKey) {
    params.set("sort", sortKey);
    params.set("desc", document.getElementById("op-sort-dir").value === "true" ? "1" : "0");
  }
  const pat = document.getElementById("op-rename-pat").value.trim();
  const rep = document.getElementById("op-rename-rep").value;
  if (pat) {
    params.set("rename_pat", pat);
    params.set("rename_rep", rep);
  }
  // 延迟上限（ms）编码进网址，与手动导出一致。带宽下限不再在 UI 暴露：
  // 当前引擎测速不采集新带宽，阈值只能作用于历史数据，容易造成误导。
  const lat = parseInt(document.getElementById("op-max-lat").value, 10);
  if (!isNaN(lat) && lat > 0) params.set("max_lat", String(lat));
  return { params, unsupported };
}

// Normalize a user-supplied "external host" into a `host` / `host:port`
// authority. The settings API only accepts bare hosts, but values restored
// from older backups (or typed by hand before validation) may still contain a
// scheme or path — strip those instead of producing `http://http://...`.
function shareAuthority(raw) {
  const s = String(raw || "").trim();
  if (!s) return "";
  try {
    const u = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(s) ? s : `http://${s}`);
    if (!u.hostname) return "";
    return u.port ? `${u.hostname}:${u.port}` : u.hostname;
  } catch {
    return "";
  }
}

function authorityHasPort(authority) {
  try {
    return new URL(`http://${authority}`).port !== "";
  } catch {
    return false;
  }
}

// Build a GET /sub URL that encodes the current format + operator transform,
// so it can be pasted straight into a proxy client's "subscription" field.
function buildShareUrl() {
  const { params, unsupported } = buildSubParams();
  // 生成订阅网址：优先用「外部访问地址」（如 192.168.10.111），其次本机局域网 IP，
  // 均无效时回退到当前窗口所在主机。携带端口的地址不重复补端口；页面本身在
  // 默认端口（反代 80/443）时也不补 3005，避免生成打不开的地址。
  const configured =
    shareAuthority(G_SETTINGS.external_host) || shareAuthority(G_SETTINGS.lan_ip);
  const pageHost = window.location.hostname;
  const pagePort = window.location.port; // "" for default ports
  const authority = configured
    ? authorityHasPort(configured) || !pagePort
      ? configured
      : `${configured}:${pagePort}`
    : pagePort
      ? `${pageHost}:${pagePort}`
      : pageHost;
  const scheme = window.location.protocol === "https:" ? "https" : "http";
  return { url: `${scheme}://${authority}/sub?` + params.toString(), unsupported };
}

document.getElementById("btn-gen-url").addEventListener("click", () => {
  const { url, unsupported } = buildShareUrl();
  document.getElementById("sub-url").value = url;
  document.getElementById("sub-url-info").textContent = unsupported
    ? "已生成（注意：排除 / 正则类筛选、或同一字段的多条筛选无法完整编码进网址；后者只保留第一条，需完整效果请改用「合并并导出」）"
    : "已生成。把此地址填到客户端「订阅」即可直接拉取。";
});

document.getElementById("btn-copy-url").addEventListener("click", async () => {
  const v = document.getElementById("sub-url").value;
  if (!v) return;
  try {
    await navigator.clipboard.writeText(v);
    document.getElementById("sub-url-info").textContent = "已复制到剪贴板。";
  } catch {
    document.getElementById("sub-url-info").textContent = "复制失败，请手动选择地址复制。";
  }
});

// 上传当前订阅到 GitHub Gist：复用 buildSubParams() 保证产物与 /sub 完全一致，
// 服务端回退到「设置」页持久化的 GitHub 账号 / token。
document.getElementById("btn-gist-upload").addEventListener("click", async () => {
  const btn = document.getElementById("btn-gist-upload");
  const resEl = document.getElementById("gist-result");
  const urlEl = document.getElementById("gist-url");
  const { params, unsupported } = buildSubParams();
  if (unsupported) {
    resEl.style.color = "var(--danger, #ef4444)";
    resEl.textContent = "当前包含无法编码到订阅地址的排除/正则筛选，已拒绝上传；请先移除这些筛选或改用合并导出。";
    return;
  }
  // URLSearchParams → 服务端 GistUploadReq 期望的单值对象（每 key 取首值）。
  const body = {};
  for (const key of new Set(params.keys())) body[key] = params.get(key);
  // Gist 是公开可读的：上传内容包含节点凭据，必须让用户明确确认。
  if (
    !confirm(
      "将把所有订阅（含节点服务器与密码/密钥）上传到公开 Gist，任何拿到地址的人都能读取。确定继续？"
    )
  ) {
    return;
  }
  btn.disabled = true;
  resEl.style.color = "";
  resEl.textContent = "上传中…";
  try {
    const r = await postJson("/api/gist/upload", body);
    urlEl.value = r.url;
    resEl.textContent = r.ok
      ? "已上传到 Gist，远程地址可在其他设备直接拉取。"
      : "上传完成但状态异常，请检查 GitHub 凭据。";
  } catch (err) {
    resEl.style.color = "var(--danger, #ef4444)";
    resEl.textContent = "上传失败：" + err.message;
  } finally {
    btn.disabled = false;
  }
});

document.getElementById("btn-copy-gist").addEventListener("click", async () => {
  const v = document.getElementById("gist-url").value;
  if (!v) return;
  try {
    await navigator.clipboard.writeText(v);
    const resEl = document.getElementById("gist-result");
    resEl.style.color = "";
    resEl.textContent = "Gist 地址已复制到剪贴板。";
  } catch {
    document.getElementById("gist-result").textContent = "复制失败，请手动选择地址复制。";
  }
});

// ---- merge / export with operators ----
function ensureFilterRow() {
  const box = document.getElementById("filters");
  if (box.children.length === 0) addFilterRow();
}

function addFilterRow() {
  const box = document.getElementById("filters");
  const row = document.createElement("div");
  row.className = "filter-row";
  row.innerHTML = `
    <select class="f-field">
      <option value="name">名称</option>
      <option value="type">类型</option>
      <option value="region">地区</option>
      <option value="server">服务器</option>
    </select>
    <select class="f-mode">
      <option value="include">包含</option>
      <option value="exclude">排除</option>
    </select>
    <select class="f-match">
      <option value="contains">包含</option>
      <option value="regex">正则</option>
      <option value="exact">精确</option>
    </select>
    <input class="f-value" placeholder="值" />
    <button class="btn f-del">×</button>`;
  row.querySelector(".f-del").addEventListener("click", () => row.remove());
  box.appendChild(row);
}

document.getElementById("btn-add-filter").addEventListener("click", addFilterRow);

function buildTransform() {
  const filters = [...document.querySelectorAll("#filters .filter-row")]
    .map((r) => ({
      field: r.querySelector(".f-field").value,
      mode: r.querySelector(".f-mode").value,
      match_: r.querySelector(".f-match").value,
      value: r.querySelector(".f-value").value,
    }))
    .filter((f) => f.value.trim().length > 0);

  const sortKey = document.getElementById("op-sort-key").value;
  const sort = sortKey
    ? {
        key: sortKey,
        desc: document.getElementById("op-sort-dir").value === "true",
      }
    : null;

  const pat = document.getElementById("op-rename-pat").value.trim();
  const rep = document.getElementById("op-rename-rep").value;
  const rename = pat ? { pattern: pat, replacement: rep } : null;

  // 最大延迟（ms）。带宽下限不在 UI 暴露（引擎已不采集新带宽，阈值只能
  // 作用于历史数据）；后端仍保留 min_bandwidth_bps 字段以兼容旧分享链接。
  const lat = parseInt(document.getElementById("op-max-lat").value, 10);
  const max_latency_ms = !isNaN(lat) && lat > 0 ? lat : null;

  const t = { filters, sort, rename };
  if (max_latency_ms != null) t.max_latency_ms = max_latency_ms;
  if (!filters.length && !sort && !rename && max_latency_ms == null) return null;
  return t;
}

document.getElementById("btn-export").addEventListener("click", async () => {
  try {
    const format = document.getElementById("exp-format").value;
    const transform = buildTransform();
    // Top-N is now driven by the global setting (Settings page); both this
    // export and the standing /sub URL read it. A top_n on the URL/body would
    // still override, but the WebUI omits it so the unified config wins.
    const body = { format, transform };
    const r = await postJson("/api/export", body);
    document.getElementById("export-out").value = r.content;
    document.getElementById("export-info").textContent = `已导出 ${r.count} 个节点 (${r.format})`;
  } catch (e) {
    document.getElementById("export-out").value = "";
    document.getElementById("export-info").textContent = `导出失败: ${e.message}`;
  }
});

document.getElementById("btn-copy").addEventListener("click", async () => {
  await navigator.clipboard.writeText(document.getElementById("export-out").value);
});

document.getElementById("btn-download").addEventListener("click", () => {
  const fmt = document.getElementById("exp-format").value;
  const ext = fmt === "v2ray" || fmt === "sing-box" ? "json" : fmt === "surge" ? "conf" : "yaml";
  const blob = new Blob([document.getElementById("export-out").value], {
    type: "text/plain",
  });
  const a = document.createElement("a");
  a.href = URL.createObjectURL(blob);
  a.download = `subhub.${ext}`;
  a.click();
});

// 保存「连续 N 天无可用则删除订阅」阈值
document.getElementById("btn-save-remove-sub").addEventListener("click", async () => {
  const days = parseInt(document.getElementById("remove-sub-days").value, 10);
  const d = isNaN(days) ? 0 : Math.max(0, days);
  const el = document.getElementById("remove-sub-save-result");
  try {
    const r = await postJson("/api/settings", { remove_sub_after_days: d });
    el.style.color = "";
    el.textContent = r.remove_sub_after_days > 0
      ? `已保存：连续 ${r.remove_sub_after_days} 天无可用则删除订阅`
      : "已保存：已关闭自动清理";
  } catch (err) {
    el.style.color = "var(--danger, #ef4444)";
    el.textContent = "保存失败：" + err.message;
  }
});

// 立即清理「连续 N 天无可用」的订阅
document.getElementById("btn-prune-now").addEventListener("click", async () => {
  const el = document.getElementById("prune-result");
  if (!confirm("将永久删除连续超过设定天数无可用节点的订阅，确定继续？")) return;
  el.textContent = "清理中…";
  try {
    const r = await postJson("/api/subscriptions/prune", {});
    el.style.color = "";
    el.textContent = r.removed > 0 ? `已清理 ${r.removed} 个长期无可用节点的订阅` : "无需清理";
  } catch (err) {
    el.style.color = "var(--danger, #ef4444)";
    el.textContent = "清理失败：" + err.message;
  }
});

// 导出配置（下载 JSON 文件）
document.getElementById("btn-export-config").addEventListener("click", async () => {
  const el = document.getElementById("config-result");
  try {
    const r = await fetchWithAdminAuth("/api/settings/export");
    if (!r.ok) throw new Error("HTTP " + r.status);
    const blob = await r.blob();
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = "subhub-settings.json";
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
    el.style.color = "";
    el.textContent = "已导出配置";
  } catch (err) {
    el.style.color = "var(--danger, #ef4444)";
    el.textContent = "导出失败：" + err.message;
  }
});

// 导入配置（从 JSON 文件恢复，部分更新）
document.getElementById("btn-import-config").addEventListener("click", () => {
  document.getElementById("config-file").click();
});
document.getElementById("config-file").addEventListener("change", async (e) => {
  const file = e.target.files && e.target.files[0];
  if (!file) return;
  const el = document.getElementById("config-result");
  el.textContent = "导入中…";
  try {
    const text = await file.text();
    JSON.parse(text); // 先校验是否为合法 JSON
    await postJson("/api/settings/import", JSON.parse(text));
    await loadSettings();
    el.style.color = "";
    el.textContent = "已导入配置";
  } catch (err) {
    el.style.color = "var(--danger, #ef4444)";
    el.textContent = "导入失败：" + err.message;
  } finally {
    e.target.value = "";
  }
});

// ---- init ----
loadSettings();
checkStatus();
loadDashboard();
