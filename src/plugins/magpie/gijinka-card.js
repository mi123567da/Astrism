import { escapeHtml, formatCompactNumber } from "../../scripts/store.js";
import { isQuotaResetPending } from "../../scripts/ui-utils.js";

import { GIJINKA_ROSTER, matchAgentGijinka } from "../../scripts/views/gijinka-card.js";

// Official OpenAI Blossom path sourced verbatim from CrossNode (member-card-codex.tsx)
const CODEX_BLOSSOM_PATH =
  "M304.246 295.411V249.828C304.246 245.989 305.687 243.109 309.044 241.191L400.692 188.412C413.167 181.215 428.042 177.858 443.394 177.858C500.971 177.858 537.44 222.482 537.44 269.982C537.44 273.34 537.44 277.179 536.959 281.018L441.954 225.358C436.197 222 430.437 222 424.68 225.358L304.246 295.411ZM518.245 472.945V364.024C518.245 357.304 515.364 352.507 509.608 349.149L389.174 279.096L428.519 256.543C431.877 254.626 434.757 254.626 438.115 256.543L529.762 309.323C556.154 324.679 573.905 357.304 573.905 388.971C573.905 425.436 552.315 459.024 518.245 472.941V472.945ZM275.937 376.982L236.592 353.952C233.235 352.034 231.794 349.154 231.794 345.315V239.756C231.794 188.416 271.139 149.548 324.4 149.548C344.555 149.548 363.264 156.268 379.102 168.262L284.578 222.964C278.822 226.321 275.942 231.119 275.942 237.838V376.986L275.937 376.982ZM360.626 425.922L304.246 394.255V327.083L360.626 295.416L417.002 327.083V394.255L360.626 425.922ZM396.852 571.789C376.698 571.789 357.989 565.07 342.151 553.075L436.674 498.374C442.431 495.017 445.311 490.219 445.311 483.499V344.352L485.138 367.382C488.495 369.299 489.936 372.179 489.936 376.018V481.577C489.936 532.917 450.109 571.785 396.852 571.785V571.789ZM283.134 464.79L191.486 412.01C165.094 396.654 147.343 364.029 147.343 332.362C147.343 295.416 169.415 262.309 203.48 248.393V357.791C203.48 364.51 206.361 369.308 212.117 372.665L332.074 442.237L292.729 464.79C289.372 466.707 286.491 466.707 283.134 464.79ZM277.859 543.48C223.639 543.48 183.813 502.695 183.813 452.314C183.813 448.475 184.294 444.636 184.771 440.797L279.295 495.498C285.051 498.856 290.812 498.856 296.568 495.498L417.002 425.927V471.509C417.002 475.349 415.562 478.229 412.204 480.146L320.557 532.926C308.081 540.122 293.206 543.48 277.854 543.48H277.859ZM396.852 600.576C454.911 600.576 503.37 559.313 514.41 504.612C568.149 490.696 602.696 440.315 602.696 388.976C602.696 355.387 588.303 322.762 562.392 299.25C564.791 289.173 566.231 279.096 566.231 269.024C566.231 200.411 510.571 149.067 446.274 149.067C433.322 149.067 420.846 150.984 408.37 155.305C386.775 134.192 357.026 120.758 324.4 120.758C266.342 120.758 217.883 162.02 206.843 216.721C153.104 230.637 118.557 281.018 118.557 332.357C118.557 365.946 132.95 398.571 158.861 422.083C156.462 432.16 155.022 442.237 155.022 452.309C155.022 520.922 210.682 572.266 274.978 572.266C287.931 572.266 300.407 570.349 312.883 566.028C334.473 587.141 364.222 600.576 396.852 600.576Z";

const CODEX_SERIES = [
  { key: "Sol", body: "Sun", no: "01", glow: "#FFB547", accent: "#A85F00", regex: /\bsol\b/i },
  { key: "Astra", body: "Stars", no: "02", glow: "#9DB2FF", accent: "#4458D6", regex: /\bastra\b/i },
  { key: "Terra", body: "Earth", no: "03", glow: "#46D6A6", accent: "#0A7F5C", regex: /\bterra\b/i },
  { key: "Luna", body: "Moon", no: "04", glow: "#DCE4F5", accent: "#4F6189", regex: /\bluna\b/i },
];

const AGY_SERIES = [
  { key: "H", z: 1, sym: "H", name: "Hydrogen", mass: "1.008", glow: "#FF6FB5", regex: /\bhydrogen\b/i },
  { key: "C", z: 6, sym: "C", name: "Carbon", mass: "12.011", glow: "#FFB347", regex: /\bcarbon\b/i },
  { key: "Ne", z: 10, sym: "Ne", name: "Neon", mass: "20.180", glow: "#FF5A36", regex: /\bneon\b/i },
  { key: "Ar", z: 18, sym: "Ar", name: "Argon", mass: "39.95", glow: "#B48CFF", regex: /\bargon\b/i },
];

const POSTER_BY_MEMBER = {
  codex: "assets/posters/codex.jpg",
  agy: "assets/posters/antigravity.jpg",
  pi: "assets/posters/pi.jpg",
  omp: "assets/posters/omp.jpg",
};

export const matchProviderGijinka = matchAgentGijinka;

export function resolveDeckMemberKey(agentType) {
  const lower = String(agentType || "").toLowerCase();
  if (lower.includes("codex") || lower.includes("openai")) return "codex";
  if (lower.includes("antigravity") || lower.includes("agy")) return "agy";
  if (lower === "pi") return "pi";
  if (lower.includes("omp")) return "omp";
  if (lower.includes("claude")) return "claude";
  if (lower === "dsh" || lower.includes("deepseek")) return "dsh";
  if (lower.includes("zcode") || lower.includes("glm")) return "zcode";
  if (lower.includes("qwen") || lower.includes("opencode") || lower.includes("open_code")) return "qwen";
  return "minimal";
}

