import {
  DEFAULT_GLASS_CONFIG,
  GLASS_BOUNDS,
  LiquidGlass,
  Spring2D,
  getDisplacementStats,
} from "./liquid-glass.js";

const tauriCore = window.__TAURI__?.core;
const tauriEvent = window.__TAURI__?.event;
const tauriWindow = window.__TAURI__?.window;

const invoke = (cmd, args = {}) =>
  tauriCore ? tauriCore.invoke(cmd, args) : Promise.reject(new Error("Tauri API indisponível"));

const state = {
  tab: "processes",
  snapshot: null,
  selectedPid: null,
  selectedName: null,
  selectedExe: null,
  search: "",
  sortBy: "cpu",
  sortDesc: true,
  compact: false,
  perfSelected: "cpu",
  iconCache: new Map(),
  iconPending: new Set(),
};

/* ---------- Utilities ---------- */
function fmtMem(mb) {
  if (!Number.isFinite(mb)) return "0 MB";
  return `${mb.toFixed(1).replace(".", ",")} MB`;
}

function fmtDisk(mbs) {
  if (!Number.isFinite(mbs) || mbs < 0.05) return "0 MB/s";
  return `${mbs.toFixed(1).replace(".", ",")} MB/s`;
}

function fmtNet(mbps) {
  if (!Number.isFinite(mbps) || mbps < 0.05) return "0 Mbps";
  return `${mbps.toFixed(1).replace(".", ",")} Mbps`;
}

function fmtCpu(pct) {
  if (!Number.isFinite(pct) || pct < 0.05) return "0%";
  return `${pct.toFixed(1).replace(".", ",")}%`;
}

function heatClass(val, t1, t2, t3) {
  if (val >= t3) return "heat heat-3";
  if (val >= t2) return "heat heat-2";
  if (val >= t1) return "heat heat-1";
  return "";
}

let toastTimer = 0;
function showToast(msg) {
  const el = document.getElementById("toast");
  el.textContent = msg;
  el.classList.remove("hidden");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.add("hidden"), 2800);
}

/* ---------- Sparkline SVG Renderer ---------- */
function renderSparkline(svgId, series, strokeColor, fillColor) {
  const svg = document.getElementById(svgId);
  if (!svg || !series || series.length < 2) return;
  const w = 180;
  const h = 34;
  const n = series.length;
  const pts = series.map((v, i) => {
    const x = (i / (n - 1)) * w;
    const y = h - 3 - (Math.max(0, Math.min(100, v)) / 100) * (h - 7);
    return `${x.toFixed(1)},${y.toFixed(1)}`;
  });
  const line = `M ${pts.join(" L ")}`;
  const area = `${line} L ${w},${h} L 0,${h} Z`;
  const gradId = `g-${svgId}`;
  svg.innerHTML = `
    <defs>
      <linearGradient id="${gradId}" x1="0" y1="0" x2="0" y2="1">
        <stop offset="0%" stop-color="${fillColor}" stop-opacity="0.45"/>
        <stop offset="100%" stop-color="${fillColor}" stop-opacity="0.02"/>
      </linearGradient>
    </defs>
    <path d="${area}" fill="url(#${gradId})"/>
    <path d="${line}" fill="none" stroke="${strokeColor}" stroke-width="1.8" stroke-linecap="round"/>
  `;
}

/* ---------- Throttled Async EXE Icon Loader (zero main-thread lag) ---------- */
const iconQueue = [];
let activeIconLoads = 0;
const MAX_CONCURRENT_ICONS = 6;

function pumpIconQueue() {
  while (activeIconLoads < MAX_CONCURRENT_ICONS && iconQueue.length > 0) {
    const exePath = iconQueue.shift();
    activeIconLoads += 1;
    invoke("get_exe_icon_data_url", { exePath })
      .then((url) => {
        if (url) {
          state.iconCache.set(exePath, url);
          document.querySelectorAll(`img[data-exe="${CSS.escape(exePath)}"]`).forEach((el) => {
            el.src = url;
            el.style.display = "";
          });
        }
      })
      .catch(() => {})
      .finally(() => {
        activeIconLoads -= 1;
        state.iconPending.delete(exePath);
        pumpIconQueue();
      });
  }
}

function requestExeIcon(exePath, imgEl, priority = false) {
  if (!exePath) return;
  const cached = state.iconCache.get(exePath);
  if (cached) {
    imgEl.src = cached;
    return;
  }
  if (state.iconPending.has(exePath)) return;
  state.iconPending.add(exePath);
  if (priority) iconQueue.unshift(exePath);
  else iconQueue.push(exePath);
  pumpIconQueue();
}

/* ---------- Navigation + Spring Pill ---------- */
const navSpring = new Spring2D(0, 0, 320, 28);

function moveNavPill(btn) {
  const pill = document.getElementById("nav-spring-pill");
  const nav = document.getElementById("sidebar-nav");
  if (!pill || !btn || !nav) return;
  if (!nav.contains(btn)) {
    pill.style.opacity = "0";
    return;
  }
  pill.style.opacity = "1";
  const targetY = btn.offsetTop;
  pill.style.height = `${btn.offsetHeight}px`;
  navSpring.setTarget(0, targetY, (_, y) => {
    pill.style.transform = `translate3d(0, ${y.toFixed(2)}px, 0)`;
  });
}

function switchTab(tabId) {
  state.tab = tabId;
  document.querySelectorAll(".nav-item").forEach((btn) => {
    const active = btn.dataset.tab === tabId;
    btn.classList.toggle("active", active);
    if (active) moveNavPill(btn);
  });
  document.querySelectorAll(".tab-panel").forEach((panel) => {
    panel.classList.toggle("active", panel.id === `tab-${tabId}`);
  });

  // Only collect expensive PDH GPU counters on tabs that display GPU
  const needGpu = tabId === "performance" || tabId === "details";
  invoke("set_polling_flags", { collectGpu: needGpu, collectPerCore: false }).catch(() => {});

  if (tabId === "services" || tabId === "startup") invoke("refresh_now").catch(() => {});
  renderCurrentTab();
}

function fmtUptime(secs) {
  const s = Math.max(0, Math.floor(secs || 0));
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = s % 60;
  const pad = (n) => String(n).padStart(2, "0");
  return `${d}:${pad(h)}:${pad(m)}:${pad(r)}`;
}

