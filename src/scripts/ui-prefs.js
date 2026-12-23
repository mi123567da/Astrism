const STORAGE_KEY = "astrism.uiPrefs";

export const DEFAULT_UI_PREFS = {
  vibrancy: "acrylic", // off | acrylic-light | acrylic | acrylic-strong | mica
  showChief: false,    // 默认关闭侧栏「中枢」入口
  showSwarmSidebar: true,
  showQuotaDock: true,
  showTopbarMetrics: true,
  density: "comfortable", // comfortable | compact
  chatFontSize: 14,       // 13 | 14 | 15 | 16
};

const VALID_VIBRANCY = new Set(["off", "acrylic-light", "acrylic", "acrylic-strong", "mica"]);
const VALID_DENSITY = new Set(["comfortable", "compact"]);
const VALID_FONT_SIZES = new Set([13, 14, 15, 16]);

export function readUiPrefs() {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (raw) {
      const p = JSON.parse(raw);
      const fs = Number(p?.chatFontSize);
      return {
        vibrancy: VALID_VIBRANCY.has(p?.vibrancy) ? p.vibrancy : DEFAULT_UI_PREFS.vibrancy,
        showChief: typeof p?.showChief === "boolean" ? p.showChief : DEFAULT_UI_PREFS.showChief,
        showSwarmSidebar: typeof p?.showSwarmSidebar === "boolean" ? p.showSwarmSidebar : DEFAULT_UI_PREFS.showSwarmSidebar,
        showQuotaDock: typeof p?.showQuotaDock === "boolean" ? p.showQuotaDock : DEFAULT_UI_PREFS.showQuotaDock,
        showTopbarMetrics: typeof p?.showTopbarMetrics === "boolean" ? p.showTopbarMetrics : DEFAULT_UI_PREFS.showTopbarMetrics,
        density: VALID_DENSITY.has(p?.density) ? p.density : DEFAULT_UI_PREFS.density,
        chatFontSize: VALID_FONT_SIZES.has(fs) ? fs : DEFAULT_UI_PREFS.chatFontSize,
      };
    }
  } catch {}
  return { ...DEFAULT_UI_PREFS };
}

export function applyUiPrefsToDocument(prefs = readUiPrefs()) {
  const root = document.documentElement;
  root.dataset.vibrancy = prefs.vibrancy;
  root.dataset.density = prefs.density;
  root.dataset.hideTopbarMetrics = prefs.showTopbarMetrics ? "false" : "true";
  root.dataset.hideChief = prefs.showChief ? "false" : "true";
  root.dataset.hideSwarmSidebar = prefs.showSwarmSidebar ? "false" : "true";
  root.dataset.hideQuotaDock = prefs.showQuotaDock ? "false" : "true";
  root.style.setProperty("--chat-font-size", `${prefs.chatFontSize || 14}px`);
}

export function updateUiPrefs(patch) {
  const next = { ...readUiPrefs(), ...patch };
  if (!VALID_VIBRANCY.has(next.vibrancy)) next.vibrancy = DEFAULT_UI_PREFS.vibrancy;
  if (!VALID_DENSITY.has(next.density)) next.density = DEFAULT_UI_PREFS.density;
  if (!VALID_FONT_SIZES.has(Number(next.chatFontSize))) next.chatFontSize = DEFAULT_UI_PREFS.chatFontSize;
  else next.chatFontSize = Number(next.chatFontSize);
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(next));
  } catch {}
  applyUiPrefsToDocument(next);
  window.dispatchEvent(new CustomEvent("astrism:ui-prefs", { detail: next }));
  return next;
}
