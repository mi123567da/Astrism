import { initChatDisplay } from "./chat-display.js";
import { api, isTauriEnv } from "./api.js";
import {
  DEFAULT_CONFIG,
  escapeHtml,
  savePartialConfig,
  store,
  subscribeStore,
  writeLocalConfig,
} from "./store.js";
import { applyUiPrefsToDocument, readUiPrefs, updateUiPrefs } from "./ui-prefs.js";
import { renderHighlightedMatch } from "./ui-utils.js";
import { createPluginHost } from "./plugins/host.js";
import { initHerdrView, isShellSession } from "./views/herdr.js";
import { initPluginPanel } from "./views/plugins.js";

const THEME_ORDER = ["auto", "light", "dark"];
const THEME_META = {
  auto: {
    label: "主题：跟随系统",
    svg: `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9"><rect x="3" y="4" width="18" height="12" rx="2"/><line x1="8" y1="20" x2="16" y2="20"/><line x1="12" y1="16" x2="12" y2="20"/></svg>`,
  },
  light: {
    label: "主题：明亮",
    svg: `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9"><circle cx="12" cy="12" r="4.5"/><path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41"/></svg>`,
  },
  dark: {
    label: "主题：暗夜",
    svg: `<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9"><path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z"/></svg>`,
  },
};

applyUiPrefsToDocument();

// Suppress the WebView's native context menu; right-click is handled by
// the app's own menus. Editable fields keep the native copy/paste menu.
document.addEventListener(
  "contextmenu",
  (e) => {
    if (e.target instanceof Element && e.target.closest("input, textarea, [contenteditable]")) return;
    e.preventDefault();
  },
  true
);