/* ---------- Render Processes ---------- */
function renderProcesses() {
  const snap = state.snapshot;
  if (!snap) return;

  const memPct = snap.total_memory ? (snap.used_memory / snap.total_memory) * 100 : 0;
  const diskPct = snap.disk_summaries?.[0]?.active_percent ?? 0;
  const netPct = Math.min(100, ((snap.total_net_bps || 0) * 8 / 100_000_000) * 100);
  const diskHist = snap.disk_summaries?.[0]?.history || [];
  const netHist = snap.net_summaries?.[0]?.history || [];

  document.getElementById("kpi-cpu-val").textContent = `${Math.round(snap.cpu_usage || 0)}%`;
  document.getElementById("kpi-mem-val").textContent = `${Math.round(memPct)}%`;
  document.getElementById("kpi-disk-val").textContent = `${Math.round(diskPct)}%`;
  document.getElementById("kpi-net-val").textContent = `${Math.round(netPct)}%`;

  renderSparkline("spark-cpu", snap.cpu_history, "#64b5ff", "#4da3ff");
  renderSparkline("spark-mem", snap.mem_history, "#c684ff", "#b86bff");
  renderSparkline("spark-disk", diskHist, "#4ef0d4", "#38e2c4");
  renderSparkline("spark-net", netHist, "#ffb062", "#ff9c42");

  const statsEl = document.getElementById("footer-stats");
  statsEl.textContent = `${snap.perf_counts.process_count} processos · ${snap.perf_counts.thread_count} threads · ${snap.perf_counts.handle_count} identificadores`;

  const q = state.search.trim().toLowerCase();
  const procs = (snap.processes || []).filter((p) => {
    if (!q) return true;
    return p.name.toLowerCase().includes(q) || String(p.pid).includes(q);
  });

  procs.sort((a, b) => {
    let d = 0;
    if (state.sortBy === "name") d = a.name.localeCompare(b.name);
    else if (state.sortBy === "mem") d = (a.memory_bytes || 0) - (b.memory_bytes || 0);
    else if (state.sortBy === "disk") d = (a.disk_bps || 0) - (b.disk_bps || 0);
    else if (state.sortBy === "net") d = 0;
    else d = (a.cpu_percent || 0) - (b.cpu_percent || 0);
    return state.sortDesc ? -d : d;
  });

  const apps = procs.filter((p) => p.is_app);
  const bg = state.compact ? [] : procs.filter((p) => !p.is_app);

  const list = document.getElementById("process-list");
  const frag = document.createDocumentFragment();

  let bgDeferredRaf = 0;

  const createProcRow = (p) => {
    const cpu = p.cpu_percent || 0;
    const memMb = (p.memory_bytes || 0) / 1048576;
    const diskMbs = (p.disk_bps || 0) / 1048576;
    const row = document.createElement("div");
    row.className = `table-row proc-cols${state.selectedPid === p.pid ? " selected" : ""}`;
    row.dataset.pid = p.pid;

    const cachedIcon = p.exe_path ? state.iconCache.get(p.exe_path) : null;
    const iconHtml = p.exe_path
      ? `<img class="proc-icon" data-exe="${p.exe_path.replace(/"/g, "&quot;")}" ${cachedIcon ? `src="${cachedIcon}"` : `style="display:none"`} alt="" />`
      : `<span class="proc-icon-fallback">${p.name.charAt(0).toUpperCase()}</span>`;

    row.innerHTML = `
      <div class="cell-name">${iconHtml}<span>${p.name}</span></div>
      <div style="color:var(--text-muted);font-size:11.5px">${p.status || ""}</div>
      <div class="num"><span class="${heatClass(cpu, 1, 8, 20)}">${fmtCpu(cpu)}</span></div>
      <div class="num"><span class="${heatClass(memMb, 80, 350, 900)}">${fmtMem(memMb)}</span></div>
      <div class="num"><span class="${heatClass(diskMbs, 0.2, 5, 25)}">${fmtDisk(diskMbs)}</span></div>
      <div class="num">${fmtNet(0)}</div>
    `;

    row.addEventListener("click", () => {
      state.selectedPid = p.pid;
      state.selectedName = p.name;
      state.selectedExe = p.exe_path;
      document.getElementById("btn-end-task").disabled = false;
      list.querySelectorAll(".table-row.selected").forEach((el) => el.classList.remove("selected"));
      row.classList.add("selected");
    });

    row.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      state.selectedPid = p.pid;
      state.selectedName = p.name;
      state.selectedExe = p.exe_path;
      openProcessContextMenu(e.clientX, e.clientY, p);
    });

    if (p.exe_path && !state.iconCache.has(p.exe_path)) {
      const img = row.querySelector("img.proc-icon");
      if (img) requestExeIcon(p.exe_path, img, p.is_app);
    }
    return row;
  };

  const prevScroll = list.scrollTop;
  // Render all visible rows immediately (<2ms) and stream off-screen background tail on next animation frame
  const IMMEDIATE_BG = prevScroll > 120 ? bg.length : 40;
  if (apps.length) {
    const hdr = document.createElement("div");
    hdr.className = "group-row";
    hdr.textContent = `Aplicativos (${apps.length})`;
    frag.appendChild(hdr);
    for (const p of apps) frag.appendChild(createProcRow(p));
  }
  if (bg.length) {
    const hdr = document.createElement("div");
    hdr.className = "group-row";
    hdr.textContent = `Processos em segundo plano (${bg.length})`;
    frag.appendChild(hdr);
    const immediateSlice = bg.slice(0, IMMEDIATE_BG);
    for (const p of immediateSlice) frag.appendChild(createProcRow(p));
  }

  list.innerHTML = "";
  list.appendChild(frag);
  list.scrollTop = prevScroll;

  if (bg.length > IMMEDIATE_BG) {
    const rest = bg.slice(IMMEDIATE_BG);
    bgDeferredRaf = requestAnimationFrame(() => {
      if (state.tab !== "processes") return;
      const tailFrag = document.createDocumentFragment();
      for (const p of rest) tailFrag.appendChild(createProcRow(p));
      list.appendChild(tailFrag);
      void bgDeferredRaf;
    });
  }
}

