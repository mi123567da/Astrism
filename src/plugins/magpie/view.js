import {
  escapeHtml,
  formatCompactNumber,
  formatTime,
} from "../../scripts/store.js";
import {
  formatRelativeCountdown,
  formatShortDateTime,
  isQuotaResetPending,
  isStaleTimestamp,
} from "../../scripts/ui-utils.js";
import { matchProviderGijinka, openGijinkaCardModal } from "./gijinka-card.js";
import { createMonoUsageController } from "./usage-mono.js";

function windowHideKey(provider, rawName) {
  return `${String(provider || "unknown").toLowerCase()}::${String(rawName || "").trim().toLowerCase()}`;
}

function renderWindowBar(win, nowMs = Date.now(), hideKey = "") {
  const name = win.name || win.label || "Quota";
  const pendingReset = isQuotaResetPending(win.reset_at, nowMs);
  const rem = pendingReset ? 100 : win.remaining_pct;
  const pctNum = rem !== null && rem !== undefined ? Math.max(0, Math.min(100, Number(rem))) : 0;
  const fillCls = pendingReset ? "" : pctNum <= 10 ? "is-danger" : pctNum <= 25 ? "is-warn" : "";
  const asideCls = win.aside ? "is-aside" : "";
  const pctText = rem !== null && rem !== undefined ? `${pctNum.toFixed(1)}%` : "--";
  const cd = formatRelativeCountdown(win.reset_at, nowMs);
  const resetStr = cd.short ? (cd.pending ? cd.short : `重置 ${cd.short}`) : "";
  const runsOutStr = !pendingReset && win.runs_out_at ? `预计耗尽 ${formatShortDateTime(win.runs_out_at)}` : "";

  return `
    <div class="quota-window ${asideCls}">
      <div class="quota-row-label">
        <span>
          ${escapeHtml(name)}
          ${win.display ? `<span class="quota-display-val">(${escapeHtml(win.display)})</span>` : ""}
          ${pendingReset ? `<span class="tag" style="margin-left:4px;">待重置</span>` : ""}
        </span>
        <span class="quota-row-right">
          <strong style="font-family:var(--font-mono)">${pctText}</strong>
          ${
            hideKey
              ? `<button type="button" class="magpie-win-hide" data-hide-window="${escapeHtml(hideKey)}" title="隐藏此额度窗口" aria-label="隐藏此额度窗口">×</button>`
              : ""
          }
        </span>
      </div>
      <div class="progress-track">
        <div class="progress-fill ${fillCls}" style="width:${pctNum}%"></div>
      </div>
      ${
        resetStr || runsOutStr
          ? `<div class="quota-reset"><span title="${escapeHtml(cd.full ? `重置于 ${cd.full}` : "")}">${escapeHtml(resetStr)}</span><span>${escapeHtml(runsOutStr)}</span></div>`
          : ""
      }
    </div>
  `;
}

function groupByProvider(items) {
  const groups = new Map();

  for (const item of items) {
    const key = String(item.provider || "unknown").toLowerCase();
    let grp = groups.get(key);
    if (!grp) {
      grp = {
        provider: item.provider || "unknown",
        displayName: item.display_name || item.provider || "Unknown",
        accounts: [],
        lowestPct: null,
        hasWindows: false,
      };
      groups.set(key, grp);
    }
    if (item.display_name && grp.displayName === grp.provider) {
      grp.displayName = item.display_name;
    }
    grp.accounts.push(item);

    const windows = Array.isArray(item.windows) ? item.windows : [];
    if (windows.length > 0) grp.hasWindows = true;
    if (
      item.enabled !== false &&
      !item.error &&
      item.min_remaining_pct !== null &&
      item.min_remaining_pct !== undefined
    ) {
      grp.lowestPct =
        grp.lowestPct === null
          ? item.min_remaining_pct
          : Math.min(grp.lowestPct, item.min_remaining_pct);
    }
  }

  return Array.from(groups.values()).sort((a, b) => {
    if (a.hasWindows !== b.hasWindows) return a.hasWindows ? -1 : 1;
    const al = a.lowestPct ?? 999;
    const bl = b.lowestPct ?? 999;
    return al - bl;
  });
}

function renderGroupedWindows(item, windows, nowMs) {
  const isAgy = /^(agy-cli|agy|antigravity)$/i.test(String(item.provider || ""));
  if (!isAgy) {
    return `<div class="quota-windows-list">${windows
      .map((w) => renderWindowBar(w, nowMs, windowHideKey(item.provider, w.name || w.label)))
      .join("")}</div>`;
  }
  const buckets = new Map();
  for (const w of windows) {
    const rawName = String(w.name || w.label || "");
    const parts = rawName.split(" · ");
    const family = parts.length > 1 ? parts[0] : "其他模型";
    const subLabel = parts.length > 1 ? parts.slice(1).join(" · ") : rawName;
    if (!buckets.has(family)) buckets.set(family, []);
    buckets.get(family).push({ ...w, name: subLabel, _hideKey: windowHideKey(item.provider, rawName) });
  }
  if (buckets.size <= 1) {
    return `<div class="quota-windows-list">${windows
      .map((w) => renderWindowBar(w, nowMs, windowHideKey(item.provider, w.name || w.label)))
      .join("")}</div>`;
  }
  return `
    <div class="quota-windows-list">
      ${Array.from(buckets.entries())
        .map(
          ([family, list]) => `
        <div class="ag-group-heading"><span>${escapeHtml(family)}</span></div>
        ${list.map((w) => renderWindowBar(w, nowMs, w._hideKey)).join("")}
      `
        )
        .join("")}
    </div>
  `;
}