function initSettingsView(container, onSaved, onThemePick, onVibrancyChange) {
  container.innerHTML = `
    <div class="dsh-settings-modal" role="dialog" aria-modal="true" aria-label="设置">
      <div class="view-header dsh-settings-head">
        <div class="view-title-group">
          <span class="view-title">设置</span>
        </div>
        <div style="display:flex;gap:8px;align-items:center;">
          <span id="settings-save-tip" style="font-size:12px;color:var(--success);"></span>
          <button class="btn btn-sm" id="settings-reset-btn">恢复默认端口</button>
          <button class="btn btn-sm btn-primary" id="settings-save-btn">保存并刷新</button>
          <button type="button" class="dsh-modal-close" id="settings-close-btn" title="关闭设置 (Esc)" aria-label="关闭设置">×</button>
        </div>
      </div>

      <div class="dsh-settings-shell">
      <aside class="dsh-settings-nav" id="settings-nav" role="tablist" aria-label="设置分类">
        <button type="button" class="dsh-nav-btn is-active" data-stab="general" role="tab" aria-selected="true">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.26.6.85 1 1.51 1H21a2 2 0 1 1 0 4h-.09c-.66 0-1.25.4-1.51 1z"/></svg>
          <span>通用设置</span>
        </button>
        <button type="button" class="dsh-nav-btn" data-stab="modules" role="tab" aria-selected="false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9"><rect x="3" y="3" width="7" height="7" rx="1.5"/><rect x="14" y="3" width="7" height="7" rx="1.5"/><rect x="3" y="14" width="7" height="7" rx="1.5"/><rect x="14" y="14" width="7" height="7" rx="1.5"/></svg>
          <span>界面模块</span>
        </button>
        <button type="button" class="dsh-nav-btn" data-stab="chat" role="tab" aria-selected="false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9"><path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/></svg>
          <span>聊天与权限</span>
        </button>
        <button type="button" class="dsh-nav-btn" data-stab="agents" role="tab" aria-selected="false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9"><path d="M12 2a4 4 0 0 1 4 4v2h2a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2v-8a2 2 0 0 1 2-2h2V6a4 4 0 0 1 4-4z"/><circle cx="9" cy="14" r="1"/><circle cx="15" cy="14" r="1"/></svg>
          <span>Agent 接入</span>
        </button>
        <button type="button" class="dsh-nav-btn" data-stab="core" role="tab" aria-selected="false">
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9"><rect x="2" y="3" width="20" height="14" rx="2"/><line x1="8" y1="21" x2="16" y2="21"/><line x1="12" y1="17" x2="12" y2="21"/></svg>
          <span>桌面与核心</span>
        </button>
        <div class="dsh-nav-sep"></div>
        <button type="button" class="dsh-nav-btn" data-manage-plugins>
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9"><path d="M12 2v6m0 8v6M2 12h6m8 0h6"/></svg>
          <span>插件管理</span>
        </button>
      </aside>

      <div class="dsh-settings-body">
        <div class="dsh-settings-pane" data-spane="general">
          <div class="dsh-row dsh-row-block">
            <div class="dsh-row-meta">
              <div class="dsh-row-title">外观</div>
              <div class="dsh-row-desc">选择明亮、暗夜或跟随系统深浅色</div>
            </div>
            <div class="dsh-appearance-grid" id="settings-theme-seg" role="group" aria-label="外观主题">
              <button type="button" class="dsh-appearance-card" data-theme-opt="light">
                <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><circle cx="12" cy="12" r="4.5"/><path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41"/></svg>
                <span>明亮</span>
              </button>
              <button type="button" class="dsh-appearance-card" data-theme-opt="dark">
                <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z"/></svg>
                <span>暗夜</span>
              </button>
              <button type="button" class="dsh-appearance-card" data-theme-opt="auto">
                <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><rect x="3" y="4" width="18" height="12" rx="2"/><line x1="8" y1="20" x2="16" y2="20"/><line x1="12" y1="16" x2="12" y2="20"/></svg>
                <span>跟随系统</span>
              </button>
            </div>
          </div>

          <div class="dsh-row">
            <div class="dsh-row-meta">
              <div class="dsh-row-title">窗口毛玻璃</div>
              <div class="dsh-row-desc">关闭后切换为纯色实底界面，减少 GPU 合成开销</div>
            </div>
            <button type="button" class="dsh-switch" data-uipref-switch="vibrancyToggle" role="switch" aria-checked="true" aria-label="窗口毛玻璃"><span class="dsh-switch-thumb"></span></button>
          </div>

          <div class="dsh-row" id="settings-vibrancy-detail-row">
            <div class="dsh-row-meta">
              <div class="dsh-row-title">毛玻璃透度与材质</div>
              <div class="dsh-row-desc">自由切换 Acrylic 透明度或 Windows 11 原生 Mica</div>
            </div>
            <div class="theme-segmented" data-uipref-group="vibrancyMode" role="group" aria-label="毛玻璃材质">
              <button type="button" class="theme-seg-btn" data-uipref-val="acrylic-light">轻透</button>
              <button type="button" class="theme-seg-btn" data-uipref-val="acrylic">标准</button>
              <button type="button" class="theme-seg-btn" data-uipref-val="acrylic-strong">浓雾</button>
              <button type="button" class="theme-seg-btn" data-uipref-val="mica">Mica</button>
            </div>
          </div>

          <div class="dsh-row">
            <div class="dsh-row-meta">
              <div class="dsh-row-title">字号大小</div>
              <div class="dsh-row-desc">影响会话内容的阅读字号</div>
            </div>
            <div class="theme-segmented" data-uipref-group="chatFontSize" role="group" aria-label="字号大小">
              <button type="button" class="theme-seg-btn" data-uipref-val="13">13px</button>
              <button type="button" class="theme-seg-btn" data-uipref-val="14">14px</button>
              <button type="button" class="theme-seg-btn" data-uipref-val="15">15px</button>
              <button type="button" class="theme-seg-btn" data-uipref-val="16">16px</button>
            </div>
          </div>

          <div class="dsh-row">
            <div class="dsh-row-meta">
              <div class="dsh-row-title">界面紧凑度</div>
              <div class="dsh-row-desc">调整顶栏与控件尺寸，适配不同屏幕空间</div>
            </div>
            <div class="theme-segmented" data-uipref-group="density" role="group" aria-label="界面紧凑度">
              <button type="button" class="theme-seg-btn" data-uipref-val="comfortable">舒适</button>
              <button type="button" class="theme-seg-btn" data-uipref-val="compact">紧凑</button>
            </div>
          </div>
        </div>

        <div class="dsh-settings-pane is-hidden" data-spane="modules">
          <div class="dsh-row">
            <div class="dsh-row-meta">
              <div class="dsh-row-title">侧栏「中枢」总调度</div>
              <div class="dsh-row-desc">默认关闭；需要统一调度记忆与多代理时再开启</div>
            </div>
            <button type="button" class="dsh-switch" data-uipref-switch="showChief" role="switch" aria-checked="false" aria-label="侧栏中枢"><span class="dsh-switch-thumb"></span></button>
          </div>

          <div class="dsh-row">
            <div class="dsh-row-meta">
              <div class="dsh-row-title">侧栏「群聊」区块</div>
              <div class="dsh-row-desc">多 Agent 协作群聊入口列表</div>
            </div>
            <button type="button" class="dsh-switch" data-uipref-switch="showSwarmSidebar" role="switch" aria-checked="true" aria-label="侧栏群聊"><span class="dsh-switch-thumb"></span></button>
          </div>

          <div class="dsh-row">
            <div class="dsh-row-meta">
              <div class="dsh-row-title">左下角额度栏</div>
              <div class="dsh-row-desc">常驻显示常用模型剩余额度，右键可自定义样式</div>
            </div>
            <button type="button" class="dsh-switch" data-uipref-switch="showQuotaDock" role="switch" aria-checked="true" aria-label="左下角额度栏"><span class="dsh-switch-thumb"></span></button>
          </div>

          <div class="dsh-row">
            <div class="dsh-row-meta">
              <div class="dsh-row-title">顶栏状态指标</div>
              <div class="dsh-row-desc">在顶部标题栏展示活跃 Agent 数量与插件状态</div>
            </div>
            <button type="button" class="dsh-switch" data-uipref-switch="showTopbarMetrics" role="switch" aria-checked="true" aria-label="顶栏状态指标"><span class="dsh-switch-thumb"></span></button>
          </div>
        </div>

        <div class="dsh-settings-pane is-hidden" data-spane="chat">
          <section id="settings-chat-display" class="dsh-chat-display-wrap"></section>
        </div>

        <div class="dsh-settings-pane is-hidden" data-spane="agents">
          <div class="dsh-pane-head">
            <div>
              <div class="dsh-row-title">Agent 接入管理</div>
              <div class="dsh-row-desc">启用、停用内置 CLI Agent，或添加自定义本地命令</div>
            </div>
          </div>
          <div id="settings-agents-list" class="agent-manage-list">
            <div class="account-note">加载中...</div>
          </div>
          <div class="agent-custom-form" style="margin-top:12px;">
            <input class="input input-sm" id="settings-agent-name" type="text" placeholder="自定义 Agent 名称" />
            <input class="input input-sm input-mono" id="settings-agent-cmd" type="text" placeholder="可执行命令或完整路径，如 my-cli 或 C:\path\cli.exe" />
            <button class="btn btn-sm btn-primary" type="button" id="settings-agent-add">添加自定义 Agent</button>
          </div>
        </div>

        <div class="dsh-settings-pane is-hidden" data-spane="core">
          <form id="settings-form" class="dsh-core-form">
            <div class="dsh-row dsh-row-block">
              <div class="dsh-row-meta">
                <div class="dsh-row-title">Herdr Core 本地引擎</div>
                <div class="dsh-row-desc">留空时自动探测本地 hc.exe，也可手动指定路径</div>
              </div>
              <input class="input input-mono" id="cfg-herdr-hc-path" name="herdr_hc_path" type="text" placeholder="例如 C:\\Users\\you\\AppData\\Local\\Programs\\herdr-core\\hc.exe" />
            </div>
          </form>
        </div>
      </div>
    </div>
    </div>
  `;

  initChatDisplay(container.querySelector("#settings-chat-display"));
  const form = container.querySelector("#settings-form");
  const saveBtn = container.querySelector("#settings-save-btn");
  const resetBtn = container.querySelector("#settings-reset-btn");
  const tipEl = container.querySelector("#settings-save-tip");
  const themeSeg = container.querySelector("#settings-theme-seg");
  const agentsListEl = container.querySelector("#settings-agents-list");
  const navEl = container.querySelector("#settings-nav");
  let lastEnabledVibrancy = readUiPrefs().vibrancy !== "off" ? readUiPrefs().vibrancy : "acrylic";

  navEl?.addEventListener("click", (e) => {
    const tabBtn = e.target.closest("[data-stab]");
    if (!tabBtn) return;
    const target = tabBtn.dataset.stab;
    for (const btn of navEl.querySelectorAll("[data-stab]")) {
      const active = btn === tabBtn;
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-selected", String(active));
    }
    for (const pane of container.querySelectorAll("[data-spane]")) {
      pane.classList.toggle("is-hidden", pane.dataset.spane !== target);
    }
    if (target === "agents") loadAgents();
  });

  function syncUiPrefControls(prefs = readUiPrefs()) {
    const isVibOn = prefs.vibrancy !== "off";
    if (isVibOn) lastEnabledVibrancy = prefs.vibrancy;
    const detailRow = container.querySelector("#settings-vibrancy-detail-row");
    if (detailRow) detailRow.hidden = !isVibOn;

    const switchMap = {
      vibrancyToggle: isVibOn,
      showChief: prefs.showChief,
      showSwarmSidebar: prefs.showSwarmSidebar,
      showQuotaDock: prefs.showQuotaDock,
      showTopbarMetrics: prefs.showTopbarMetrics,
    };
    for (const [key, checked] of Object.entries(switchMap)) {
      const sw = container.querySelector(`[data-uipref-switch="${key}"]`);
      if (!sw) continue;
      sw.classList.toggle("is-on", Boolean(checked));
      sw.setAttribute("aria-checked", String(Boolean(checked)));
    }

    const segMap = {
      vibrancyMode: isVibOn ? prefs.vibrancy : lastEnabledVibrancy,
      density: prefs.density,
      chatFontSize: String(prefs.chatFontSize || 14),
    };
    for (const [group, activeVal] of Object.entries(segMap)) {
      const host = container.querySelector(`[data-uipref-group="${group}"]`);
      if (!host) continue;
      for (const btn of host.querySelectorAll("[data-uipref-val]")) {
        const active = btn.dataset.uiprefVal === activeVal;
        btn.classList.toggle("is-active", active);
        btn.setAttribute("aria-pressed", String(active));
      }
    }
  }

  for (const sw of container.querySelectorAll("[data-uipref-switch]")) {
    sw.addEventListener("click", () => {
      const key = sw.dataset.uiprefSwitch;
      const cur = readUiPrefs();
      let next;
      if (key === "vibrancyToggle") {
        const turningOn = cur.vibrancy === "off";
        next = updateUiPrefs({ vibrancy: turningOn ? lastEnabledVibrancy : "off" });
        onVibrancyChange?.(next.vibrancy);
      } else {
        next = updateUiPrefs({ [key]: !cur[key] });
      }
      syncUiPrefControls(next);
    });
  }

  for (const host of container.querySelectorAll("[data-uipref-group]")) {
    host.addEventListener("click", (e) => {
      const btn = e.target.closest("[data-uipref-val]");
      if (!btn) return;
      const group = host.dataset.uiprefGroup;
      const val = btn.dataset.uiprefVal;
      let next;
      if (group === "vibrancyMode") {
        lastEnabledVibrancy = val;
        next = updateUiPrefs({ vibrancy: val });
        onVibrancyChange?.(next.vibrancy);
      } else if (group === "chatFontSize") {
        next = updateUiPrefs({ chatFontSize: Number(val) });
      } else {
        next = updateUiPrefs({ [group]: val });
      }
      syncUiPrefControls(next);
    });
  }
  syncUiPrefControls();

  async function loadAgents() {
    if (!agentsListEl) return;
    let rows = [];
    try {
      rows = await api.listAgents();
    } catch (err) {
      agentsListEl.innerHTML = `<div class="account-note">读取 Agent 列表失败：${escapeHtml(String(err?.message || err))}</div>`;
      return;
    }
    if (!Array.isArray(rows) || !rows.length) {
      agentsListEl.innerHTML = `<div class="account-note">没有可管理的 Agent</div>`;
      return;
    }
    agentsListEl.innerHTML = rows
      .map((row) => {
        const id = String(row.agent_type || "");
        const name = row.name || id;
        const enabled = row.enabled !== false;
        const available = row.available !== false;
        const modelText = row.configured_model
          ? `配置模型 ${row.configured_model}${row.configured_thinking ? ` · ${row.configured_thinking}` : ""}`
          : "未读取到配置模型";
        const exec = row.executable || "未检测到可执行文件";
        const custom = row.custom === true;
        const iconUrl =
          {
            pi: "assets/agents/pi.webp",
            codex: "assets/agents/codex.png",
            antigravity: "assets/agents/antigravity.webp",
            omp: "assets/agents/omp.png",
            claude: "assets/agents/claude.webp",
            dsh: "assets/agents/deepseek.webp",
          }[id] || "";
        return `
          <div class="agent-manage-row" data-agent-row="${escapeHtml(id)}">
            <div class="agent-manage-main">
              <div class="agent-manage-title">
                ${iconUrl ? `<img class="agent-avatar-img agent-manage-icon" src="${iconUrl}" alt="" />` : ""}
                <strong>${escapeHtml(name)}</strong>
                <span class="tag">${escapeHtml(id)}</span>
                ${custom ? `<span class="tag">自定义</span>` : ""}
                ${available ? "" : `<span class="tag btn-danger">未安装</span>`}
              </div>
              <div class="agent-manage-meta" title="${escapeHtml(`${exec} · ${modelText}`)}">${escapeHtml(exec)} · ${escapeHtml(modelText)}</div>
            </div>
            <div class="agent-manage-actions">
              <label class="agent-manage-toggle">
                <input type="checkbox" data-agent-toggle="${escapeHtml(id)}" ${enabled ? "checked" : ""} />
                <span>${enabled ? "已启用" : "已停用"}</span>
              </label>
              ${custom ? `<button class="btn btn-sm btn-danger" type="button" data-agent-remove="${escapeHtml(id)}">删除</button>` : ""}
            </div>
          </div>`;
      })
      .join("");
  }

  agentsListEl?.addEventListener("click", async (e) => {
    const delBtn = e.target.closest("[data-agent-remove]");
    if (!delBtn) return;
    const agentId = delBtn.dataset.agentRemove;
    delBtn.disabled = true;
    try {
      await api.removeCustomAgent(agentId);
      try { store.config = await api.loadConfig(); } catch {}
      await loadAgents();
      await onSaved?.();
    } catch (err) {
      if (tipEl) {
        tipEl.style.color = "var(--danger)";
        tipEl.textContent = `删除失败: ${String(err?.message || err)}`;
      }
      delBtn.disabled = false;
    }
  });

  const agentNameEl = container.querySelector("#settings-agent-name");
  const agentCmdEl = container.querySelector("#settings-agent-cmd");
  const agentAddBtn = container.querySelector("#settings-agent-add");
  agentAddBtn?.addEventListener("click", async () => {
    const name = String(agentNameEl?.value || "").trim();
    const command = String(agentCmdEl?.value || "").trim();
    if (!name || !command) {
      if (tipEl) {
        tipEl.style.color = "var(--danger)";
        tipEl.textContent = "请填写名称和命令";
      }
      return;
    }
    agentAddBtn.disabled = true;
    try {
      await api.addCustomAgent(name, command);
      if (agentNameEl) agentNameEl.value = "";
      if (agentCmdEl) agentCmdEl.value = "";
      try { store.config = await api.loadConfig(); } catch {}
      await loadAgents();
      await onSaved?.();
    } catch (err) {
      if (tipEl) {
        tipEl.style.color = "var(--danger)";
        tipEl.textContent = `添加失败: ${String(err?.message || err)}`;
      }
    } finally {
      agentAddBtn.disabled = false;
    }
  });

  agentsListEl?.addEventListener("change", async (e) => {
    const input = e.target.closest("[data-agent-toggle]");
    if (!input) return;
    const agentId = input.dataset.agentToggle;
    const enabled = Boolean(input.checked);
    input.disabled = true;
    try {
      await api.setAgentEnabled(agentId, enabled);
      const disabled = new Set(Array.isArray(store.config.agent_disabled) ? store.config.agent_disabled : []);
      if (enabled) disabled.delete(agentId);
      else disabled.add(agentId);
      store.config.agent_disabled = Array.from(disabled);
      try { store.config = await api.loadConfig(); } catch {}
      await onSaved?.();
    } catch (err) {
      input.checked = !enabled;
      if (tipEl) {
        tipEl.style.color = "var(--danger)";
        tipEl.textContent = `切换失败: ${String(err?.message || err)}`;
      }
    } finally {
      input.disabled = false;
      await loadAgents();
    }
  });

  loadAgents();

  function syncThemeSeg(mode) {
    const cur = THEME_ORDER.includes(mode) ? mode : "auto";
    for (const btn of themeSeg.querySelectorAll("[data-theme-opt]")) {
      btn.classList.toggle("is-active", btn.dataset.themeOpt === cur);
    }
  }

  themeSeg.addEventListener("click", (e) => {
    const btn = e.target.closest("[data-theme-opt]");
    if (!btn) return;
    onThemePick?.(btn.dataset.themeOpt);
  });

  function syncForm(cfg) {
    form.herdr_hc_path.value = cfg.herdr_hc_path || "";
    syncThemeSeg(cfg.theme);
  }

  async function save() {
    const next = { herdr_hc_path: form.herdr_hc_path.value.trim() };
    saveBtn.disabled = true;
    tipEl.textContent = "";
    try {
      await savePartialConfig(api, next);
      tipEl.style.color = "var(--success)";
      tipEl.textContent = "配置已持久化";
      await onSaved();
    } catch (err) {
      tipEl.style.color = "var(--danger)";
      tipEl.innerHTML = escapeHtml(String(err?.message || err));
    } finally {
      saveBtn.disabled = false;
    }
  }

  saveBtn.addEventListener("click", save);
  resetBtn.addEventListener("click", () => {
    syncForm(DEFAULT_CONFIG);
    tipEl.style.color = "var(--text-secondary)";
    tipEl.textContent = "已填入默认值，请点击保存";
  });

  return { syncForm, syncThemeSeg, loadAgents };
}