/* ---------- Render Performance ---------- */
function renderPerformance() {
  const snap = state.snapshot;
  if (!snap) return;

  const usedGb = (snap.used_memory || 0) / 1073741824;
  const totalGb = (snap.total_memory || 0) / 1073741824;
  const memPct = totalGb ? (usedGb / totalGb) * 100 : 0;
  const diskPct = snap.disk_summaries?.[0]?.active_percent ?? 0;
  const diskMbs = ((snap.disk_read_bps || 0) + (snap.disk_write_bps || 0)) / 1048576;
  const netMbps = ((snap.total_net_bps || 0) * 8) / 1_000_000;

  const items = [
    { id: "cpu", title: "CPU", sub: `${Math.round(snap.cpu_usage)}% · ${snap.cpu_freq_ghz.toFixed(2)} GHz`, hist: snap.cpu_history, color: "#4da3ff" },
    { id: "mem", title: "Memória", sub: `${usedGb.toFixed(1)}/${totalGb.toFixed(1)} GB (${Math.round(memPct)}%)`, hist: snap.mem_history, color: "#b86bff" },
    { id: "disk", title: "Disco", sub: `${Math.round(diskPct)}% · ${fmtDisk(diskMbs)}`, hist: snap.disk_summaries?.[0]?.history || [], color: "#38e2c4" },
    { id: "net", title: "Rede", sub: `${fmtNet(netMbps)}`, hist: snap.net_summaries?.[0]?.history || [], color: "#ff9c42" },
  ];
  if (snap.gpus && snap.gpus.length > 0) {
    items.push({
      id: "gpu",
      title: "GPU 0",
      sub: `${Math.round(snap.gpu_usage)}% · ${snap.gpus[0].name}`,
      hist: snap.gpu_history,
      color: "#52e5ff",
    });
  }

  const sidebar = document.getElementById("perf-sidebar");
  sidebar.innerHTML = items
    .map(
      (it) => `
      <div class="perf-item${state.perfSelected === it.id ? " active" : ""}" data-perf="${it.id}">
        <div class="perf-item-title">${it.title}</div>
        <div class="perf-item-sub">${it.sub}</div>
      </div>`
    )
    .join("");
  sidebar.querySelectorAll(".perf-item").forEach((el) => {
    el.addEventListener("click", () => {
      state.perfSelected = el.dataset.perf;
      renderPerformance();
    });
  });

  const active = items.find((i) => i.id === state.perfSelected) || items[0];
  let metrics = [];
  if (active.id === "cpu") {
    metrics = [
      ["Utilização", `${Math.round(snap.cpu_usage || 0)}%`],
      ["Velocidade", `${(snap.cpu_freq_ghz || 0).toFixed(2)} GHz`],
      ["Núcleos / Lógicos", `${snap.physical_cores} / ${snap.logical_cores}`],
      ["Processos", String(snap.perf_counts.process_count)],
      ["Threads", String(snap.perf_counts.thread_count)],
      ["Tempo de atividade", fmtUptime(snap.uptime_seconds)],
    ];
  } else if (active.id === "mem") {
    const availGb = Math.max(0, totalGb - usedGb);
    metrics = [
      ["Em uso", `${usedGb.toFixed(1)} GB (${Math.round(memPct)}%)`],
      ["Disponível", `${availGb.toFixed(1)} GB`],
      ["Total instalado", `${totalGb.toFixed(1)} GB`],
      ["Processos", String(snap.perf_counts.process_count)],
      ["Identificadores", String(snap.perf_counts.handle_count)],
      ["Tempo de atividade", fmtUptime(snap.uptime_seconds)],
    ];
  } else if (active.id === "disk") {
    const d0 = snap.disk_summaries?.[0];
    const dTotalGb = d0 ? (d0.total_bytes || 0) / 1073741824 : 0;
    const dFreeGb = d0 ? (d0.available_bytes || 0) / 1073741824 : 0;
    metrics = [
      ["Tempo de atividade", `${Math.round(diskPct)}%`],
      ["Leitura", fmtDisk((snap.disk_read_bps || 0) / 1048576)],
      ["Gravação", fmtDisk((snap.disk_write_bps || 0) / 1048576)],
      ["Disco principal", d0?.name || "C:"],
      ["Tipo", d0?.kind || "Disco"],
      ["Livre / Total", `${dFreeGb.toFixed(0)} / ${dTotalGb.toFixed(0)} GB`],
    ];
  } else if (active.id === "net") {
    const n0 = snap.net_summaries?.[0];
    metrics = [
      ["Enviar", `${(n0?.send_kbps || 0).toFixed(1)} Kbps`],
      ["Receber", `${(n0?.recv_kbps || 0).toFixed(1)} Kbps`],
      ["Tráfego total", fmtNet(netMbps)],
      ["Adaptador", n0?.name || "Rede"],
      ["Endereço IPv4", n0?.ipv4 || "—"],
      ["Utilização", `${Math.round(Math.min(100, (netMbps / 100) * 100))}%`],
    ];
  } else if (active.id === "gpu") {
    const g0 = snap.gpus?.[0];
    const vramGb = g0 ? (g0.dedicated_vram_bytes || 0) / 1073741824 : 0;
    const sharedGb = g0 ? (g0.shared_mem_bytes || 0) / 1073741824 : 0;
    metrics = [
      ["Utilização 3D", `${Math.round(snap.gpu_usage || 0)}%`],
      ["VRAM Dedicada", `${vramGb.toFixed(1)} GB`],
      ["Memória Compartilhada", `${sharedGb.toFixed(1)} GB`],
      ["Memória Gráfica Total", `${(vramGb + sharedGb).toFixed(1)} GB`],
      ["Adaptador", g0?.name || "GPU 0"],
      ["Interface", "DXGI / PDH 3D"],
    ];
  }

  const detail = document.getElementById("perf-detail");
  detail.innerHTML = `
    <div class="perf-detail-head">
      <h2 style="font-size:20px">${active.title}</h2>
      <span style="color:var(--text-secondary);font-size:12.5px">${active.id === "cpu" ? snap.cpu_brand : active.sub}</span>
    </div>
    <div class="perf-chart-box"><svg id="perf-main-chart" viewBox="0 0 600 220" preserveAspectRatio="none" style="width:100%;height:100%"></svg></div>
    <div class="perf-metrics-grid">
      ${metrics.map(([k, v]) => `<div class="metric-box"><div class="metric-k">${k}</div><div class="metric-v">${v}</div></div>`).join("")}
    </div>
  `;

  const svg = document.getElementById("perf-main-chart");
  const series = active.hist || [];
  if (svg && series.length > 1) {
    const w = 600, h = 220, n = series.length;
    const pts = series.map((v, i) => `${((i / (n - 1)) * w).toFixed(1)},${(h - 6 - (Math.max(0, Math.min(100, v)) / 100) * (h - 14)).toFixed(1)}`);
    const line = `M ${pts.join(" L ")}`;
    svg.innerHTML = `
      <defs><linearGradient id="pg" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="${active.color}" stop-opacity="0.42"/><stop offset="100%" stop-color="${active.color}" stop-opacity="0.02"/></linearGradient></defs>
      <path d="${line} L ${w},${h} L 0,${h} Z" fill="url(#pg)"/>
      <path d="${line}" fill="none" stroke="${active.color}" stroke-width="2.2"/>
    `;
  }
}