const MAGPIE_PREFS_KEY = "astrism.magpiePrefs";
const DEFAULT_MAGPIE_PREFS = Object.freeze({
  showGijinka: false,
  showUsageStrip: true,
  defaultCollapsed: false,
  windowMode: "all",
  inactiveMode: "collapse",
  hiddenProviders: [],
  hiddenWindows: [],
  collapsedProviders: {},
});

function readMagpiePrefs() {
  try {
    const raw = JSON.parse(localStorage.getItem(MAGPIE_PREFS_KEY) || "{}");
    const windowMode = ["all", "primary", "low"].includes(raw.windowMode) ? raw.windowMode : "all";
    const inactiveMode = ["collapse", "hide", "show"].includes(raw.inactiveMode) ? raw.inactiveMode : "collapse";
    return {
      showGijinka: Boolean(raw.showGijinka),
      showUsageStrip: raw.showUsageStrip !== false,
      defaultCollapsed: Boolean(raw.defaultCollapsed),
      windowMode,
      inactiveMode,
      hiddenProviders: Array.isArray(raw.hiddenProviders) ? raw.hiddenProviders.map((x) => String(x).toLowerCase()) : [],
      hiddenWindows: Array.isArray(raw.hiddenWindows) ? raw.hiddenWindows.map((x) => String(x).toLowerCase()) : [],
      collapsedProviders:
        raw.collapsedProviders && typeof raw.collapsedProviders === "object" && !Array.isArray(raw.collapsedProviders)
          ? { ...raw.collapsedProviders }
          : {},
    };
  } catch {
    return { ...DEFAULT_MAGPIE_PREFS, hiddenProviders: [], hiddenWindows: [], collapsedProviders: {} };
  }
}

function writeMagpiePrefs(prefs) {
  try {
    localStorage.setItem(MAGPIE_PREFS_KEY, JSON.stringify(prefs));
  } catch {}
}

function filterAccountWindows(item, windows, prefs, nowMs) {
  const hiddenSet = new Set(prefs.hiddenWindows || []);
  let list = hiddenSet.size
    ? windows.filter((w) => !hiddenSet.has(windowHideKey(item.provider, w.name || w.label)))
    : windows;
  if (prefs.windowMode === "primary") {
    const primary = list.filter((w) =>
      /(5h|5\s*小时|7d|7\s*天|weekly|week|周|daily|day|日)/i.test(String(w.name || w.label || ""))
    );
    list = primary.length ? primary : list.slice(0, 2);
  } else if (prefs.windowMode === "low") {
    list = list.filter((w) => {
      if (isQuotaResetPending(w.reset_at, nowMs)) return false;
      const rem = w.remaining_pct;
      return rem !== null && rem !== undefined && Number(rem) <= 25;
    });
  }
  return list;
}

function renderAccountBlock(item, nowMs = Date.now(), prefs = DEFAULT_MAGPIE_PREFS) {
  const isDisabled = item.enabled === false;
  const isStale = item.is_snapshot || isStaleTimestamp(item.read_at, nowMs);
  const isKey = item.kind === "key";
  const hasError = Boolean(item.error);
  const rawWindows =
    Array.isArray(item.windows) && item.windows.length
      ? item.windows
      : [item.window_5h, item.window_weekly].filter(Boolean);
  const windows = filterAccountWindows(item, rawWindows, prefs, nowMs);

  let bodyHtml = "";
  if (hasError) {
    bodyHtml = `<div class="quota-error-box">${escapeHtml(item.error)}</div>`;
  } else if (windows.length) {
    bodyHtml = renderGroupedWindows(item, windows, nowMs);
  } else if (rawWindows.length && (prefs.hiddenWindows || []).length > 0 && prefs.windowMode !== "low") {
    bodyHtml = `<div class="account-note">额度窗口已隐藏（可在「显示选项」中恢复）</div>`;
  } else if (rawWindows.length && prefs.windowMode === "low") {
    bodyHtml = `<div class="account-note">当前无 ≤25% 的低额度窗口</div>`;
  } else if (isKey) {
    bodyHtml = `<div class="account-note">API Key 模式（按量计费 / 无周期额度窗口）</div>`;
  } else {
    bodyHtml = `<div class="account-note">${isDisabled ? "该账号已停用，未拉取额度窗口" : "暂无额度窗口快照"}</div>`;
  }

  return `
    <div class="account-block ${isDisabled ? "is-disabled" : ""} ${isStale ? "is-stale" : ""}">
      <div class="account-row-head">
        <div class="account-name-wrap">
          <span class="account-label">${escapeHtml(item.account)}</span>
          ${item.plan ? `<span class="tag tag-plan">${escapeHtml(item.plan)}</span>` : ""}
          ${isKey ? `<span class="tag tag-key">API Key</span>` : ""}
          ${item.is_snapshot ? `<span class="tag tag-snapshot">历史快照</span>` : isStale ? `<span class="tag">较旧读数</span>` : ""}
          ${isDisabled ? `<span class="tag tag-disabled">已停用</span>` : ""}
        </div>
        <span class="tag">${escapeHtml(item.status)}</span>
      </div>
      ${bodyHtml}
    </div>
  `;
}