function initQuickSearch({ switchView, openHerdrSession, openChief, openSwarmRoom, quickEntries, pluginEntries }) {
  const backdrop = document.createElement("div");
  backdrop.className = "hub-search-backdrop is-hidden";
  backdrop.innerHTML = `
    <div class="hub-search-modal" role="dialog" aria-modal="true" aria-label="快速搜索">
      <div class="hub-search-head">
        <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
          <circle cx="11" cy="11" r="7" />
          <line x1="21" y1="21" x2="16.65" y2="16.65" />
        </svg>
        <input class="hub-search-input" id="hub-search-input" type="text" placeholder="搜索对话、文件夹、终端、账号或下载，输入 > 查找命令" aria-label="快速搜索" />
        <span class="hub-search-kbd">Esc</span>
      </div>
      <div class="hub-search-list" id="hub-search-list"></div>
    </div>
  `;
  document.body.appendChild(backdrop);

  const input = backdrop.querySelector("#hub-search-input");
  const listEl = backdrop.querySelector("#hub-search-list");
  let activeIndex = 0;
  let currentEntries = [];
  let prevFocus = null;

  function collectEntries(query) {
    const q = query.trim().toLowerCase();
    const out = quickEntries(query.trim()).map(item => ({...item,run:() => {switchView("herdr"); item.run();}}));
    if (q.startsWith(">")) return [...out,...pluginEntries(q)];
    const searchBody = q && out.pop();
    out.push(...pluginEntries(q));

    for (const s of store.herdr.sessions) {
      const hay = `${s.title} ${s.agent} ${s.project || ""} ${s.model || ""}`.toLowerCase();
      if (!q || hay.includes(q)) {
        out.push({
          kind: "Herdr 终端",
          title: s.title,
          sub: `${s.agent}${s.project ? ` · ${s.project}` : ""}`,
          run: () => {
            switchView("herdr");
            openHerdrSession(s.id);
          },
        });
      }
    }

    for (const room of store.nexus.swarm_rooms || []) {
      if (room.hive?.origin) continue;
      const hay = `${room.title} ${(room.members || []).map((m) => m.display_name).join(" ")}`.toLowerCase();
      if (!q || hay.includes(q)) {
        out.push({
          kind: room.hive ? "旧版协作记录" : "群聊",
          title: room.title,
          sub: `${(room.members || []).length} 位成员 · ${(room.messages || []).length} 条消息`,
          run: () => {
            switchView("herdr");
            openSwarmRoom?.(room.id);
          },
        });
      }
    }

    for (const mis of store.nexus.missions) {
      const hay = `${mis.goal} ${mis.status}`.toLowerCase();
      if (!q || hay.includes(q)) {
        out.push({
          kind: `${store.nexus.chief_name || "中枢"} 调度`,
          title: mis.goal,
          sub: `${mis.status} · ${(mis.steps || []).length} 步`,
          run: () => {
            switchView("herdr");
            openChief?.();
          },
        });
      }
    }

    for (const mem of store.nexus.memories) {
      const hay = `${mem.tag} ${mem.content}`.toLowerCase();
      if (!q || hay.includes(q)) {
        out.push({
          kind: "长期记忆",
          title: `[${mem.tag}] ${mem.content.slice(0, 42)}`,
          sub: mem.pinned ? "已置顶" : "长期记忆",
          run: () => {
            switchView("herdr");
            openChief?.();
          },
        });
      }
    }

    if (searchBody) out.splice(Math.min(6,out.length),0,searchBody);
    return out.slice(0, 64);
  }

  function renderList() {
    const q = input.value;
    currentEntries = collectEntries(q);
    if (activeIndex >= currentEntries.length) activeIndex = Math.max(0, currentEntries.length - 1);

    if (!currentEntries.length) {
      listEl.innerHTML = `<div class="empty-state" style="margin:6px;">无匹配结果</div>`;
      return;
    }

    listEl.innerHTML = currentEntries
      .map(
        (entry, idx) => `
      <button type="button" class="hub-search-row ${idx === activeIndex ? "is-active" : ""}" data-search-idx="${idx}">
        <span class="hub-search-row-main">
          <span class="hub-search-title">${renderHighlightedMatch(entry.title, q)}</span>
          <span class="hub-search-sub">${renderHighlightedMatch(entry.sub, q)}</span>
        </span>
        <span class="tag">${escapeHtml(entry.kind)}</span>
      </button>`
      )
      .join("");
    listEl.querySelector(".is-active")?.scrollIntoView({block:"nearest"});
  }

  function open(commands = false) {
    input.value = commands ? ">" : "";
    prevFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    activeIndex = 0;
    backdrop.classList.remove("is-hidden");
    renderList();
    requestAnimationFrame(() => {
      input.focus();
      if (commands) input.setSelectionRange(1,1);
      else input.select();
    });
  }

  function close() {
    if (backdrop.classList.contains("is-hidden")) return;
    backdrop.classList.add("is-hidden");
    if (prevFocus && document.contains(prevFocus)) prevFocus.focus({ preventScroll: true });
    prevFocus = null;
  }

  function runSelected() {
    const item = currentEntries[activeIndex];
    if (!item) return;
    close();
    item.run();
  }

  input.addEventListener("input", () => {
    activeIndex = 0;
    renderList();
  });

  input.addEventListener("keydown", (e) => {
    if (e.isComposing || e.keyCode === 229) return;
    if (e.key === "ArrowDown") {
      e.preventDefault();
      if (currentEntries.length) {
        activeIndex = (activeIndex + 1) % currentEntries.length;
        renderList();
      }
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      if (currentEntries.length) {
        activeIndex = (activeIndex - 1 + currentEntries.length) % currentEntries.length;
        renderList();
      }
    } else if (e.key === "Enter") {
      e.preventDefault();
      runSelected();
    } else if (e.key === "Escape") {
      e.preventDefault();
      close();
    }
  });

  listEl.addEventListener("click", (e) => {
    const btn = e.target.closest("[data-search-idx]");
    if (!btn) return;
    activeIndex = Number(btn.dataset.searchIdx);
    runSelected();
  });

  backdrop.addEventListener("click", (e) => {
    if (e.target === backdrop) close();
  });

  window.addEventListener("keydown", (e) => {
    if (e.defaultPrevented || e.isComposing || e.altKey || document.querySelector('dialog[open],.hub-modal-backdrop:not(.is-hidden)')) return;
    const commandMenu = e.shiftKey && e.key.toLowerCase() === "p";
    if ((e.ctrlKey || e.metaKey) && (e.key.toLowerCase() === "k" || commandMenu)) {
      e.preventDefault();
      if (backdrop.classList.contains("is-hidden")) open(commandMenu);
      else close();
    }
  });

  return { open, close };
}