/* ---------- Render Other Tabs ---------- */
function renderHistory() {
  const snap = state.snapshot;
  if (!snap) return;
  const el = document.getElementById("history-list");
  el.innerHTML = (snap.app_history_list || [])
    .slice(0, 60)
    .map(
      (p) => `
      <div class="table-row hist-cols">
        <div class="cell-name"><span>${p.name}</span></div>
        <div class="num">${(p.cpu_seconds || 0).toFixed(1)} s</div>
        <div class="num">—</div>
        <div class="num">${fmtMem((p.disk_bytes || 0) / 1048576)}</div>
      </div>`
    )
    .join("");
}

function renderStartup() {
  const snap = state.snapshot;
  if (!snap) return;
  const el = document.getElementById("startup-list");
  const list = snap.startup_items || [];
  el.innerHTML = list
    .map(
      (s, i) => `
      <div class="table-row startup-cols">
        <div class="cell-name"><span>${s.name}</span></div>
        <div style="color:var(--text-secondary)">${s.is_system ? "HKLM" : "HKCU"}</div>
        <div>${s.enabled ? "Habilitado" : "Desabilitado"}</div>
        <div class="num"><button class="glass-btn btn-xs" data-startup-idx="${i}">${s.enabled ? "Desabilitar" : "Habilitar"}</button></div>
      </div>`
    )
    .join("");
  el.querySelectorAll("[data-startup-idx]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const s = list[Number(btn.dataset.startupIdx)];
      invoke("set_startup_enabled_cmd", { name: s.name, isSystem: s.is_system ?? false, enabled: !s.enabled })
        .then(() => showToast(`${s.name} atualizado`))
        .catch((err) => showToast(String(err)));
    });
  });
}

function renderUsers() {
  const snap = state.snapshot;
  if (!snap) return;
  const el = document.getElementById("users-list");
  el.innerHTML = (snap.user_summaries || [])
    .map(
      (u) => `
      <div class="table-row users-cols">
        <div class="cell-name"><span>${u.user}</span></div>
        <div class="num">${u.process_count}</div>
        <div class="num">${fmtCpu(u.cpu_percent)}</div>
        <div class="num">${fmtMem((u.memory_bytes || 0) / 1048576)}</div>
      </div>`
    )
    .join("");
}

function renderDetails() {
  const snap = state.snapshot;
  if (!snap) return;
  const q = state.search.trim().toLowerCase();
  const list = (snap.processes || []).filter((p) => !q || p.name.toLowerCase().includes(q) || String(p.pid).includes(q));
  document.getElementById("details-list").innerHTML = list
    .slice(0, 220)
    .map(
      (p) => `
      <div class="table-row details-cols">
        <div class="cell-name"><span>${p.name}</span></div>
        <div class="num">${p.pid}</div>
        <div style="color:var(--text-secondary)">${p.status || "Em execução"}</div>
        <div class="num">${fmtCpu(p.cpu_percent)}</div>
        <div class="num">${fmtMem((p.memory_bytes || 0) / 1048576)}</div>
        <div class="num">${fmtCpu(p.gpu_percent || 0)}</div>
      </div>`
    )
    .join("");
}

function formatServiceStatus(status) {
  if (status === "Running") return { label: "Em execução", cls: "svc-running" };
  if (status === "Stopped") return { label: "Parado", cls: "svc-stopped" };
  if (status === "Paused") return { label: "Pausado", cls: "svc-other" };
  if (status === "Pending") return { label: "Pendente", cls: "svc-other" };
  return { label: String(status || "—"), cls: "svc-stopped" };
}

function renderServices() {
  const snap = state.snapshot;
  if (!snap) return;
  const q = state.search.trim().toLowerCase();
  const list = (snap.services || []).filter(
    (s) => !q || s.name.toLowerCase().includes(q) || s.display_name.toLowerCase().includes(q)
  );
  const el = document.getElementById("services-list");
  el.innerHTML = list
    .slice(0, 180)
    .map((s) => {
      const st = formatServiceStatus(s.status);
      return `
      <div class="table-row services-cols">
        <div class="cell-name" title="${s.name}"><span>${s.name}</span></div>
        <div class="num">${s.pid || "—"}</div>
        <div class="cell-name" title="${s.display_name}"><span style="color:var(--text-secondary)">${s.display_name}</span></div>
        <div><span class="svc-status ${st.cls}">${st.label}</span></div>
        <div class="num" style="display:flex;justify-content:flex-end;gap:4px">
          <button class="glass-btn btn-xs" data-svc-act="start" data-svc="${s.name}">Iniciar</button>
          <button class="glass-btn btn-xs" data-svc-act="stop" data-svc="${s.name}">Parar</button>
        </div>
      </div>`;
    })
    .join("");
  el.querySelectorAll("[data-svc-act]").forEach((btn) => {
    btn.addEventListener("click", () => {
      invoke("control_service_cmd", { name: btn.dataset.svc, action: btn.dataset.svcAct })
        .then(() => showToast(`Serviço ${btn.dataset.svc}: comando enviado`))
        .catch((err) => showToast(String(err)));
    });
  });
}

function renderCurrentTab() {
  if (state.tab === "processes") renderProcesses();
  else if (state.tab === "performance") renderPerformance();
  else if (state.tab === "app-history") renderHistory();
  else if (state.tab === "startup") renderStartup();
  else if (state.tab === "users") renderUsers();
  else if (state.tab === "details") renderDetails();
  else if (state.tab === "services") renderServices();
}

/* ---------- Context Menu ---------- */
function closeContextMenu() {
  document.getElementById("context-menu").classList.add("hidden");
}