export function groupQuotaItemsByProvider(items = []) {
  const groups = new Map();
  const nowMs = Date.now();
  for (const item of items) {
    if (!item || typeof item !== "object") continue;
    const key = String(item.provider || "unknown").toLowerCase();
    let grp = groups.get(key);
    if (!grp) {
      grp = {
        provider: item.provider || "unknown",
        displayName: item.display_name || item.provider || "Unknown",
        accounts: [],
        lowestPct: null,
      };
      groups.set(key, grp);
    }
    grp.accounts.push(item);
    if (item.enabled !== false && !item.error) {
      const wins = Array.isArray(item.windows) ? item.windows : [];
      let itemMin = item.min_remaining_pct != null ? Number(item.min_remaining_pct) : null;
      if (itemMin === null && wins.length) {
        for (const w of wins) {
          const pct = isQuotaResetPending(w.reset_at, nowMs)
            ? 100
            : w.remaining_pct != null
              ? Number(w.remaining_pct)
              : null;
          if (pct !== null) itemMin = itemMin === null ? pct : Math.min(itemMin, pct);
        }
      }
      if (itemMin !== null) {
        grp.lowestPct = grp.lowestPct === null ? itemMin : Math.min(grp.lowestPct, itemMin);
      }
    }
  }
  return Array.from(groups.values());
}

/**
 * Pure helper reading model options from the Magpie model catalog.
 * Zero hardcoded models.
 */