export const createState = ()=>({
    online: false,
    error: "",
    items: [],
    models: [],
    modelsFetchedAtMs: 0,
    lowestRemainingPct: null,
    usage: null,
    history: [],
    fetchedAtMs: 0,
    showDisabled: false,
  });

export function initMagpieView(ctx,state,loadModels) {
  const container=ctx.root;
  const urlDefault=ctx.manifest.fields.find(f=>f.key==="url").default;
  let prefs = readMagpiePrefs();

  container.innerHTML = `
    <div class="view-header">
      <div class="view-title-group">
        <span class="view-title">Magpie 订阅额度监控</span>
        <span class="status-badge" id="magpie-status-badge"><span class="status-dot"></span>等待连接</span>
        <span style="font-size:11px;color:var(--ink-muted);" id="magpie-updated-at"></span>
      </div>
      <div style="display:flex;gap:8px;align-items:center;flex-wrap:wrap;">
        <div class="tab-group" id="magpie-view-tabs">
          <button class="tab-btn is-active" data-mtab="quotas">额度监控</button>
          <button class="tab-btn" data-mtab="requests">请求与用量明细</button>
        </div>
        <button class="btn btn-sm" id="magpie-display-toggle-btn">显示选项</button>
        <button class="btn btn-sm" id="magpie-cfg-toggle-btn">连接设置</button>
        <button class="btn btn-sm" id="magpie-history-btn">查看消耗历史</button>
        <button class="btn btn-sm btn-primary" id="magpie-refresh-btn">立即刷新</button>
      </div>
    </div>

    <div class="magpie-prefs-bar is-hidden" id="magpie-prefs-bar">
      <div class="magpie-prefs-grid">
        <div class="magpie-pref-item">
          <span class="magpie-pref-label">人物娘立绘</span>
          <div class="theme-segmented" data-mpref="showGijinka">
            <button type="button" class="theme-seg-btn" data-mpref-val="false">关闭</button>
            <button type="button" class="theme-seg-btn" data-mpref-val="true">开启</button>
          </div>
        </div>
        <div class="magpie-pref-item">
          <span class="magpie-pref-label">顶部用量总览</span>
          <div class="theme-segmented" data-mpref="showUsageStrip">
            <button type="button" class="theme-seg-btn" data-mpref-val="true">显示</button>
            <button type="button" class="theme-seg-btn" data-mpref-val="false">隐藏</button>
          </div>
        </div>
        <div class="magpie-pref-item">
          <span class="magpie-pref-label">卡片默认状态</span>
          <div class="theme-segmented" data-mpref="defaultCollapsed">
            <button type="button" class="theme-seg-btn" data-mpref-val="false">展开</button>
            <button type="button" class="theme-seg-btn" data-mpref-val="true">折叠</button>
          </div>
        </div>
        <div class="magpie-pref-item">
          <span class="magpie-pref-label">额度窗口筛选</span>
          <div class="theme-segmented" data-mpref="windowMode">
            <button type="button" class="theme-seg-btn" data-mpref-val="all">全部</button>
            <button type="button" class="theme-seg-btn" data-mpref-val="primary">主要 5H/7D</button>
            <button type="button" class="theme-seg-btn" data-mpref-val="low">低额度 ≤25%</button>
          </div>
        </div>
        <div class="magpie-pref-item">
          <span class="magpie-pref-label">停用 / 异常账号</span>
          <div class="theme-segmented" data-mpref="inactiveMode">
            <button type="button" class="theme-seg-btn" data-mpref-val="collapse">折叠</button>
            <button type="button" class="theme-seg-btn" data-mpref-val="hide">隐藏</button>
            <button type="button" class="theme-seg-btn" data-mpref-val="show">展开</button>
          </div>
        </div>
      </div>
      <div class="magpie-prefs-foot">
        <div class="magpie-provider-toggles" id="magpie-provider-toggles"></div>
        <div class="magpie-prefs-actions">
          <button type="button" class="btn btn-sm" id="magpie-expand-all">全部展开</button>
          <button type="button" class="btn btn-sm" id="magpie-collapse-all">全部折叠</button>
          <button type="button" class="btn btn-sm" id="magpie-reset-prefs">恢复默认</button>
        </div>
      </div>
      <div class="magpie-hidden-windows is-hidden" id="magpie-hidden-windows"></div>
    </div>

    <form class="inline-config-bar is-hidden" id="magpie-inline-cfg">
      <div class="inline-field">
        <label for="magpie-inline-url">Magpie 服务地址 (Base URL)</label>
        <input class="input input-mono" id="magpie-inline-url" type="url" placeholder="http://127.0.0.1:3425" />
      </div>
      <div class="inline-field">
        <label for="magpie-inline-token">API Token</label>
        <input class="input input-mono" id="magpie-inline-token" type="password" placeholder="默认 magpie" />
      </div>
      <div class="inline-config-actions">
        <button class="btn btn-sm btn-primary" type="submit" id="magpie-inline-save">保存并刷新</button>
        <button class="btn btn-sm" type="button" id="magpie-inline-close">收起</button>
      </div>
    </form>

    <div class="offline-banner is-hidden" id="magpie-offline-banner">
      <span id="magpie-offline-msg"></span>
      <div style="display:flex;gap:6px;">
        <button class="btn btn-sm" id="magpie-offline-cfg-btn">配置连接</button>
        <button class="btn btn-sm" id="magpie-retry-btn">重试</button>
      </div>
    </div>

    <div class="view-scroll">
      <div class="usage-strip is-hidden" id="magpie-usage-strip"></div>
      <div class="quota-grid" id="magpie-quota-grid"></div>
      <div class="card is-hidden" id="magpie-requests-card" style="display:none;">
        <div class="quota-card-head">
          <div>
            <div class="quota-provider">请求与用量仪表盘</div>
            <div class="quota-account">单色冰山图（水线上净消耗 / 水线下缓存读取）与多维交叉筛选明细</div>
          </div>
        </div>
        <div id="magpie-requests-body"></div>
      </div>

      <div class="card is-hidden" id="magpie-history-card" style="display:none;">
        <div class="quota-card-head">
          <div>
            <div class="quota-provider">最近额度采样历史</div>
            <div class="quota-account">各订阅窗口最近一次采样快照</div>
          </div>
          <button class="btn btn-sm" id="magpie-history-close">收起</button>
        </div>
        <div id="magpie-history-body"></div>
      </div>
    </div>
  `;

  const statusBadge = container.querySelector("#magpie-status-badge");
  const updatedAtEl = container.querySelector("#magpie-updated-at");
  const offlineBanner = container.querySelector("#magpie-offline-banner");
  const offlineMsg = container.querySelector("#magpie-offline-msg");
  const viewTabsEl = container.querySelector("#magpie-view-tabs");
  const usageStripEl = container.querySelector("#magpie-usage-strip");
  const quotaGridEl = container.querySelector("#magpie-quota-grid");
  const requestsCardEl = container.querySelector("#magpie-requests-card");
  const requestsBodyEl = container.querySelector("#magpie-requests-body");
  const displayToggleBtn = container.querySelector("#magpie-display-toggle-btn");
  const prefsBarEl = container.querySelector("#magpie-prefs-bar");
  const providerTogglesEl = container.querySelector("#magpie-provider-toggles");
  let activeMagpieTab = "quotas";
  let currentGroups = [];
  const monoUsage = createMonoUsageController(requestsBodyEl, {
    loadQuotaHistory: () => ctx.call("history"),
  });
  let modal;
  ctx.onDispose(()=>{monoUsage.dispose();modal?.close();});
  const historyCardEl = container.querySelector("#magpie-history-card");
  const historyBodyEl = container.querySelector("#magpie-history-body");
  const historyBtn = container.querySelector("#magpie-history-btn");
  const historyCloseBtn = container.querySelector("#magpie-history-close");
  const refreshBtn = container.querySelector("#magpie-refresh-btn");
  const retryBtn = container.querySelector("#magpie-retry-btn");
  const cfgToggleBtn = container.querySelector("#magpie-cfg-toggle-btn");
  const inlineCfgForm = container.querySelector("#magpie-inline-cfg");
  const inlineUrlInput = container.querySelector("#magpie-inline-url");
  const inlineTokenInput = container.querySelector("#magpie-inline-token");
  const inlineSaveBtn = container.querySelector("#magpie-inline-save");
  const inlineCloseBtn = container.querySelector("#magpie-inline-close");
  const offlineCfgBtn = container.querySelector("#magpie-offline-cfg-btn");

  function syncInlineInputs() {
    inlineUrlInput.value = ctx.settings.get().url || urlDefault;
    inlineTokenInput.value="";
    inlineTokenInput.placeholder=ctx.settings.get().hasToken ? "已配置，留空保留" : "未配置";
  }

  function openInlineConfig() {
    syncInlineInputs();
    inlineCfgForm.classList.remove("is-hidden");
    inlineUrlInput.focus();
  }

  cfgToggleBtn.addEventListener("click", () => {
    const hidden = inlineCfgForm.classList.toggle("is-hidden");
    if (!hidden) {
      syncInlineInputs();
      inlineUrlInput.focus();
    }
  });
  inlineCloseBtn.addEventListener("click", () => inlineCfgForm.classList.add("is-hidden"));
  offlineCfgBtn.addEventListener("click", openInlineConfig);

  inlineCfgForm.addEventListener("submit", async (e) => {
    e.preventDefault();
    inlineSaveBtn.disabled = true;
    try {
      const token=inlineTokenInput.value.trim();
      await ctx.settings.update({url:inlineUrlInput.value.trim() || urlDefault,...(token ? {token} : {})});
      inlineCfgForm.classList.add("is-hidden");
    } catch (err) {
      state.error = String(err?.message || err);
      render();
    } finally {
      inlineSaveBtn.disabled = false;
    }
  });

  syncInlineInputs();
  ctx.settings.onChange(syncInlineInputs);

  function syncPrefsBar() {
    for (const seg of prefsBarEl.querySelectorAll("[data-mpref]")) {
      const key = seg.dataset.mpref;
      const cur = String(prefs[key]);
      for (const btn of seg.querySelectorAll("[data-mpref-val]")) {
        btn.classList.toggle("is-active", btn.dataset.mprefVal === cur);
      }
    }
    const hiddenWinEl = container.querySelector("#magpie-hidden-windows");
    if (hiddenWinEl) {
      const hiddenWins = prefs.hiddenWindows || [];
      if (!hiddenWins.length) {
        hiddenWinEl.classList.add("is-hidden");
        hiddenWinEl.innerHTML = "";
      } else {
        hiddenWinEl.classList.remove("is-hidden");
        hiddenWinEl.innerHTML = `
          <span class="magpie-pref-label">已隐藏窗口</span>
          ${hiddenWins
            .map((key) => {
              const label = key.replace("::", " · ");
              return `<button type="button" class="magpie-provider-chip is-off" data-restore-window="${escapeHtml(key)}" title="点击恢复显示">↺ ${escapeHtml(label)}</button>`;
            })
            .join("")}
          <button type="button" class="btn btn-sm" id="magpie-restore-all-windows">恢复全部窗口</button>
        `;
      }
    }

    if (!currentGroups.length) {
      providerTogglesEl.innerHTML = `<span class="magpie-pref-hint">暂无供应商可筛选</span>`;
      return;
    }
    const hiddenSet = new Set(prefs.hiddenProviders);
    providerTogglesEl.innerHTML = `
      <span class="magpie-pref-label" style="margin-right:2px;">显示供应商</span>
      ${currentGroups
        .map((grp) => {
          const key = String(grp.provider || "unknown").toLowerCase();
          const visible = !hiddenSet.has(key);
          return `<button type="button" class="magpie-provider-chip ${visible ? "is-on" : "is-off"}" data-toggle-provider="${escapeHtml(key)}" title="${visible ? "点击隐藏该供应商" : "点击显示该供应商"}">${visible ? "✓ " : ""}${escapeHtml(grp.displayName)}</button>`;
        })
        .join("")}
    `;
  }

  function renderUsageStrip(usage) {
    if (!usage || !prefs.showUsageStrip) {
      usageStripEl.classList.add("is-hidden");
      usageStripEl.innerHTML = "";
      return;
    }
    usageStripEl.classList.remove("is-hidden");
    const ttft =
      usage.ttft_ms !== null && usage.ttft_ms !== undefined
        ? `${(Number(usage.ttft_ms) / 1000).toFixed(2)}s`
        : "--";
    usageStripEl.innerHTML = `
      <div class="usage-cell">
        <span class="usage-label">${escapeHtml(usage.period || "30d")} 总调用</span>
        <span class="usage-value">${formatCompactNumber(usage.calls)}</span>
        <span class="usage-sub">错误 ${usage.errors ?? 0}</span>
      </div>
      <div class="usage-cell">
        <span class="usage-label">Token 吞吐</span>
        <span class="usage-value">${formatCompactNumber(usage.input_tokens)} / ${formatCompactNumber(usage.output_tokens)}</span>
        <span class="usage-sub">缓存命中 ${formatCompactNumber(usage.cache_read_tokens)}</span>
      </div>
      <div class="usage-cell">
        <span class="usage-label">估算费用 (${escapeHtml(usage.period || "30d")})</span>
        <span class="usage-value">$${Number(usage.cost || 0).toFixed(2)}</span>
        <span class="usage-sub">USD 等效</span>
      </div>
      <div class="usage-cell">
        <span class="usage-label">平均首字 TTFT</span>
        <span class="usage-value">${ttft}</span>
        <span class="usage-sub">全上游均值</span>
      </div>
    `;
  }

  function renderGroupCards(groups, nowMs = Date.now()) {
    const hiddenSet = new Set(prefs.hiddenProviders);
    const visibleGroups = groups.filter(
      (grp) => !hiddenSet.has(String(grp.provider || "unknown").toLowerCase())
    );
    if (!visibleGroups.length) {
      return `
        <div class="empty-state">
          <div>当前所有供应商均已隐藏</div>
          <button type="button" class="btn btn-sm" data-show-all-providers style="margin-top:8px;">显示全部供应商</button>
        </div>
      `;
    }
    return visibleGroups
      .map((grp) => {
        const pKey = String(grp.provider || "unknown").toLowerCase();
        const isCollapsed = Object.hasOwn(prefs.collapsedProviders, pKey)
          ? Boolean(prefs.collapsedProviders[pKey])
          : prefs.defaultCollapsed;
        const loggedIn = grp.accounts.filter((a) => a.enabled !== false && !a.error);
        const others = grp.accounts.filter((a) => a.enabled === false || Boolean(a.error));

        let visibleAccounts = loggedIn;
        let collapsedAccounts = others;
        if (prefs.inactiveMode === "hide") {
          collapsedAccounts = [];
        } else if (prefs.inactiveMode === "show") {
          visibleAccounts = [...loggedIn, ...others];
          collapsedAccounts = [];
        } else if (visibleAccounts.length === 0 && others.length > 0) {
          visibleAccounts = [others[0]];
          collapsedAccounts = others.slice(1);
        }

        const lowWarn = grp.lowestPct !== null && grp.lowestPct <= 25;
        const allError = visibleAccounts.length > 0 && visibleAccounts.every((a) => Boolean(a.error));
        const gijinka = prefs.showGijinka ? matchProviderGijinka(grp.provider) : null;
        const cardCls = [
          allError ? "is-error-card" : lowWarn ? "is-strong" : "",
          gijinka ? "has-gijinka" : "",
          isCollapsed ? "is-collapsed" : "",
        ]
          .filter(Boolean)
          .join(" ");
        const cardStyle = gijinka
          ? `style="--provider-accent:${gijinka.color};--provider-glow:${gijinka.glow};--provider-soft:${gijinka.soft};"`
          : "";
        const minBadge =
          grp.lowestPct !== null
            ? `<span class="tag ${grp.lowestPct <= 10 ? "btn-danger" : ""}">最低 ${grp.lowestPct.toFixed(0)}%</span>`
            : "";

        const moreHtml =
          !isCollapsed && collapsedAccounts.length
            ? `
            <details class="provider-more-accounts">
              <summary class="provider-more-summary">
                <span>其余 ${collapsedAccounts.length} 个未登录/停用账号</span>
                <span class="tag">展开</span>
              </summary>
              <div class="provider-more-body">
                ${collapsedAccounts.map((a) => renderAccountBlock(a, nowMs, prefs)).join("")}
              </div>
            </details>
          `
            : "";

        const gijinkaFooter =
          !isCollapsed && gijinka
            ? `
            <button type="button" class="provider-gijinka-stage" data-open-gcard="${escapeHtml(gijinka.key)}" title="点击查看 ${escapeHtml(gijinka.title)} 3D 档案卡">
              <img class="provider-gijinka-img" src="${gijinka.img}" alt="${escapeHtml(gijinka.title)}" loading="lazy" />
              <span class="provider-gijinka-badge">3D 档案卡</span>
            </button>
          `
            : "";

        const accountsHtml = isCollapsed
          ? ""
          : visibleAccounts.length
            ? `<div class="provider-accounts">${visibleAccounts.map((a) => renderAccountBlock(a, nowMs, prefs)).join("")}</div>`
            : `<div class="account-note" style="padding:4px 0;">已隐藏停用/异常账号</div>`;

        return `
          <div class="card provider-card ${cardCls}" ${cardStyle}>
            <div class="quota-card-head">
              <div>
                <div class="quota-provider">
                  <span>${escapeHtml(grp.displayName)}</span>
                  <span class="tag">${escapeHtml(grp.provider)}</span>
                </div>
              </div>
              <div class="provider-summary">
                ${minBadge}
                <span class="tag">${grp.accounts.length} 账号</span>
                <button type="button" class="magpie-card-toggle" data-toggle-card="${escapeHtml(pKey)}" title="${isCollapsed ? "展开此卡片" : "折叠此卡片"}" aria-expanded="${isCollapsed ? "false" : "true"}">${isCollapsed ? "展开" : "折叠"}</button>
              </div>
            </div>
            ${accountsHtml}
            ${moreHtml}
            ${gijinkaFooter}
          </div>
        `;
      })
      .join("");
  }

  function render() {
    const { online, error, items, fetchedAtMs, usage } = state;
    const nowMs = Date.now();
    statusBadge.className = `status-badge ${online ? "is-online" : error ? "is-offline" : ""}`;
    statusBadge.innerHTML = `<span class="status-dot"></span>${online ? "在线" : error ? "离线" : "待机"}`;
    updatedAtEl.textContent = fetchedAtMs ? `更新于 ${formatTime(fetchedAtMs)}` : "";

    if (error) {
      offlineBanner.classList.remove("is-hidden");
      offlineMsg.textContent = `Magpie 离线: ${error}`;
    } else {
      offlineBanner.classList.add("is-hidden");
    }

    renderUsageStrip(usage);

    currentGroups = groupByProvider(items);
    syncPrefsBar();

    if (activeMagpieTab === "requests") {
      quotaGridEl.style.display = "none";
      requestsCardEl.classList.remove("is-hidden");
      requestsCardEl.style.display = "block";
      monoUsage.render(usage);
      return;
    }

    quotaGridEl.style.display = "";
    requestsCardEl.classList.add("is-hidden");
    requestsCardEl.style.display = "none";

    quotaGridEl.innerHTML = currentGroups.length
      ? renderGroupCards(currentGroups, nowMs)
      : `<div class="empty-state">暂无 Magpie 供应商数据</div>`;
  }

  async function loadHistory() {
    historyCardEl.classList.remove("is-hidden");
    historyCardEl.style.display = "block";
    historyCardEl.scrollIntoView({block:"nearest"});
    historyBodyEl.innerHTML = `<div style="color:var(--ink-muted);padding:8px 0;">正在拉取历史记录...</div>`;
    try {
      const res = await ctx.call("history");
      const rows = Array.isArray(res?.rows) ? res.rows : [];
      if (rows.length) {
        historyBodyEl.innerHTML = `
          <table class="history-table">
            <thead>
              <tr>
                <th>服务</th>
                <th>账号</th>
                <th>窗口</th>
                <th>剩余额度</th>
                <th>采样时间</th>
                <th>重置时间</th>
              </tr>
            </thead>
            <tbody>
              ${rows
                .slice(0, 24)
                .map(
                  (r) => `
                  <tr>
                    <td><span class="tag">${escapeHtml(r.provider)}</span></td>
                    <td style="font-family:var(--font-mono)">${escapeHtml(r.user)}</td>
                    <td>${escapeHtml(r.window_name)}</td>
                    <td style="font-family:var(--font-mono);font-weight:600;">${
                      r.left_pct !== null && r.left_pct !== undefined
                        ? `${Number(r.left_pct).toFixed(1)}%`
                        : "--"
                    }</td>
                    <td style="font-family:var(--font-mono)">${escapeHtml(formatShortDateTime(r.at))}</td>
                    <td style="font-family:var(--font-mono)">${escapeHtml(formatShortDateTime(r.resets_at))}</td>
                  </tr>
                `
                )
                .join("")}
            </tbody>
          </table>
        `;
        return;
      }

      const items = Array.isArray(res?.items) ? res.items : [];
      if (!items.length) {
        historyBodyEl.innerHTML = `<div class="empty-state">暂无历史记录</div>`;
        return;
      }
      const cols = Object.keys(items[0]).slice(0, 5);
      historyBodyEl.innerHTML = `
        <table class="history-table">
          <thead>
            <tr>${cols.map((c) => `<th>${escapeHtml(c)}</th>`).join("")}</tr>
          </thead>
          <tbody>
            ${items
              .slice(0, 20)
              .map(
                (r) =>
                  `<tr>${cols
                    .map((c) => `<td>${escapeHtml(typeof r[c] === "object" ? JSON.stringify(r[c]) : r[c])}</td>`)
                    .join("")}</tr>`
              )
              .join("")}
          </tbody>
        </table>
      `;
    } catch (err) {
      historyBodyEl.innerHTML = `<div style="color:var(--danger);padding:8px 0;">${escapeHtml(String(err?.message || err))}</div>`;
    }
  }

  async function refresh() {
    try {
      const [res, modelsRes] = await Promise.all([
        ctx.call("quotas"),
        loadModels().catch(() => null),
      ]);
      state.online = true;
      state.error = "";
      state.items = Array.isArray(res?.items) ? res.items : [];
      state.lowestRemainingPct =
        res?.lowest_remaining_pct !== undefined ? res.lowest_remaining_pct : null;
      state.usage = res?.usage || null;
      state.fetchedAtMs = res?.fetched_at_ms || Date.now();
      if (Array.isArray(modelsRes) && modelsRes.length) {
        state.models = modelsRes;
        state.modelsFetchedAtMs = Date.now();
      }
    } catch (err) {
      state.online = false;
      state.error = String(err?.message || err);
    }
    render();
    if (ctx.signal.aborted) return;
    const pct=state.lowestRemainingPct;
    ctx.metric("最低额度",state.online ? (pct==null ? "--" : pct.toFixed(0)+"%") : "离线",
      !state.online || pct==null ? "" : pct<=10 ? "danger" : pct<=25 ? "warn" : "");
    ctx.status(state.online ? "online" : "offline",state.online ? `${state.items.length} 个账户 · ${state.models.length} 个模型` : state.error);
    ctx.changed();
  }

  viewTabsEl.addEventListener("click", (e) => {
    const btn = e.target.closest(".tab-btn[data-mtab]");
    if (!btn) return;
    activeMagpieTab = btn.dataset.mtab;
    for (const el of viewTabsEl.querySelectorAll(".tab-btn")) {
      el.classList.toggle("is-active", el === btn);
    }
    render();
  });

  displayToggleBtn.addEventListener("click", () => {
    const hidden = prefsBarEl.classList.toggle("is-hidden");
    displayToggleBtn.classList.toggle("btn-primary", !hidden);
    if (!hidden) syncPrefsBar();
  });

  prefsBarEl.addEventListener("click", (e) => {
    const segBtn = e.target.closest("[data-mpref] [data-mpref-val]");
    if (segBtn) {
      const seg = segBtn.closest("[data-mpref]");
      const key = seg.dataset.mpref;
      const raw = segBtn.dataset.mprefVal;
      prefs[key] = raw === "true" ? true : raw === "false" ? false : raw;
      if (key === "defaultCollapsed") prefs.collapsedProviders = {};
      writeMagpiePrefs(prefs);
      render();
      return;
    }
    const provBtn = e.target.closest("[data-toggle-provider]");
    if (provBtn) {
      const key = provBtn.dataset.toggleProvider;
      const set = new Set(prefs.hiddenProviders);
      if (set.has(key)) set.delete(key);
      else set.add(key);
      prefs.hiddenProviders = Array.from(set);
      writeMagpiePrefs(prefs);
      render();
      return;
    }
    const restoreWinBtn = e.target.closest("[data-restore-window]");
    if (restoreWinBtn) {
      const key = restoreWinBtn.dataset.restoreWindow;
      prefs.hiddenWindows = (prefs.hiddenWindows || []).filter((x) => x !== key);
      writeMagpiePrefs(prefs);
      render();
      return;
    }
    if (e.target.closest("#magpie-restore-all-windows")) {
      prefs.hiddenWindows = [];
      writeMagpiePrefs(prefs);
      render();
      return;
    }
    if (e.target.closest("#magpie-expand-all")) {
      prefs.defaultCollapsed = false;
      prefs.collapsedProviders = {};
      writeMagpiePrefs(prefs);
      render();
      return;
    }
    if (e.target.closest("#magpie-collapse-all")) {
      prefs.defaultCollapsed = true;
      prefs.collapsedProviders = {};
      writeMagpiePrefs(prefs);
      render();
      return;
    }
    if (e.target.closest("#magpie-reset-prefs")) {
      prefs = { ...DEFAULT_MAGPIE_PREFS, hiddenProviders: [], hiddenWindows: [], collapsedProviders: {} };
      writeMagpiePrefs(prefs);
      render();
    }
  });

  quotaGridEl.addEventListener("click", (e) => {
    const hideWinBtn = e.target.closest("[data-hide-window]");
    if (hideWinBtn) {
      e.stopPropagation();
      const key = hideWinBtn.dataset.hideWindow;
      const set = new Set(prefs.hiddenWindows || []);
      set.add(key);
      prefs.hiddenWindows = Array.from(set);
      writeMagpiePrefs(prefs);
      render();
      return;
    }
    const showAllBtn = e.target.closest("[data-show-all-providers]");
    if (showAllBtn) {
      prefs.hiddenProviders = [];
      writeMagpiePrefs(prefs);
      render();
      return;
    }
    const toggleBtn = e.target.closest("[data-toggle-card]");
    if (toggleBtn) {
      const pKey = toggleBtn.dataset.toggleCard;
      const currentlyCollapsed = Object.hasOwn(prefs.collapsedProviders, pKey)
        ? Boolean(prefs.collapsedProviders[pKey])
        : prefs.defaultCollapsed;
      prefs.collapsedProviders[pKey] = !currentlyCollapsed;
      writeMagpiePrefs(prefs);
      render();
      return;
    }
    const stageBtn = e.target.closest("[data-open-gcard]");
    if (!stageBtn) return;
    modal?.close();
    modal=openGijinkaCardModal({
      initialKey: stageBtn.dataset.openGcard,
      groups: currentGroups,
      usage: state.usage,
      onStartChat: agent=>ctx.workspace.open("newChat",agent),
    });
  });

  syncPrefsBar();
  refreshBtn.addEventListener("click",ctx.refresh);
  retryBtn.addEventListener("click",ctx.refresh);
  historyBtn.addEventListener("click", loadHistory);
  historyCloseBtn.addEventListener("click", () => {
    historyCardEl.classList.add("is-hidden");
    historyCardEl.style.display = "none";
  });

  ctx.onNative("hub-agy-quota-updated",ctx.refresh).catch(e=>ctx.status("error",e.message));

  return { refresh };
}