function openProcessContextMenu(x, y, proc) {
  const menu = document.getElementById("context-menu");
  const isExplorer = proc.name.toLowerCase() === "explorer.exe";
  menu.innerHTML = `
    <button class="ctx-item" data-act="kill">Finalizar tarefa</button>
    <button class="ctx-item" data-act="kill-tree">Finalizar árvore de processos</button>
    ${isExplorer ? `<button class="ctx-item" data-act="restart-explorer">Reiniciar Windows Explorer</button>` : ""}
    <div class="ctx-sep"></div>
    <button class="ctx-item" data-act="prio-high">Prioridade: Alta</button>
    <button class="ctx-item" data-act="prio-normal">Prioridade: Normal</button>
    <button class="ctx-item" data-act="prio-low">Prioridade: Baixa</button>
    <button class="ctx-item" data-act="affinity">Definir afinidade...</button>
    <div class="ctx-sep"></div>
    ${proc.exe_path ? `<button class="ctx-item" data-act="open-loc">Abrir local do arquivo</button>` : ""}
    ${proc.exe_path ? `<button class="ctx-item" data-act="props">Propriedades</button>` : ""}
  `;
  menu.style.left = `${Math.min(x, window.innerWidth - 225)}px`;
  menu.style.top = `${Math.min(y, window.innerHeight - 280)}px`;
  menu.classList.remove("hidden");

  menu.querySelectorAll(".ctx-item").forEach((btn) => {
    btn.addEventListener("click", () => {
      const act = btn.dataset.act;
      closeContextMenu();
      if (act === "kill") invoke("kill_process", { pid: proc.pid }).then(() => showToast(`Processo ${proc.name} finalizado`)).catch((e) => showToast(String(e)));
      if (act === "kill-tree") invoke("kill_process_tree", { pid: proc.pid }).then(() => showToast(`Árvore de ${proc.name} finalizada`)).catch((e) => showToast(String(e)));
      if (act === "restart-explorer") invoke("restart_explorer_cmd").then(() => showToast("Windows Explorer reiniciado")).catch((e) => showToast(String(e)));
      if (act === "prio-high") invoke("set_priority", { pid: proc.pid, priority: "high" }).then(() => showToast("Prioridade Alta aplicada")).catch((e) => showToast(String(e)));
      if (act === "prio-normal") invoke("set_priority", { pid: proc.pid, priority: "normal" }).then(() => showToast("Prioridade Normal aplicada")).catch((e) => showToast(String(e)));
      if (act === "prio-low") invoke("set_priority", { pid: proc.pid, priority: "below_normal" }).then(() => showToast("Prioridade Baixa aplicada")).catch((e) => showToast(String(e)));
      if (act === "open-loc") invoke("open_file_location_cmd", { path: proc.exe_path }).catch((e) => showToast(String(e)));
      if (act === "props") invoke("show_file_properties_cmd", { path: proc.exe_path }).catch((e) => showToast(String(e)));
      if (act === "affinity") openAffinityModal(proc);
    });
  });
}

async function openAffinityModal(proc) {
  const modal = document.getElementById("affinity-modal");
  const grid = document.getElementById("affinity-grid");
  document.getElementById("affinity-subtitle").textContent = `${proc.name} (PID ${proc.pid})`;
  let mask = 1;
  let sysMask = (1 << (state.snapshot?.cpu_cores || 4)) - 1;
  try {
    const res = await invoke("get_affinity", { pid: proc.pid });
    mask = res[0];
    sysMask = res[1];
  } catch (_) {}
  const cores = Math.max(1, state.snapshot?.cpu_cores || 4);
  grid.innerHTML = Array.from({ length: cores }, (_, i) => {
    const checked = (mask & (1 << i)) !== 0 ? "checked" : "";
    const disabled = (sysMask & (1 << i)) === 0 ? "disabled" : "";
    return `<label class="checkbox-row"><input type="checkbox" data-core="${i}" ${checked} ${disabled}/><span>CPU ${i}</span></label>`;
  }).join("");
  modal.dataset.pid = String(proc.pid);
  modal.classList.remove("hidden");
}

/* ---------- LIQUID GLASS LAB (/liquid-glass-preview) ---------- */
let labGlass = null;
let labConfig = { ...DEFAULT_GLASS_CONFIG };
const labSpring = new Spring2D(165, 86, 280, 24);
let labInitialized = false;

function syncLabLensPosition(x, y) {
  const lens = document.getElementById("lab-lens");
  const target = document.getElementById("lab-refract-target");
  if (!lens || !target) return;
  lens.style.transform = `translate3d(${x.toFixed(1)}px, ${y.toFixed(1)}px, 0)`;
  // Counter-translate the refracted DOM clone so it aligns 1:1 with the stage underneath
  target.style.transform = `translate3d(${(-x).toFixed(1)}px, ${(-y).toFixed(1)}px, 0)`;
}

function updateLabOptics() {
  if (!labGlass) return;
  const map = labGlass.update(labConfig);
  const lens = document.getElementById("lab-lens");
  const target = document.getElementById("lab-refract-target");
  labGlass.applyLensStyle(lens, target);

  // Draw live displacement map into preview canvas
  const preview = document.getElementById("lab-map-canvas");
  if (preview && map?.canvas) {
    const ctx = preview.getContext("2d");
    ctx.clearRect(0, 0, preview.width, preview.height);
    ctx.drawImage(map.canvas, 0, 0, preview.width, preview.height);
  }
  const dims = document.getElementById("lab-map-dims");
  if (dims) dims.textContent = `${map.width}×${map.height} px · ${map.cached ? "cache hit" : "regenerado"}`;

  const stats = getDisplacementStats();
  const tel = document.getElementById("lab-telemetry");
  if (tel) tel.textContent = `Cache hits: ${stats.cacheHits} · Regens: ${stats.regenerations}`;
}

function initOrSyncLab() {
  const stage = document.getElementById("lab-stage");
  const original = document.getElementById("lab-scene-original");
  const target = document.getElementById("lab-refract-target");
  if (!stage || !original || !target) return;

  // Clone the real DOM scene into the refraction target
  target.innerHTML = original.innerHTML;
  target.style.width = `${stage.clientWidth || 540}px`;
  target.style.height = `${stage.clientHeight || 300}px`;

  if (labInitialized) {
    updateLabOptics();
    return;
  }
  labInitialized = true;
  labGlass = new LiquidGlass("preview-lens", labConfig);

  // Build all 14 property controls
  const controlsEl = document.getElementById("lab-controls");
  const propLabels = [
    ["width", "Width"],
    ["height", "Height"],
    ["borderRadius", "BorderRadius"],
    ["refractionScale", "RefractionScale"],
    ["depth", "Depth"],
    ["curvature", "Curvature"],
    ["splay", "Splay"],
    ["chromaticAberration", "ChromaticAberration"],
    ["blur", "Blur"],
    ["glow", "Glow"],
    ["edgeHighlight", "EdgeHighlight"],
    ["specularAngle", "SpecularAngle"],
    ["opacity", "Opacity"],
  ];

  controlsEl.innerHTML =
    propLabels
      .map(([key, label]) => {
        const b = GLASS_BOUNDS[key];
        return `
        <div class="ctrl-row">
          <div class="ctrl-head"><span>${label}</span><span id="val-${key}">${labConfig[key]}${b.unit}</span></div>
          <input type="range" id="ctrl-${key}" min="${b.min}" max="${b.max}" step="${b.step}" value="${labConfig[key]}" />
        </div>`;
      })
      .join("") +
    `
      <div class="ctrl-row">
        <div class="ctrl-head"><span>Tint</span><span id="val-tint">${labConfig.tint}</span></div>
        <input type="color" id="ctrl-tint" value="${labConfig.tint}" />
      </div>
    `;

  for (const [key] of propLabels) {
    const input = document.getElementById(`ctrl-${key}`);
    const out = document.getElementById(`val-${key}`);
    const unit = GLASS_BOUNDS[key].unit;
    input.addEventListener("input", () => {
      labConfig[key] = Number(input.value);
      out.textContent = `${labConfig[key]}${unit}`;
      updateLabOptics();
    });
  }
  const tintInput = document.getElementById("ctrl-tint");
  tintInput.addEventListener("input", () => {
    labConfig.tint = tintInput.value;
    document.getElementById("val-tint").textContent = labConfig.tint;
    updateLabOptics();
  });

  // Draggable lens with spring physics (reuses displacement map without regenerating!)
  const lens = document.getElementById("lab-lens");
  let dragging = false;
  let offX = 0;
  let offY = 0;

  lens.addEventListener("pointerdown", (e) => {
    dragging = true;
    lens.setPointerCapture(e.pointerId);
    const rect = stage.getBoundingClientRect();
    offX = e.clientX - rect.left - labSpring.x;
    offY = e.clientY - rect.top - labSpring.y;
  });

  lens.addEventListener("pointermove", (e) => {
    if (!dragging) return;
    const rect = stage.getBoundingClientRect();
    const nx = Math.max(0, Math.min(rect.width - labConfig.width, e.clientX - rect.left - offX));
    const ny = Math.max(0, Math.min(rect.height - labConfig.height, e.clientY - rect.top - offY));
    labSpring.setTarget(nx, ny, (x, y) => syncLabLensPosition(x, y));
  });

  lens.addEventListener("pointerup", () => {
    dragging = false;
  });

  syncLabLensPosition(labSpring.x, labSpring.y);
  updateLabOptics();
}