function updateTopBar() {
  const topAgentEl = document.getElementById("top-agent-count");
  if (store.herdr.error) {
    topAgentEl.textContent = "离线";
  } else if (store.herdr.failedChecks) {
    topAgentEl.textContent = "重连中";
  } else if (store.herdr.online) {
    const agentSessions = store.herdr.sessions.filter((s) => !isShellSession(s));
    const activeAgents = agentSessions.filter(
      (s) =>
        s.is_live ||
        ["running", "active", "working", "busy", "prompting", "connected"].includes(String(s.status).toLowerCase())
    ).length;
    topAgentEl.textContent = store.herdr.terminalError ? "待更新" : `${activeAgents}/${agentSessions.length}`;
  } else {
    topAgentEl.textContent = "连接中";
  }

}

async function bootstrap() {
  if (!isTauriEnv()) {
    const mockBadge = document.getElementById("mock-badge");
    mockBadge.classList.remove("is-hidden");
    mockBadge.style.display = "inline-flex";
  }

  try {
    store.config = await api.loadConfig();
    writeLocalConfig(store.config);
  } catch {
    // Keep defaults if config load fails
  }

  const views = {
    herdr: document.getElementById("view-herdr"),
    plugins: document.getElementById("view-plugins"),
    settings: document.getElementById("view-settings"),
  };
  const herdrCtrl = initHerdrView(views.herdr, {
    openPlugins: id=>switchView("plugins",id),
    openSettings: () => switchView("settings"),
  });
  function showSwarm() {
    switchView("herdr");
    herdrCtrl.openSwarmPanel();
  }
  const plugins=createPluginHost({
    views,switchView,swarm:showSwarm,focusWindow:()=>api.focusWindow(),
    newChat:agent=>{switchView("herdr");herdrCtrl.switchToNewChat(agent);},
  });
  const pluginPanel=initPluginPanel(views.plugins,plugins);
  // An optional extension can load slowly or fail. Start the rest of the
  // workspace immediately, and let plugins publish their services when ready.
  void plugins.start().catch((error) => console.warn("插件加载失败", error));

  const themeBtn = document.getElementById("btn-theme-toggle");
  const systemDarkQuery =
    typeof matchMedia === "function" ? matchMedia("(prefers-color-scheme: dark)") : null;

  function applyTheme(mode) {
    const resolved = THEME_ORDER.includes(mode) ? mode : "auto";
    document.documentElement.dataset.theme = resolved;
    const isDark = resolved === "dark" || (resolved === "auto" && Boolean(systemDarkQuery?.matches));
    api.setNativeTheme(isDark, readUiPrefs().vibrancy);
    plugins.emit("theme",{mode:resolved,dark:isDark});
    const meta = THEME_META[resolved] || THEME_META.auto;
    themeBtn.innerHTML = meta.svg;
    themeBtn.title = meta.label;
    themeBtn.setAttribute("aria-label", meta.label);
    settingsCtrl?.syncThemeSeg?.(resolved);
  }

  async function setThemePreference(mode) {
    const next = THEME_ORDER.includes(mode) ? mode : "auto";
    applyTheme(next);
    await savePartialConfig(api, { theme: next }).catch(() => {});
  }

  const settingsCtrl = initSettingsView(
    views.settings,
    refreshAll,
    setThemePreference,
    () => applyTheme(store.config.theme || "auto")
  );
  settingsCtrl.syncForm(store.config);
  applyTheme(store.config.theme || "auto");

  systemDarkQuery?.addEventListener("change", () => {
    if ((store.config.theme || "auto") === "auto") {
      applyTheme("auto");
    }
  });

  themeBtn.addEventListener("click", () => {
    const cur = THEME_ORDER.includes(store.config.theme) ? store.config.theme : "auto";
    const next = THEME_ORDER[(THEME_ORDER.indexOf(cur) + 1) % THEME_ORDER.length];
    setThemePreference(next);
  });

  subscribeStore((topic) => {
    if (topic === "config") {
      settingsCtrl.syncForm(store.config);
      applyTheme(store.config.theme || "auto");
    }
    updateTopBar();
  });

  views.settings.querySelector("[data-manage-plugins]").onclick = () => {
    closeSettingsModal();
    switchView("plugins");
  };

  let lastMainView = "herdr";
  function closeSettingsModal() {
    if (views.settings.classList.contains("is-hidden")) return;
    views.settings.classList.add("is-hidden");
    store.activeView = lastMainView;
    for (const btn of document.querySelectorAll(".rail-btn[data-view]")) {
      btn.classList.toggle("is-active", btn.dataset.view === lastMainView);
    }
  }

  views.settings.addEventListener("click", (e) => {
    if (e.target === views.settings || e.target.closest("#settings-close-btn")) {
      closeSettingsModal();
    }
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !views.settings.classList.contains("is-hidden")) {
      closeSettingsModal();
    }
  });

  function switchView(name,id) {
    if (!Object.hasOwn(views,name)) name="plugins";
    if (name === "settings") {
      if (!views.settings.classList.contains("is-hidden")) {
        closeSettingsModal();
        return;
      }
      views.settings.classList.remove("is-hidden");
      store.activeView = "settings";
      plugins.emit("view", "settings");
      for (const btn of document.querySelectorAll(".rail-btn[data-view]")) {
        btn.classList.toggle("is-active", btn.dataset.view === "settings");
      }
      settingsCtrl?.loadAgents?.();
      return;
    }
    lastMainView = name;
    views.settings.classList.add("is-hidden");
    store.activeView = name;
    plugins.emit("view",name);
    if (name==="plugins") pluginPanel.show(id);
    for (const [key, el] of Object.entries(views)) {
      if (key === "settings") continue;
      el.classList.toggle("is-hidden", key !== name);
    }
    for (const btn of document.querySelectorAll(".rail-btn[data-view]")) {
      btn.classList.toggle("is-active", btn.dataset.view === name);
    }
    if (name === "herdr") herdrCtrl.renderConversation();
  }

  const quickSearch = initQuickSearch({
    switchView,
    openHerdrSession: (sid) => herdrCtrl.selectSession(sid),
    quickEntries: herdrCtrl.quickEntries,
    pluginEntries: plugins.search,
    openChief: () => herdrCtrl.openChief(),
    openSwarmRoom: (rid) => herdrCtrl.openSwarmRoom(rid),
  });
  document.addEventListener("click", (e) => {
    if (e.target.closest("[data-quick-search]")) quickSearch.open();
  });

  const maxBtn = document.getElementById("btn-win-max");
  const topbarActions = document.querySelector(".topbar-actions");
  function applyWindowState(ws) {
    if (!ws) return;
    store.ui.maximized = Boolean(ws.maximized);
    store.ui.focused = ws.focused !== false;
    maxBtn.dataset.maximized = store.ui.maximized ? "true" : "false";
    topbarActions.dataset.focused = store.ui.focused ? "true" : "false";
  }
  api.getWindowState().then(applyWindowState);
  void api.listen("hub-window-state", ({ payload }) => applyWindowState(payload)).catch(console.warn);

  document.querySelector(".rail").addEventListener("click", (e) => {
    if (e.target.closest("[data-open-swarm]")) {
      showSwarm();
      return;
    }
    const btn = e.target.closest(".rail-btn[data-view]");
    if (!btn) return;
    switchView(btn.dataset.view);
  });

  const refreshBtn = document.getElementById("btn-refresh-all");
  let refreshCount = 0;
  async function refreshAll() {
    refreshCount += 1;
    refreshBtn.classList.add("is-spinning");
    try {
      await Promise.allSettled([
        () => herdrCtrl.refresh(),
        () => plugins.refreshAll(),
      ].map(run => Promise.resolve().then(run)));
    } finally {
      if (--refreshCount === 0) refreshBtn.classList.remove("is-spinning");
    }
  }

  refreshBtn.addEventListener("click", refreshAll);
  document.getElementById("btn-win-min").addEventListener("click", () => api.windowMinimize());
  document.getElementById("btn-win-max").addEventListener("click", () => api.windowToggleMaximize());
  document.getElementById("btn-win-close").addEventListener("click", () => api.windowCloseToTray());

  // Each service schedules its next poll only after the previous one settles.
  // A generation invalidates callbacks from before the window was hidden.
  const pollJobs = [
    { delay: () => 5000, run: () => herdrCtrl.refresh({ automatic: true }) },
  ];
  const pollTimers = new Map();
  const runningPolls = new Set();
  let pollingVisible = null;
  let pollGeneration = 0;

  function schedulePoll(job, generation) {
    if (!pollingVisible || generation !== pollGeneration) return;
    const timer = setTimeout(async () => {
      if (!pollingVisible || generation !== pollGeneration) return;
      pollTimers.delete(job);
      if (!runningPolls.has(job)) {
        runningPolls.add(job);
        try {
          await job.run();
        } catch (error) {
          console.warn("Panel background refresh failed", error);
        } finally {
          runningPolls.delete(job);
        }
      }
      schedulePoll(job, generation);
    }, job.delay());
    pollTimers.set(job, timer);
  }

  async function syncPollers() {
    const visible = store.windowVisible && !document.hidden;
    if (visible === pollingVisible) return;
    pollingVisible = visible;
    plugins.setVisible(visible);
    const generation = ++pollGeneration;
    for (const timer of pollTimers.values()) clearTimeout(timer);
    pollTimers.clear();
    if (!visible) return;
    await refreshAll();
    for (const job of pollJobs) schedulePoll(job, generation);
  }

  await api.listen("hub-window-visibility", ({ payload }) => {
    store.windowVisible = Boolean(payload);
    void syncPollers();
  });
  document.addEventListener("visibilitychange", () => void syncPollers());
  await syncPollers();
}

bootstrap();