export function extractSnapshotModelInfo(snapshot, fallbackModel = "") {
  const opts = Array.isArray(snapshot)
    ? snapshot
    : Array.isArray(snapshot?.config_options)
      ? snapshot.config_options
      : Array.isArray(snapshot?.configOptions)
        ? snapshot.configOptions
        : [];
  const modelOpt = opts.find((o) => o?.id === "model" || o?.category === "model") || null;

  const flat = [];
  const pushOpt = (o, groupLabel = "") => {
    if (!o) return;
    const val = String(o.value ?? o.modelId ?? o.id ?? "");
    if (!val || flat.some((x) => x.value === val)) return;
    flat.push({ ...o, value: val, _group: groupLabel });
  };

  const kind = modelOpt?.kind || {};
  if (modelOpt) {
    if (Array.isArray(kind.options)) {
      for (const o of kind.options) pushOpt(o, "");
    }
    if (Array.isArray(kind.groups)) {
      for (const g of kind.groups) {
        if (Array.isArray(g.options)) {
          for (const o of g.options) pushOpt(o, g.label || g.name || "");
        }
      }
    }
  }

  let source = "config_options";
  let rawCurrentVal =
    kind.current_value ??
    kind.currentValue ??
    modelOpt?.current_value ??
    modelOpt?.currentValue ??
    modelOpt?.recommended_value ??
    modelOpt?.recommendedValue ??
    "";

  if (!modelOpt && snapshot?.models) {
    const availModels = snapshot.models.available_models || snapshot.models.availableModels || [];
    if (Array.isArray(availModels) && availModels.length) {
      source = "models";
      for (const m of availModels) {
        const val = String(m.modelId ?? m.model_id ?? m.id ?? m.value ?? "");
        const name = String(m.name ?? m.displayName ?? m.display_name ?? val);
        pushOpt({ value: val, name, description: m.description || "" }, m.provider || "");
      }
      rawCurrentVal =
        snapshot.models.current_model_id ??
        snapshot.models.currentModelId ??
        rawCurrentVal;
    }
  }

  const formatOpt = (rawNameOrVal) => {
    const raw = String(rawNameOrVal || "");
    const parts = raw.split(" · ");
    const main = parts[0].replace(/^magpie\//i, "");
    const provider = parts.slice(1).join(" · ");
    return { main, provider };
  };

  const options = flat.map((o) => {
    const parsed = formatOpt(o.name || o.value);
    return {
      value: o.value,
      label: parsed.main || o.value,
      provider: parsed.provider || o._group || "",
    };
  });

  const currentValue = String(rawCurrentVal || fallbackModel || "");
  const matched = options.find((o) => o.value === currentValue);
  const currentLabel = matched
    ? matched.label
    : currentValue
      ? formatOpt(currentValue).main
      : "";

  const tags = [];
  const thoughtOpt = opts.find(
    (o) => o?.category === "thought_level" || o?.id === "reasoning_effort" || o?.id === "thought_level"
  );
  const thoughtCur =
    thoughtOpt?.kind?.current_value ??
    thoughtOpt?.kind?.currentValue ??
    thoughtOpt?.current_value ??
    thoughtOpt?.currentValue;
  if (thoughtCur) {
    tags.push(String(thoughtCur).replace(/^Thinking:\s*/i, ""));
  }
  const modeOpt = opts.find((o) => o?.id === "mode" || o?.category === "mode");
  const modeCur =
    modeOpt?.kind?.current_value ??
    modeOpt?.kind?.currentValue ??
    modeOpt?.current_value ??
    modeOpt?.currentValue ??
    snapshot?.modes?.current_mode_id ??
    snapshot?.modes?.currentModeId;
  if (modeCur) {
    tags.push(String(modeCur));
  }
  const fastOpt = opts.find((o) => o?.id === "fast-mode" || o?.category === "speed");
  const fastCur = fastOpt?.kind?.current_value ?? fastOpt?.kind?.currentValue;
  if (fastCur && String(fastCur).toLowerCase() === "on") {
    tags.push("Fast");
  }

  return {
    configId: modelOpt?.id || "model",
    source,
    currentValue,
    currentLabel,
    options,
    tags,
  };
}

/* ==========================================================================
   Real-Model -> Floating 3D Emblem Resolvers (Bidirectional Sync)
   ========================================================================== */

function codexGlyphSvg(key, cls = "") {
  const inner =
    key === "Sol"
      ? `<circle r="34" fill="none" stroke="currentColor" stroke-width="9"/><circle r="10" fill="currentColor"/>`
      : key === "Astra"
        ? `<path fill="currentColor" d="M0-46 2.7-6.5 15.6-15.6 6.5-2.7 46 0 6.5 2.7 15.6 15.6 2.7 6.5 0 46-2.7 6.5-15.6 15.6-6.5 2.7-46 0-6.5-2.7-15.6-15.6-2.7-6.5Z"/>`
        : key === "Terra"
          ? `<circle r="34" fill="none" stroke="currentColor" stroke-width="9"/><path d="M0-34V34M-34 0H34" stroke="currentColor" stroke-width="9"/>`
          : `<path fill="currentColor" transform="translate(10 0)" d="M12-30A32.3 32.3 0 1 0 12 30 31.6 31.6 0 0 1 12-30Z"/>`;
  return `<svg viewBox="-50 -50 100 100" aria-hidden="true" class="${cls}">${inner}</svg>`;
}

function shortModelCode(label) {
  const clean = String(label || "")
    .replace(/^.*\//, "")
    .replace(/-free$/i, "")
    .trim();
  if (!clean) return { code: "--", chip: "--", name: "Standby" };
  const parts = clean.split(/[-_\s]+/).filter(Boolean);
  let code = clean.slice(0, 3).toUpperCase();
  let chip = clean;
  let name = clean;

  if (/seaglass/i.test(clean)) {
    code = "SG";
    chip = "Seaglass";
    name = "Seaglass";
  } else if (/glm/i.test(clean)) {
    code = "GLM";
    chip = parts.slice(0, 2).join("-");
    name = chip;
  } else if (/deepseek/i.test(clean)) {
    code = "DS";
    chip = "DeepSeek";
  } else if (/gpt/i.test(clean)) {
    const tail = parts.filter((p) => !/^gpt$/i.test(p));
    const ver = tail[0] || "GPT";
    const series = CODEX_SERIES.find((s) => s.regex.test(clean));
    if (series) {
      code = series.key.slice(0, 3).toUpperCase();
      chip = series.key;
    } else if (/codex/i.test(clean)) {
      code = ver.slice(0, 4).toUpperCase();
      chip = `${ver}-Cdx`;
    } else {
      code = ver.slice(0, 4).toUpperCase();
      chip = tail.length ? `GPT-${tail.slice(0, 2).join("-")}` : "GPT";
    }
  } else if (/^o\d+/i.test(clean)) {
    code = parts[0].toUpperCase();
    chip = clean.length <= 8 ? clean.toUpperCase() : `${parts[0].toUpperCase()}-${(parts[1] || "").slice(0, 4)}`;
  } else if (/gemini/i.test(clean)) {
    const m = clean.match(/gemini[-\s]*(\d+(?:\.\d+)?)/i);
    code = m ? `G${m[1]}` : "GEM";
    const sub = parts.filter((p) => !/^(gemini|\d+(?:\.\d+)?)$/i.test(p)).join("-");
    chip = m && sub ? `${m[1]}-${sub}` : parts.slice(-1)[0] || "Gemini";
  } else {
    code = (parts[0] || clean).slice(0, 3).toUpperCase();
    chip = parts.slice(0, 2).join("-");
  }
  return { code, chip: chip.slice(0, 10), name };
}

function resolveCodexCelestial(modelStr, modelLabel) {
  const haystack = `${modelStr} ${modelLabel}`;
  const found = CODEX_SERIES.find((s) => s.regex.test(haystack));
  if (found) return { ...found, isSeries: true };
  const s = shortModelCode(modelLabel || modelStr);
  return {
    key: s.code,
    body: "GPT",
    no: "GPT",
    glow: "#9DB2FF",
    accent: "#4458D6",
    isSeries: false,
    name: s.name,
  };
}

function resolveAgyElement(modelStr, modelLabel) {
  const haystack = `${modelStr} ${modelLabel}`;
  const found = AGY_SERIES.find((s) => s.regex.test(haystack));
  if (found) return { ...found, isSeries: true };
  const g3Match = haystack.match(/gemini[-\s]*(\d+(?:\.\d+)?)/i);
  const ver = g3Match ? `G${g3Match[1]}` : shortModelCode(modelLabel || modelStr).code;
  return {
    key: `dyn:${ver}`,
    z: ver,
    sym: ver.slice(0, 3),
    name: shortModelCode(modelLabel || modelStr).name || "Gemini",
    mass: "Live",
    glow: "#4796E3",
    isSeries: false,
  };
}

function resolveGenericTileBadge(modelStr, modelLabel) {
  const haystack = `${modelStr} ${modelLabel}`;
  const el = AGY_SERIES.find((s) => s.regex.test(haystack));
  if (el) {
    return {
      key: `el:${el.sym}`,
      tl: String(el.z),
      tr: el.mass,
      sym: el.sym,
      name: el.name,
      glow: el.glow,
    };
  }
  const cdx = CODEX_SERIES.find((s) => s.regex.test(haystack));
  if (cdx) {
    return {
      key: `cdx:${cdx.key}`,
      tl: cdx.no,
      tr: cdx.body,
      svgHtml: codexGlyphSvg(cdx.key, "mcard-tile-svg"),
      name: cdx.key,
      glow: cdx.glow,
    };
  }
  const s = shortModelCode(modelLabel || modelStr);
  return {
    key: `gen:${s.code}`,
    tl: "LIVE",
    tr: "",
    sym: s.code,
    name: s.name,
    glow: "#38BDF8",
  };
}

/* ==========================================================================
   240Hz Spring Physics & Seeded Canvas Sparkle Layer
   ========================================================================== */

class Spring {
  constructor(x, k, c) {
    this.x = x;
    this.t = x;
    this.v = 0;
    this.k = k;
    this.c = c;
  }
  step(h) {
    this.v += (-this.k * (this.x - this.t) - this.c * this.v) * h;
    this.x += this.v * h;
  }
  rest(eps) {
    return Math.abs(this.x - this.t) < eps && Math.abs(this.v) < eps * 12;
  }
}

const MAX_TILT = 15;
const REST = [30, 16];
const clamp = (v, a, b) => Math.min(b, Math.max(a, v));

function createCardPhysics(boxEl, reducedMotion) {
  const rx = new Spring(0, 210, 20);
  const ry = new Spring(0, 210, 20);
  const mx = new Spring(REST[0], 190, 22);
  const my = new Spring(REST[1], 190, 22);
  const engage = new Spring(0, 120, 21);
  const lift = new Spring(1, 260, 18);
  const all = [rx, ry, mx, my, engage, lift];
  const H = 1 / 240;
  let tracking = false;
  let raf = 0;
  let last = null;
  let debt = 0;

  const write = () => {
    boxEl.style.setProperty("--rx", `${rx.x.toFixed(3)}deg`);
    boxEl.style.setProperty("--ry", `${ry.x.toFixed(3)}deg`);
    boxEl.style.setProperty("--flip", "0deg");
    boxEl.style.setProperty("--lift", lift.x.toFixed(4));
    boxEl.style.setProperty("--mx", `${mx.x.toFixed(2)}%`);
    boxEl.style.setProperty("--my", `${my.x.toFixed(2)}%`);
    boxEl.style.setProperty("--px", (ry.x / MAX_TILT).toFixed(4));
    boxEl.style.setProperty("--py", (-rx.x / MAX_TILT).toFixed(4));
    boxEl.style.setProperty("--engage", clamp(engage.x, 0, 1).toFixed(3));
    boxEl.style.setProperty("--sx", `${(-ry.x * 1.15).toFixed(2)}px`);
    boxEl.style.setProperty("--sy", `${(16 + rx.x).toFixed(2)}px`);
    boxEl.style.setProperty("--ss", "1");
  };

  const frame = (now) => {
    if (last !== null) debt += clamp((now - last) / 1000, 0, 0.05);
    last = now;
    for (; debt >= H; debt -= H) {
      for (const s of all) s.step(H);
    }
    const moving =
      !rx.rest(0.01) ||
      !ry.rest(0.01) ||
      !mx.rest(0.05) ||
      !my.rest(0.05) ||
      !engage.rest(0.002) ||
      !lift.rest(0.0005);
    boxEl.dataset.tilting = moving || tracking ? "true" : "false";
    write();
    if (moving) {
      raf = requestAnimationFrame(frame);
    } else {
      raf = 0;
      last = null;
      debt = 0;
      if (!tracking) boxEl.dataset.tilting = "false";
    }
  };

  const wake = () => {
    if (!raf) raf = requestAnimationFrame(frame);
  };
  write();

  return {
    hold(nx, ny, strength = 1) {
      nx = clamp(nx, 0, 1);
      ny = clamp(ny, 0, 1);
      strength = clamp(strength, 0, 1);
      const amp = (reducedMotion ? MAX_TILT * 0.35 : MAX_TILT) * strength;
      tracking = true;
      ry.t = (nx - 0.5) * 2 * amp;
      rx.t = (0.5 - ny) * 2 * amp;
      mx.t = nx * 100;
      my.t = ny * 100;
      engage.t = 0.35 + 0.65 * strength;
      lift.t = 1 + 0.03 * strength;
      for (const s of [rx, ry]) {
        s.k = 210;
        s.c = 20 + 9 * (1 - strength);
      }
      wake();
    },
    release() {
      if (!tracking) return;
      tracking = false;
      for (const s of [rx, ry]) {
        s.k = 125;
        s.c = reducedMotion ? 22 : 7.5;
      }
      rx.t = 0;
      ry.t = 0;
      engage.t = 0;
      lift.t = 1;
      mx.t = REST[0];
      my.t = REST[1];
      wake();
    },
    destroy() {
      if (raf) cancelAnimationFrame(raf);
      raf = 0;
    },
  };
}

const SPARKLE_CACHE = new Map();

function paintSparkleCanvas(themeKey) {
  if (SPARKLE_CACHE.has(themeKey)) return SPARKLE_CACHE.get(themeKey);
  if (typeof document === "undefined") return "";
  const canvas = document.createElement("canvas");
  const W = 400;
  const H = 560;
  canvas.width = W;
  canvas.height = H;
  const g = canvas.getContext("2d");
  if (!g) return "";

  const seeds = { codex: 6202, agy: 4747, pi: 3189, omp: 9043, minimal: 1204 };
  let seed = seeds[themeKey] || 4242;
  const rnd = () => (seed = (seed * 16807) % 2147483647) / 2147483647;

  for (let i = 0; i < 620; i++) {
    const size = rnd() < 0.06 ? 2.6 : 0.8 + rnd() * 1.2;
    const hue =
      themeKey === "codex"
        ? 210 + rnd() * 60
        : themeKey === "agy"
          ? 200 + rnd() * 90
          : themeKey === "pi"
            ? rnd() < 0.45 ? 42 : 215
            : themeKey === "omp"
              ? 265 + rnd() * 65
              : 215;
    g.globalAlpha = 0.22 + rnd() * 0.6;
    g.fillStyle = `hsl(${hue.toFixed(0)}, 85%, ${(72 + rnd() * 20).toFixed(0)}%)`;
    g.fillRect(rnd() * W, rnd() * H, size, size);
  }
  for (let i = 0; i < 20; i++) {
    const x = rnd() * W;
    const y = rnd() * H;
    const r = 3 + rnd() * 5;
    const s = r * 0.16;
    g.globalAlpha = 0.4 + rnd() * 0.42;
    g.fillStyle = "#FFFFFF";
    g.beginPath();
    g.moveTo(x, y - r);
    g.lineTo(x + s, y - s);
    g.lineTo(x + r, y);
    g.lineTo(x + s, y + s);
    g.lineTo(x, y + r);
    g.lineTo(x - s, y + s);
    g.lineTo(x - r, y);
    g.lineTo(x - s, y - s);
    g.closePath();
    g.fill();
  }

  let dataUrl = "";
  try {
    dataUrl = canvas.toDataURL();
  } catch {
    dataUrl = "";
  }
  SPARKLE_CACHE.set(themeKey, dataUrl);
  return dataUrl;
}

/* ==========================================================================
   Original Brand Icons Helper
   ========================================================================== */

function resolveOriginalMarks(memberKey, agentType, title, customIconUrl) {
  if (memberKey === "codex") {
    const blossom = `<svg viewBox="114.557 116.758 492.139 487.818" aria-hidden="true"><path fill="currentColor" d="${CODEX_BLOSSOM_PATH}"/></svg>`;
    return {
      frontMarkHtml: blossom,
      brandLabel: "OpenAI Codex",
      minimalHeroUrl: "assets/agents/codex.png",
    };
  }
  if (memberKey === "agy") {
    return {
      frontMarkHtml: `<span class="mcard-ag-mark"><img src="assets/agents/antigravity-mark.svg" alt="Antigravity" draggable="false" /></span>`,
      brandLabel: "Google Antigravity",
      minimalHeroUrl: "assets/agents/antigravity.webp",
    };
  }
  if (memberKey === "pi") {
    return {
      frontMarkHtml: `<img src="assets/agents/pi.webp" alt="Pi" draggable="false" style="border-radius:1cqw;" />`,
      brandLabel: "Pi Harness",
      minimalHeroUrl: "assets/agents/pi.webp",
    };
  }
  if (memberKey === "omp") {
    return {
      frontMarkHtml: `<img src="assets/agents/omp.png" alt="OMP" draggable="false" style="border-radius:1cqw;" />`,
      brandLabel: "OMP Agent",
      minimalHeroUrl: "assets/agents/omp.png",
    };
  }
  if (memberKey === "claude") {
    return {
      frontMarkHtml: `<img src="assets/agents/claude.webp" alt="Claude" draggable="false" />`,
      brandLabel: "Claude Code",
      minimalHeroUrl: "assets/agents/claude.webp",
    };
  }
  if (memberKey === "dsh") {
    return {
      frontMarkHtml: `<img src="assets/agents/deepseek.webp" alt="DSH" draggable="false" />`,
      brandLabel: "DeepSeek Harness",
      minimalHeroUrl: "assets/agents/deepseek.webp",
    };
  }
  if (memberKey === "zcode") {
    return {
      frontMarkHtml: customIconUrl
        ? `<img src="${escapeHtml(customIconUrl)}" alt="" draggable="false" />`
        : `<span class="mcard-wordmark">GLM</span>`,
      brandLabel: "Zhipu GLM",
      minimalHeroUrl: customIconUrl || "",
    };
  }
  if (memberKey === "qwen") {
    return {
      frontMarkHtml: customIconUrl
        ? `<img src="${escapeHtml(customIconUrl)}" alt="" draggable="false" />`
        : `<span class="mcard-wordmark">Qwen</span>`,
      brandLabel: "Qwen Code",
      minimalHeroUrl: customIconUrl || "",
    };
  }

  const frontMarkHtml = customIconUrl
    ? `<img src="${escapeHtml(customIconUrl)}" alt="" draggable="false" style="border-radius:1cqw;" />`
    : `<span class="mcard-wordmark">${escapeHtml(String(title || agentType).slice(0, 2).toUpperCase())}</span>`;

  return {
    frontMarkHtml,
    brandLabel: title || agentType || "Agent",
    minimalHeroUrl: customIconUrl || "",
  };
}

/* ==========================================================================
   Build Real-Model-Synchronized Emblem Tile + Interactive Series Chips
   ========================================================================== */

function buildEmblemAndChips(memberKey, info, isLive) {
  const activeVal = info.currentValue;
  const activeLabel = info.currentLabel;
  const hasModel = Boolean(activeVal || activeLabel);

  const uniqueOpts = [];
  for (const o of info.options || []) {
    if (o?.value && !uniqueOpts.some((x) => x.value === o.value)) uniqueOpts.push(o);
  }
  const maxChips = memberKey === "pi" || memberKey === "omp" ? 3 : 4;
  const activeIdx = uniqueOpts.findIndex((o) => o.value === activeVal);
  const visibleOpts =
    activeIdx >= maxChips
      ? [uniqueOpts[activeIdx], ...uniqueOpts.filter((_, i) => i !== activeIdx)].slice(0, maxChips)
      : uniqueOpts.slice(0, maxChips);

  const renderRealChips = (labelFn) =>
    visibleOpts.length
      ? visibleOpts
          .map((o) => {
            const isAct = o.value === activeVal;
            const label = o.label || o.value;
            return `<button type="button" class="mcard-chip-btn ${isAct ? "is-active" : ""}" data-model-chip="${escapeHtml(o.value)}" title="${escapeHtml(`切换到 ${label}`)}">${labelFn(o, label)}</button>`;
          })
          .join("")
      : "";

  if (memberKey === "codex") {
    const resolved = hasModel ? resolveCodexCelestial(activeVal, activeLabel) : null;
    const chips = renderRealChips((o, label) => {
      const s = CODEX_SERIES.find((item) => item.regex.test(`${o.value} ${o.label}`));
      return s ? codexGlyphSvg(s.key) : escapeHtml(shortModelCode(label).chip);
    });

    const tileHtml = resolved
      ? `
      <div class="mcard-emblem-tile cdx-tile">
        <div class="mcard-tile-in">
          <span class="mcard-tile-tl">${escapeHtml(resolved.no)}</span>
          <span class="mcard-tile-tr">${escapeHtml(resolved.body)}</span>
          <div class="mcard-tile-center">
            ${resolved.isSeries ? codexGlyphSvg(resolved.key, "mcard-tile-svg") : `<span class="mcard-tile-sym" style="font-size:5.4cqw;">${escapeHtml(resolved.key)}</span>`}
          </div>
          <span class="mcard-tile-name">${escapeHtml(resolved.isSeries ? resolved.key : resolved.name)}</span>
          <span class="mcard-tile-line"></span>
        </div>
      </div>
    `
      : "";
    return {
      emblemKey: resolved ? `codex:${resolved.key}` : "codex:empty",
      cornerText: resolved ? `GPT · ${resolved.isSeries ? resolved.body : resolved.key}` : "OpenAI Codex",
      glow: resolved?.glow || "#9DB2FF",
      accent: resolved?.accent || "#4458D6",
      tileHtml,
      chipsHtml: chips,
    };
  }

  if (memberKey === "agy") {
    const resolved = hasModel ? resolveAgyElement(activeVal, activeLabel) : null;
    const chips = renderRealChips((o, label) => {
      const s = AGY_SERIES.find((item) => item.regex.test(`${o.value} ${o.label}`));
      return s ? escapeHtml(s.sym) : escapeHtml(shortModelCode(label).chip);
    });

    const tileHtml = resolved
      ? `
      <div class="mcard-emblem-tile agy-tile">
        <div class="mcard-tile-in">
          <span class="mcard-tile-tl">${escapeHtml(String(resolved.z))}</span>
          <span class="mcard-tile-tr">${escapeHtml(resolved.mass)}</span>
          <div class="mcard-tile-center"><span class="mcard-tile-sym">${escapeHtml(resolved.sym)}</span></div>
          <span class="mcard-tile-name">${escapeHtml(resolved.name)}</span>
          <span class="mcard-tile-line"></span>
        </div>
      </div>
    `
      : "";
    return {
      emblemKey: resolved ? `agy:${resolved.key}` : "agy:empty",
      cornerText: resolved
        ? resolved.isSeries
          ? `Gemini 4 · No.${String(resolved.z).padStart(3, "0")}`
          : `Antigravity · ${resolved.sym}`
        : "Google Antigravity",
      glow: resolved?.glow || "#4796E3",
      accent: "#0b57d0",
      tileHtml,
      chipsHtml: chips,
    };
  }

  if (memberKey === "pi" || memberKey === "omp") {
    const badge = hasModel ? resolveGenericTileBadge(activeVal, activeLabel) : null;
    const tileCls = memberKey === "pi" ? "pi-tile" : "omp-tile";
    const glowColor = memberKey === "pi" ? "#DFBA67" : badge?.glow || "#38BDF8";
    const chips = renderRealChips((_, label) => escapeHtml(shortModelCode(label).chip));

    const tileHtml = badge
      ? `
      <div class="mcard-emblem-tile ${tileCls}">
        <div class="mcard-tile-in">
          <span class="mcard-tile-tl">${escapeHtml(badge.tl)}</span>
          <span class="mcard-tile-tr">${escapeHtml(badge.tr)}</span>
          <div class="mcard-tile-center">
            ${badge.svgHtml || `<span class="mcard-tile-sym">${escapeHtml(badge.sym)}</span>`}
          </div>
          <span class="mcard-tile-name">${escapeHtml(isLive || badge.name !== "Standby" ? badge.name : "待连接")}</span>
          <span class="mcard-tile-line"></span>
        </div>
      </div>
    `
      : "";
    return {
      emblemKey: badge ? `${memberKey}:${badge.key}` : `${memberKey}:empty`,
      cornerText: memberKey === "pi" ? "Observatory" : "Prism Core",
      glow: glowColor,
      accent: memberKey === "pi" ? "#c99c47" : "#a78bfa",
      tileHtml,
      chipsHtml: chips,
    };
  }

  // Fallback for minimal / modal-only cards
  const chips = renderRealChips((_, label) => escapeHtml(shortModelCode(label).code));

  return {
    emblemKey: `${memberKey}:${activeVal}`,
    cornerText: activeLabel ? shortModelCode(activeLabel).code : "",
    glow: "#5ea0ff",
    accent: "#256ce0",
    tileHtml: "",
    chipsHtml: chips,
  };
}

/* ==========================================================================
   Mount Single-Sided 5:7 Interactive Card
   ========================================================================== */

export function mountAgentDeckCard(
  hostEl,
  {
    agentType,
    displayName,
    customIconUrl = "",
    mode = "deck",
    posterOverride = "",
    isSelected = true,
    isLive = false,
    snapshot = null,
    fallbackModel = "",
    quotaGroup = null,
    usage = null,
    onSelect = null,
    onSelectedClick = null,
    onSelectModel = null,
  } = {}
) {
  if (!hostEl) return null;
  const memberKey = mode === "modal"
    ? matchAgentGijinka(agentType)?.key || resolveDeckMemberKey(agentType)
    : resolveDeckMemberKey(agentType);
  const title = displayName || agentType;
  const marks = resolveOriginalMarks(memberKey, agentType, title, customIconUrl);
  const posterUrl = posterOverride || POSTER_BY_MEMBER[memberKey] || "";
  const sparkleUrl = paintSparkleCanvas(memberKey);
  const reducedMotion =
    typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches;

  let currentSelected = Boolean(isSelected);
  let currentLive = Boolean(isLive);
  let currentSnapshot = snapshot;
  let currentFallback = fallbackModel;
  let lastEmblemKey = "";

  const quotaMiniText = (() => {
    if (quotaGroup?.lowestPct != null) return `最低 ${quotaGroup.lowestPct.toFixed(0)}%`;
    if (memberKey === "pi" || memberKey === "omp") return "";
    const gijinka = matchAgentGijinka(memberKey);
    if (gijinka) {
      const provs = Array.isArray(usage?.providers) ? usage.providers : [];
      const u = provs.find((p) => gijinka.test(String(p.name || p.id || "")));
      if (u) return `${formatCompactNumber(u.calls)} 次`;
    }
    if (quotaGroup?.accounts?.length) return `${quotaGroup.accounts.length} 账号`;
    return "";
  })();

  const heroArtHtml = posterUrl
    ? `<img class="mcard-art-img" src="${escapeHtml(posterUrl)}" alt="${escapeHtml(title)}" draggable="false" />`
    : `
      <div class="mcard-minimal-hero">
        <div class="mcard-minimal-badge">
          ${
            marks.minimalHeroUrl
              ? `<img src="${escapeHtml(marks.minimalHeroUrl)}" alt="${escapeHtml(title)}" draggable="false" />`
              : `<span class="mcard-minimal-mono">${escapeHtml(String(title).slice(0, 2).toUpperCase())}</span>`
          }
        </div>
      </div>
    `;

  hostEl.innerHTML = `
    <div class="mcard-stage" data-mode="${escapeHtml(mode)}" data-member="${escapeHtml(memberKey)}">
      <div
        class="mcard-box"
        tabindex="0"
        role="button"
        aria-pressed="${currentSelected ? "true" : "false"}"
        aria-label="${escapeHtml(title)} 卡片"
      >
        <div class="mcard-shadow"></div>
        <div class="mcard-tilt">
          <div class="mcard-face mcard-front">
            <div class="mcard-art">
              ${heroArtHtml}
              <div class="mcard-layer mcard-art-shade"></div>
              <div class="mcard-layer mcard-foil"></div>
              <div class="mcard-layer mcard-sparkle" data-sparkle-front></div>
            </div>
            <div class="mcard-layer mcard-frame-foil"></div>
            <div class="mcard-layer mcard-sheen"></div>
            <div class="mcard-layer mcard-glare"></div>
          </div>

          <div class="mcard-float mcard-hdr">
            <div class="mcard-hdr-brand">${marks.frontMarkHtml}<span>${escapeHtml(marks.brandLabel)}</span></div>
            <div class="mcard-hdr-no" data-slot="corner"></div>
          </div>

          <div data-slot="emblem"></div>

          <div class="mcard-float mcard-panel">
            <div class="mcard-title-row">
              <span class="mcard-title">${escapeHtml(title)}</span>
              <span class="mcard-live-pill ${currentLive ? "is-live" : ""}" data-slot="live-pill"><i></i><span data-slot="live-text">${currentLive ? "已连接" : "待连接"}</span></span>
            </div>
            <div class="mcard-model-line" data-slot="front-model"></div>
            <div class="mcard-series-row">
              <div class="mcard-series-chips" data-slot="chips"></div>
              <span class="mcard-quota-mini">${escapeHtml(quotaMiniText)}</span>
            </div>
          </div>
        </div>
      </div>
    </div>
  `;

  const boxEl = hostEl.querySelector(".mcard-box");
  const frontSparkle = hostEl.querySelector("[data-sparkle-front]");
  if (sparkleUrl && frontSparkle) {
    frontSparkle.style.backgroundImage = `url(${sparkleUrl})`;
  }

  const physics = createCardPhysics(boxEl, reducedMotion);

  function renderDynamicData(animateTile = false) {
    const info = extractSnapshotModelInfo(currentSnapshot, currentFallback);
    const livePill = hostEl.querySelector('[data-slot="live-pill"]');
    const liveText = hostEl.querySelector('[data-slot="live-text"]');
    const cornerEl = hostEl.querySelector('[data-slot="corner"]');
    const frontModelEl = hostEl.querySelector('[data-slot="front-model"]');
    const emblemSlot = hostEl.querySelector('[data-slot="emblem"]');
    const chipsSlot = hostEl.querySelector('[data-slot="chips"]');

    const state = buildEmblemAndChips(memberKey, info, currentLive);
    boxEl.style.setProperty("--glow", state.glow);
    boxEl.style.setProperty("--accent", state.accent);

    if (livePill) livePill.classList.toggle("is-live", currentLive);
    if (liveText) liveText.textContent = currentLive ? "已连接" : "待连接";
    if (cornerEl) cornerEl.textContent = state.cornerText;

    if (frontModelEl) {
      const displayModel =
        info.currentLabel || (currentLive ? "已连接 · 默认模型" : "待连接 · 选择后自动读取");
      frontModelEl.innerHTML = `
        <span class="mcard-model-name" title="${escapeHtml(info.currentValue || displayModel)}">${escapeHtml(displayModel)}</span>
        ${info.tags.slice(0, 2).map((t) => `<span class="mcard-model-tag">${escapeHtml(t)}</span>`).join("")}
      `;
    }

    if (emblemSlot) {
      const changed = lastEmblemKey && lastEmblemKey !== state.emblemKey;
      emblemSlot.innerHTML = state.tileHtml;
      if (animateTile && changed) {
        const tile = emblemSlot.querySelector(".mcard-emblem-tile");
        tile?.classList.add("pop");
      }
      lastEmblemKey = state.emblemKey;
    }

    if (chipsSlot) {
      const emptyHint = currentLive ? "使用下方选择器配置模型" : "点击下方选择器连接并读取模型";
      chipsSlot.innerHTML = state.chipsHtml || `<span style="font-size:2.1cqw;opacity:0.65;">${emptyHint}</span>`;
      for (const chipBtn of chipsSlot.querySelectorAll("[data-model-chip]")) {
        chipBtn.addEventListener("pointerdown", (e) => e.stopPropagation());
        chipBtn.addEventListener("pointerup", (e) => e.stopPropagation());
        chipBtn.addEventListener("click", async (e) => {
          e.stopPropagation();
          if (!onSelectModel) return;
          const nextVal = chipBtn.dataset.modelChip;
          if (!nextVal || nextVal === info.currentValue) return;
          chipBtn.disabled = true;
          try {
            await onSelectModel(nextVal, info.configId, info.source);
          } catch (err) {
            if (document.contains(chipBtn)) {
              chipBtn.title = String(err?.message || err);
            }
          } finally {
            if (document.contains(chipBtn)) chipBtn.disabled = false;
          }
        });
      }
    }
  }

  renderDynamicData(false);

  const localPoint = (clientX, clientY) => {
    const r = boxEl.getBoundingClientRect();
    if (!r.width || !r.height) return [0.5, 0.5];
    return [(clientX - r.left) / r.width, (clientY - r.top) / r.height];
  };

  let downPos = null;
  let suppressNextClick = false;

  const onBoxMove = (e) => {
    if (!currentSelected && mode === "deck") return;
    const [nx, ny] = localPoint(e.clientX, e.clientY);
    const overChip = Boolean(e.target.closest("[data-model-chip]"));
    physics.hold(nx, ny, overChip ? 0.2 : 1);
  };

  const onBoxLeave = () => physics.release();

  const onBoxDown = (e) => {
    if (e.button !== 0 || e.target.closest("[data-model-chip]")) return;
    downPos = { x: e.clientX, y: e.clientY, t: performance.now() };
  };

  const activateCard = () => {
    if (mode === "deck" && !currentSelected) {
      onSelect?.(agentType);
    } else {
      onSelectedClick?.(agentType);
    }
  };

  const onBoxUp = (e) => {
    if (e.target.closest("[data-model-chip]")) {
      downPos = null;
      return;
    }
    const start = downPos;
    downPos = null;
    if (!start) return;
    if (Math.hypot(e.clientX - start.x, e.clientY - start.y) < 8 && performance.now() - start.t < 450) {
      suppressNextClick = true;
      window.setTimeout(() => {
        suppressNextClick = false;
      }, 0);
      activateCard();
    }
  };

  const onBoxClick = (e) => {
    if (suppressNextClick) {
      suppressNextClick = false;
      return;
    }
    if (e.target.closest("[data-model-chip]")) return;
    activateCard();
  };

  const onBoxKey = (e) => {
    if (e.target !== boxEl) return;
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      activateCard();
    }
  };

  boxEl.addEventListener("pointermove", onBoxMove);
  boxEl.addEventListener("pointerleave", onBoxLeave);
  boxEl.addEventListener("pointerdown", onBoxDown);
  boxEl.addEventListener("pointerup", onBoxUp);
  boxEl.addEventListener("click", onBoxClick);
  boxEl.addEventListener("keydown", onBoxKey);

  return {
    el: boxEl,
    setSelected(nextSelected) {
      currentSelected = Boolean(nextSelected);
      boxEl.setAttribute("aria-pressed", currentSelected ? "true" : "false");
      if (!currentSelected) physics.release();
    },
    updateSnapshot(nextSnap, nextLive, nextFallback = currentFallback) {
      currentSnapshot = nextSnap;
      if (nextLive !== undefined) currentLive = Boolean(nextLive);
      if (nextFallback !== undefined) currentFallback = nextFallback;
      renderDynamicData(true);
    },
    destroy() {
      boxEl.removeEventListener("pointermove", onBoxMove);
      boxEl.removeEventListener("pointerleave", onBoxLeave);
      boxEl.removeEventListener("pointerdown", onBoxDown);
      boxEl.removeEventListener("pointerup", onBoxUp);
      boxEl.removeEventListener("click", onBoxClick);
      boxEl.removeEventListener("keydown", onBoxKey);
      physics.destroy();
      hostEl.innerHTML = "";
    },
  };
}

/* ==========================================================================
   Modal Reveal (from Magpie provider cards — clean single-sided view)
   ========================================================================== */

export function openGijinkaCardModal({ initialKey, groups = [], usage = null, onStartChat }) {
  let activeKey = GIJINKA_ROSTER.some((r) => r.key === initialKey) ? initialKey : GIJINKA_ROSTER[0].key;
  const previousFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;

  const overlay = document.createElement("div");
  overlay.className = "mcard-overlay";
  overlay.setAttribute("role", "dialog");
  overlay.setAttribute("aria-modal", "true");
  overlay.tabIndex = -1;

  overlay.innerHTML = `
    <header class="mcard-top">
      <div class="mcard-brand"><span>HERDECK · 档案卡鉴赏</span></div>
      <div class="mcard-series" id="mcard-modal-series"></div>
    </header>
    <button type="button" class="mcard-close" id="mcard-modal-close" aria-label="关闭卡片" title="关闭 (Esc)">✕</button>
    <div id="mcard-modal-host" style="flex:1;width:100%;display:flex;flex-direction:column;align-items:center;justify-content:center;"></div>
    <div style="display:flex;gap:10px;z-index:2;margin-bottom:8px;">
      ${onStartChat ? `<button type="button" class="btn btn-primary" id="mcard-modal-start">前往新建会话</button>` : ""}
    </div>
    <div class="mcard-dock" role="group" aria-label="切换角色档案卡">
      ${GIJINKA_ROSTER.map(
        (r) => `
        <button type="button" class="mcard-dock-btn ${r.key === activeKey ? "is-active" : ""}" data-mcard-dock="${r.key}">
          <span>${escapeHtml(r.code)}</span>
          <span>${escapeHtml(r.title)}</span>
        </button>
      `
      ).join("")}
    </div>
  `;

  document.body.appendChild(overlay);
  requestAnimationFrame(() => overlay.setAttribute("data-state", "open"));

  const modalHost = overlay.querySelector("#mcard-modal-host");
  const seriesEl = overlay.querySelector("#mcard-modal-series");
  const startBtn = overlay.querySelector("#mcard-modal-start");
  let mounted = null;

  function renderActive() {
    if (mounted) {
      mounted.destroy();
      mounted = null;
    }
    const roster = GIJINKA_ROSTER.find((r) => r.key === activeKey) || GIJINKA_ROSTER[0];
    const grp = groups.find((g) => roster.test(String(g.provider || ""))) || null;
    overlay.setAttribute("data-member", roster.key);
    seriesEl.textContent = `${roster.house} · No. ${roster.code}`;

    for (const btn of overlay.querySelectorAll("[data-mcard-dock]")) {
      btn.classList.toggle("is-active", btn.dataset.mcardDock === activeKey);
    }

    mounted = mountAgentDeckCard(modalHost, {
      agentType: roster.agentType,
      displayName: roster.title,
      posterOverride: roster.img,
      mode: "modal",
      isSelected: true,
      isLive: false,
      quotaGroup: grp,
      usage,
    });
  }

  function close() {
    if (mounted) {
      mounted.destroy();
      mounted = null;
    }
    document.removeEventListener("keydown", onEsc, true);
    overlay.setAttribute("data-state", "closing");
    window.setTimeout(() => overlay.remove(), 220);
    if (previousFocus && document.contains(previousFocus)) {
      previousFocus.focus({ preventScroll: true });
    }
  }

  function onEsc(e) {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      close();
    }
  }

  startBtn?.addEventListener("click", () => {
    const roster = GIJINKA_ROSTER.find((r) => r.key === activeKey) || GIJINKA_ROSTER[0];
    close();
    onStartChat?.(roster.agentType, roster);
  });
  overlay.querySelector("#mcard-modal-close")?.addEventListener("click", close);
  overlay.addEventListener("click", (e) => {
    if (e.target === overlay || e.target === modalHost) close();
  });
  for (const btn of overlay.querySelectorAll("[data-mcard-dock]")) {
    btn.addEventListener("click", () => {
      if (btn.dataset.mcardDock === activeKey) return;
      activeKey = btn.dataset.mcardDock;
      renderActive();
    });
  }

  document.addEventListener("keydown", onEsc, true);
  renderActive();
  overlay.focus({ preventScroll: true });

  return { close };
}