/* ---------- Wire Global Events & Init ---------- */
function wireUI() {
  document.querySelectorAll(".nav-item").forEach((btn) => {
    btn.addEventListener("click", () => switchTab(btn.dataset.tab));
  });

  // Initial spring pill position
  const firstActive = document.querySelector(".nav-item.active");
  if (firstActive) {
    navSpring.snap(0, firstActive.offsetTop);
    const pill = document.getElementById("nav-spring-pill");
    if (pill) pill.style.transform = `translate3d(0, ${firstActive.offsetTop}px, 0)`;
  }

  // Window controls
  document.getElementById("btn-minimize").addEventListener("click", () => tauriWindow?.getCurrentWindow().minimize());
  document.getElementById("btn-maximize").addEventListener("click", () => tauriWindow?.getCurrentWindow().toggleMaximize());
  document.getElementById("btn-close").addEventListener("click", () => {
    invoke("request_close_main").catch(() => tauriWindow?.getCurrentWindow().close());
  });

  // Search
  const searchInput = document.getElementById("global-search");
  const clearBtn = document.getElementById("search-clear");
  searchInput.addEventListener("input", () => {
    state.search = searchInput.value;
    clearBtn.classList.toggle("hidden", !state.search);
    renderCurrentTab();
  });
  clearBtn.addEventListener("click", () => {
    searchInput.value = "";
    state.search = "";
    clearBtn.classList.add("hidden");
    renderCurrentTab();
  });

  // Sort headers
  document.querySelectorAll(".th-btn[data-sort]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const col = btn.dataset.sort;
      if (state.sortBy === col) state.sortDesc = !state.sortDesc;
      else {
        state.sortBy = col;
        state.sortDesc = col !== "name";
      }
      renderProcesses();
    });
  });

  // Compact toggle
  document.getElementById("btn-toggle-compact").addEventListener("click", () => {
    state.compact = !state.compact;
    document.getElementById("compact-label").textContent = state.compact ? "Mais detalhes" : "Menos detalhes";
    renderProcesses();
  });

  // End Task button
  document.getElementById("btn-end-task").addEventListener("click", () => {
    if (!state.selectedPid) return;
    invoke("kill_process", { pid: state.selectedPid })
      .then(() => showToast(`Processo ${state.selectedName} finalizado`))
      .catch((e) => showToast(String(e)));
  });

  // Run New Task modal
  const runModal = document.getElementById("run-modal");
  document.getElementById("btn-run-task").addEventListener("click", () => {
    runModal.classList.remove("hidden");
    document.getElementById("run-input").focus();
  });
  document.getElementById("run-cancel").addEventListener("click", () => runModal.classList.add("hidden"));
  document.getElementById("run-ok").addEventListener("click", () => {
    const cmd = document.getElementById("run-input").value.trim();
    const asAdmin = document.getElementById("run-admin").checked;
    if (!cmd) return;
    invoke("run_new_task_cmd", { commandLine: cmd, asAdmin })
      .then(() => {
        runModal.classList.add("hidden");
        showToast(`Executando: ${cmd}`);
      })
      .catch((e) => showToast(String(e)));
  });

  // Affinity modal
  const affModal = document.getElementById("affinity-modal");
  document.getElementById("affinity-cancel").addEventListener("click", () => affModal.classList.add("hidden"));
  document.getElementById("affinity-ok").addEventListener("click", () => {
    const pid = Number(affModal.dataset.pid);
    let mask = 0;
    affModal.querySelectorAll("input[data-core]:checked").forEach((cb) => {
      mask |= 1 << Number(cb.dataset.core);
    });
    if (mask === 0) return showToast("Selecione pelo menos um núcleo.");
    invoke("set_affinity", { pid, mask })
      .then(() => {
        affModal.classList.add("hidden");
        showToast("Afinidade aplicada");
      })
      .catch((e) => showToast(String(e)));
  });

  // Other buttons
  document.getElementById("btn-resmon").addEventListener("click", () => invoke("launch_resource_monitor_cmd").catch((e) => showToast(String(e))));
  document.getElementById("btn-refresh-services").addEventListener("click", () => invoke("refresh_now").catch(() => {}));
  document.getElementById("btn-refresh-startup").addEventListener("click", () => invoke("refresh_now").catch(() => {}));

  // Settings
  document.getElementById("opt-always-on-top").addEventListener("change", (e) => {
    tauriWindow?.getCurrentWindow().setAlwaysOnTop(e.target.checked);
  });
  document.getElementById("opt-speed").addEventListener("change", (e) => {
    invoke("set_refresh_speed", { speed: e.target.value }).catch((err) => showToast(String(err)));
  });

  const trayToggle = document.getElementById("opt-tray");
  if (trayToggle) {
    trayToggle.addEventListener("change", () => {
      invoke("set_tray_enabled_cmd", { enabled: trayToggle.checked })
        .then((s) => {
          applySettingsToUI(s);
          showToast(
            trayToggle.checked
              ? "Modo bandeja ativado (abertura instantânea ao fechar)"
              : "Modo bandeja desativado (o botão fechar encerrará o app)"
          );
        })
        .catch((err) => showToast(String(err)));
    });
  }

  const cseToggle = document.getElementById("opt-ctrl-shift-esc");
  if (cseToggle) {
    invoke("get_ctrl_shift_esc_cmd")
      .then((enabled) => {
        cseToggle.checked = Boolean(enabled);
        cseToggle.dispatchEvent(new Event("lg-sync"));
      })
      .catch(() => {});
    cseToggle.addEventListener("change", () => {
      const target = cseToggle.checked;
      invoke("set_ctrl_shift_esc_cmd", { enabled: target })
        .then(() => {
          showToast(
            target
              ? "Atalho Ctrl+Shift+Esc redirecionado para LarpManager"
              : "Atalho Ctrl+Shift+Esc restaurado para o Gerenciador original"
          );
        })
        .catch((err) => {
          cseToggle.checked = !target;
          cseToggle.dispatchEvent(new Event("lg-sync"));
          showToast(String(err));
        });
    });
  }

  // Click any KPI card in Processos to open an isolated floating Liquid Glass monitor window
  document.querySelectorAll("[data-open-metric]").forEach((card) => {
    card.addEventListener("click", () => {
      const metric = card.dataset.openMetric;
      invoke("open_metric_window", { metric }).catch((e) => showToast(String(e)));
    });
  });

  // Block default WebView2 browser context menu everywhere except text inputs
  document.addEventListener("contextmenu", (e) => {
    if (!e.target.closest("input, textarea")) {
      e.preventDefault();
    }
  });

  document.addEventListener("click", (e) => {
    if (!e.target.closest("#context-menu")) closeContextMenu();
  });

  // Build True Optical Apple/Aave Liquid Glass Toggle Switches (1:1 Video Reference)
  document.querySelectorAll("input.glass-switch").forEach((input) => {
    if (input.dataset.lgEnhanced) return;
    input.dataset.lgEnhanced = "1";
    input.classList.add("glass-switch-native-hidden");

    const wrap = document.createElement("div");
    wrap.className = "lg-switch";
    wrap.innerHTML = `
      <div class="lg-switch-track"></div>
      <div class="lg-switch-thumb">
        <div class="lg-switch-solid"></div>
        <div class="lg-switch-dome">
          <div class="lg-switch-lens-clip">
            <div class="lg-switch-refract-wrap">
              <div class="lg-switch-refract-scene">
                <div class="lg-switch-refract-track"></div>
              </div>
            </div>
          </div>
          <div class="lg-switch-meniscus"></div>
        </div>
      </div>
    `;
    input.parentNode.insertBefore(wrap, input);
    wrap.appendChild(input);

    const maxTravel = 18; // 52px track - 28px rest thumb - 6px (3px left + 3px right)

    const setPosition = (tx, visualOn) => {
      wrap.classList.toggle("is-on", visualOn);
      wrap.style.setProperty("--tx", `${tx.toFixed(1)}px`);
      // Counter-translate refracted track inside the dome (dome is at left = 3 - 6 + tx = tx - 3)
      wrap.style.setProperty("--refract-x", `${(3 - tx).toFixed(1)}px`);
    };

    const syncFromInput = () => {
      const on = Boolean(input.checked);
      setPosition(on ? maxTravel : 0, on);
    };
    syncFromInput();
    input.addEventListener("lg-sync", syncFromInput);

    let pointerActive = false;
    let moved = false;
    let startX = 0;
    let baseTx = 0;
    let currentTx = 0;

    wrap.addEventListener("pointerdown", (e) => {
      e.preventDefault();
      pointerActive = true;
      moved = false;
      startX = e.clientX;
      baseTx = input.checked ? maxTravel : 0;
      currentTx = baseTx;
      wrap.setPointerCapture(e.pointerId);
      wrap.classList.add("is-active");
      setPosition(currentTx, input.checked);
    });

    wrap.addEventListener("pointermove", (e) => {
      if (!pointerActive) return;
      const dx = e.clientX - startX;
      if (Math.abs(dx) > 2) {
        moved = true;
        wrap.classList.add("is-dragging");
      }
      currentTx = Math.max(-2, Math.min(maxTravel + 2, baseTx + dx));
      const visualOn = currentTx >= maxTravel * 0.5;
      setPosition(currentTx, visualOn);
    });

    const endPointer = () => {
      if (!pointerActive) return;
      pointerActive = false;
      wrap.classList.remove("is-active", "is-dragging");
      const nextChecked = moved ? currentTx >= maxTravel * 0.5 : !input.checked;
      const changed = input.checked !== nextChecked;
      input.checked = nextChecked;
      syncFromInput();
      if (changed) {
        input.dispatchEvent(new Event("change", { bubbles: true }));
      }
    };

    wrap.addEventListener("pointerup", endPointer);
    wrap.addEventListener("pointercancel", endPointer);
  });

  // Lightweight GPU-friendly press-and-hold feedback (zero per-pixel reflow lag)
  document.addEventListener("pointerdown", (e) => {
    const el = e.target.closest(".glass-btn, .kpi-card");
    if (el && !el.disabled) el.classList.add("is-pressed");
  });
  document.addEventListener("pointerup", () => {
    document.querySelectorAll(".is-pressed").forEach((el) => el.classList.remove("is-pressed"));
  });
  document.addEventListener("pointercancel", () => {
    document.querySelectorAll(".is-pressed").forEach((el) => el.classList.remove("is-pressed"));
  });
}

function renderMetricWidget(metric, snap) {
  if (!snap) return;
  const usedGb = (snap.used_memory || 0) / 1073741824;
  const totalGb = (snap.total_memory || 0) / 1073741824;
  const memPct = totalGb ? (usedGb / totalGb) * 100 : 0;
  const diskPct = snap.disk_summaries?.[0]?.active_percent ?? 0;
  const diskMbs = ((snap.disk_read_bps || 0) + (snap.disk_write_bps || 0)) / 1048576;
  const netMbps = ((snap.total_net_bps || 0) * 8) / 1_000_000;
  const netPct = Math.min(100, (netMbps / 100) * 100);

  let title = "CPU", val = "0%", sub = "", series = [], color = "#4da3ff";
  if (metric === "cpu") {
    title = "CPU";
    val = `${Math.round(snap.cpu_usage || 0)}%`;
    sub = `${(snap.cpu_freq_ghz || 0).toFixed(2)} GHz · ${snap.physical_cores}C/${snap.logical_cores}T`;
    series = snap.cpu_history || [];
    color = "#4da3ff";
  } else if (metric === "mem") {
    title = "Memória";
    val = `${Math.round(memPct)}%`;
    sub = `${usedGb.toFixed(1)} / ${totalGb.toFixed(1)} GB`;
    series = snap.mem_history || [];
    color = "#b86bff";
  } else if (metric === "disk") {
    title = "Disco";
    val = `${Math.round(diskPct)}%`;
    sub = `${fmtDisk(diskMbs)} · ${snap.disk_summaries?.[0]?.name || "C:"}`;
    series = snap.disk_summaries?.[0]?.history || [];
    color = "#38e2c4";
  } else if (metric === "net") {
    title = "Rede";
    val = `${Math.round(netPct)}%`;
    sub = fmtNet(netMbps);
    series = snap.net_summaries?.[0]?.history || [];
    color = "#ff9c42";
  } else if (metric === "gpu") {
    title = "GPU 0";
    val = `${Math.round(snap.gpu_usage || 0)}%`;
    sub = snap.gpus?.[0]?.name || "GPU";
    series = snap.gpu_history || [];
    color = "#52e5ff";
  }

  document.getElementById("widget-title").textContent = `LarpManager · ${title}`;
  document.getElementById("widget-val").textContent = val;
  document.getElementById("widget-val").style.color = color;
  document.getElementById("widget-sub").textContent = sub;

  const svg = document.getElementById("widget-chart");
  if (svg && series.length > 1) {
    const w = 320, h = 110, n = series.length;
    const pts = series.map((v, i) => `${((i / (n - 1)) * w).toFixed(1)},${(h - 4 - (Math.max(0, Math.min(100, v)) / 100) * (h - 10)).toFixed(1)}`);
    const line = `M ${pts.join(" L ")}`;
    svg.innerHTML = `
      <defs><linearGradient id="wg" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="${color}" stop-opacity="0.48"/><stop offset="100%" stop-color="${color}" stop-opacity="0.02"/></linearGradient></defs>
      <path d="${line} L ${w},${h} L 0,${h} Z" fill="url(#wg)"/>
      <path d="${line}" fill="none" stroke="${color}" stroke-width="2.2" stroke-linecap="round"/>
    `;
  }
}

function fmtMs(ms) {
  if (!Number.isFinite(ms) || ms <= 0) return "— ms";
  if (ms < 10) return `${ms.toFixed(1).replace(".", ",")} ms`;
  return `${Math.round(ms)} ms`;
}

function applySettingsToUI(s) {
  if (!s) return;
  const trayToggle = document.getElementById("opt-tray");
  if (trayToggle && trayToggle.checked !== Boolean(s.tray_enabled)) {
    trayToggle.checked = Boolean(s.tray_enabled);
    trayToggle.dispatchEvent(new Event("lg-sync"));
  }

  const larpVal = document.getElementById("bench-larp-val");
  const larpSub = document.getElementById("bench-larp-sub");
  const tmVal = document.getElementById("bench-taskmgr-val");
  const tmSub = document.getElementById("bench-taskmgr-sub");
  const verdict = document.getElementById("bench-verdict");
  if (!larpVal || !tmVal || !verdict) return;

  const larpMs = s.last_larp_ms || 0;
  larpVal.textContent = fmtMs(larpMs);
  const parts = [];
  if (s.last_larp_mode) parts.push(s.last_larp_mode);
  if (Number.isFinite(s.larp_tray_ms)) parts.push(`Bandeja: ${fmtMs(s.larp_tray_ms)}`);
  if (Number.isFinite(s.larp_cold_ms)) parts.push(`Frio: ${fmtMs(s.larp_cold_ms)}`);
  larpSub.textContent = parts.join(" · ") || "Abertura medida em tempo real";

  if (Number.isFinite(s.taskmgr_ms) && s.taskmgr_ms > 0) {
    tmVal.textContent = fmtMs(s.taskmgr_ms);
    tmSub.textContent = "Medido na abertura real do Taskmgr.exe";
    if (larpMs > 0 && larpMs < s.taskmgr_ms) {
      const ratio = s.taskmgr_ms / larpMs;
      verdict.textContent =
        ratio >= 2
          ? `LarpManager é ${ratio.toFixed(1).replace(".", ",")}× mais rápido que o Task Manager`
          : `LarpManager abriu ${Math.round(s.taskmgr_ms - larpMs)} ms mais rápido`;
    } else {
      verdict.textContent = "Comparativo registrado";
    }
  } else {
    tmVal.textContent = "N/A";
    tmSub.textContent = "Nunca aberto — abra o Taskmgr.exe 1× para comparar";
    verdict.textContent = larpMs > 0 ? `LarpManager abriu em ${fmtMs(larpMs)}` : "LarpManager pronto";
  }
}

async function boot() {
  const winLabel = tauriWindow?.getCurrentWindow?.().label || "";
  const widgetMetric = winLabel.startsWith("metric-") ? winLabel.slice("metric-".length) : null;

  if (widgetMetric) {
    document.getElementById("app-shell").classList.add("hidden");
    document.getElementById("widget-shell").classList.remove("hidden");
    document.getElementById("widget-close").addEventListener("click", () => tauriWindow?.getCurrentWindow().close());
    document.addEventListener("contextmenu", (e) => e.preventDefault());
    if (widgetMetric === "gpu") {
      invoke("set_polling_flags", { collectGpu: true, collectPerCore: false }).catch(() => {});
    }
    if (tauriEvent) {
      await tauriEvent.listen("monitor-snapshot", (ev) => renderMetricWidget(widgetMetric, ev.payload));
    }
    try {
      const snap = await invoke("get_snapshot");
      renderMetricWidget(widgetMetric, snap);
    } catch (_) {}
    return;
  }

  wireUI();

  // Fetch initial process list IMMEDIATELY on frame 1 (0ms delay), then notify Rust UI-ready for exact startup benchmark
  let notifiedReady = false;
  const pullSnapshot = () =>
    invoke("get_snapshot")
      .then((snap) => {
        state.snapshot = snap;
        if (!document.querySelector(".is-pressed, .lg-switch.is-active")) {
          renderCurrentTab();
        }
        if (!notifiedReady) {
          notifiedReady = true;
          requestAnimationFrame(() => {
            invoke("notify_ui_ready").then(applySettingsToUI).catch(() => {});
          });
        }
      })
      .catch(() => {});

  pullSnapshot();
  setTimeout(pullSnapshot, 160);
  invoke("get_app_settings").then(applySettingsToUI).catch(() => {});

  if (tauriEvent) {
    tauriEvent.listen("monitor-snapshot", (ev) => {
      state.snapshot = ev.payload;
      if (!document.querySelector(".is-pressed, .lg-switch.is-active")) {
        renderCurrentTab();
      }
    });
    tauriEvent.listen("monitor-toast", (ev) => showToast(String(ev.payload)));
    tauriEvent.listen("settings-updated", (ev) => applySettingsToUI(ev.payload));
    tauriEvent.listen("app-woken", () => {
      pullSnapshot().then(() => {
        requestAnimationFrame(() => {
          invoke("notify_ui_ready").then(applySettingsToUI).catch(() => {});
        });
      });
    });
  }
}

boot();
