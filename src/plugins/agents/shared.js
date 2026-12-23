// Shared lightweight factory for built-in local agent plugins.
// These plugins do not declare "view", so they appear in the plugin manager
// for enable/disable, settings and capability inspection without adding extra
// icons to the left navigation rail.

export const BUILTIN_AGENT_KEYS = Object.freeze(["claude", "codex", "pi", "omp", "agy", "dsh"]);

export function agentPluginId(key) {
  return `agent-${key}`;
}

export function agentServiceName(key) {
  return `agent:${key}`;
}

export function normalizeAgentPermission(def, value) {
  const list = Array.isArray(def?.permissions) ? def.permissions : [];
  if (!list.length) return "inherit";
  const matched = list.find((item) => item.value === value);
  return matched ? matched.value : list[0].value;
}

function summarizeSettings(def, settings) {
  const parts = [];
  const mode = String(settings?.permission_mode || "").trim();
  const thinking = String(settings?.default_thinking || "").trim();
  const cliPath = String(settings?.cli_path || "").trim();
  if (mode) parts.push(`权限 ${mode}`);
  if (thinking) parts.push(`思考 ${thinking}`);
  if (cliPath) parts.push("自定义路径");
  if (!parts.length) {
    if (def.thinkingEmbedded) return "已就绪 · 思考档位随模型";
    if (def.thinkingLevels?.length) return `已就绪 · ${def.permissions.length} 种权限 / ${def.thinkingLevels.length} 档思考`;
    return `已就绪 · ${def.permissions.length} 种权限`;
  }
  return parts.join(" · ");
}

export function buildAgentManifest(def) {
  const permHints = (def.permissions || []).map((p) => p.value).join(" / ");
  const thinkPlaceholder = def.thinkingEmbedded
    ? "思考强度由模型 ID 决定，留空即可"
    : def.thinkingLevels?.length
      ? `留空跟随模型（可选：${def.thinkingLevels.join(" / ")}）`
      : "留空跟随 CLI 默认";
  return {
    id: agentPluginId(def.key),
    name: def.name,
    version: "1.0.0",
    apiVersion: 1,
    author: "Herdeck",
    category: "本地代理",
    icon: def.icon || "blocks",
    accent: def.accent || "blue",
    description: def.description,
    permissions: ["settings", "commands", "services", "native"],
    commands: ["capabilities"],
    services: [agentServiceName(def.key)],
    fields: [
      {
        key: "permission_mode",
        label: "默认权限模式",
        type: "text",
        default: "",
        placeholder: permHints ? `留空跟随 CLI（可选：${permHints}）` : "留空跟随 CLI",
      },
      {
        key: "default_thinking",
        label: "默认思考等级",
        type: "text",
        default: "",
        placeholder: thinkPlaceholder,
      },
      {
        key: "cli_path",
        label: "CLI 可执行文件路径",
        type: "text",
        default: "",
        placeholder: def.cliPlaceholder || `留空自动探测 ${def.key}`,
      },
      {
        key: "allowed_tools",
        label: "允许的工具",
        type: "text",
        default: "",
        placeholder: "逗号分隔的工具白名单，留空使用默认",
      },
      {
        key: "disallowed_tools",
        label: "禁用的工具",
        type: "text",
        default: "",
        placeholder: "逗号分隔的工具黑名单，留空不限制",
      },
      {
        key: "extra_args",
        label: "额外启动参数",
        type: "text",
        default: "",
        placeholder: "追加到 CLI 的额外参数，留空不追加",
      },
    ],
  };
}

function mergeCapabilities(def, remote) {
  if (!remote || typeof remote !== "object") return def;
  const permissions = Array.isArray(remote.permissions) && remote.permissions.length
    ? remote.permissions.map((p) => {
        if (typeof p === "string") {
          const fallback = def.permissions.find((item) => item.value === p);
          return fallback || { value: p, label: p, hint: "", danger: false };
        }
        const fallback = def.permissions.find((item) => item.value === p.value);
        return {
          value: String(p.value),
          label: String(p.label || fallback?.label || p.value),
          hint: String(p.hint ?? fallback?.hint ?? ""),
          danger: Boolean(p.danger ?? fallback?.danger ?? false),
          ...(p.confirmMessage || fallback?.confirmMessage
            ? { confirmMessage: String(p.confirmMessage || fallback.confirmMessage) }
            : {}),
        };
      })
    : def.permissions;
  const rawLevels = remote.thinkingLevels ?? remote.thinking_levels;
  const thinkingLevels = Array.isArray(rawLevels)
    ? [...new Set(rawLevels.filter(Boolean).map(String))]
    : def.thinkingLevels || [];
  return {
    ...def,
    permissions,
    thinkingLevels,
    thinkingEmbedded: Boolean(remote.thinkingEmbedded ?? remote.thinking_embedded ?? def.thinkingEmbedded),
    supportsApprovals: Boolean(remote.supportsApprovals ?? remote.supports_approvals ?? def.supportsApprovals),
    supportsStreaming: Boolean(remote.supportsStreaming ?? remote.supports_streaming ?? def.supportsStreaming),
    defaultPermission: remote.defaultPermission ?? remote.default_permission ?? def.defaultPermission ?? "",
    defaultThinking: remote.defaultThinking ?? remote.default_thinking ?? def.defaultThinking ?? "",
  };
}

export function buildAgentDescriptor(def, getSettings) {
  return {
    key: def.key,
    pluginId: agentPluginId(def.key),
    name: def.name,
    aliases: [...(def.aliases || [])],
    permissions: (def.permissions || []).map((p) => ({ ...p })),
    thinkingLevels: [...(def.thinkingLevels || [])],
    thinkingEmbedded: Boolean(def.thinkingEmbedded),
    supportsApprovals: Boolean(def.supportsApprovals),
    supportsStreaming: Boolean(def.supportsStreaming),
    defaultPermission: def.defaultPermission ?? "",
    defaultThinking: def.defaultThinking ?? "",
    getSettings,
  };
}

export function createAgentPlugin(def) {
  return {
    activate(ctx) {
      let current = def;
      const getSettings = () => ctx.settings.get();
      const build = () => buildAgentDescriptor(current, getSettings);
      const serviceKey = agentServiceName(def.key);

      let unregister = ctx.services.provide(serviceKey, build());
      const publish = () => {
        unregister();
        unregister = ctx.services.provide(serviceKey, build());
        ctx.status("active", summarizeSettings(current, getSettings()));
        ctx.changed();
      };

      // Do not invoke native "capabilities" eagerly on startup so plugin reload
      // stays side-effect free. Users or callers can query it explicitly.
      ctx.commands.register("capabilities", `查询 ${def.name} 能力清单`, async () => {
        const result = await ctx.call("capabilities");
        current = mergeCapabilities(def, result);
        publish();
        return result ?? build();
      });

      ctx.settings.onChange(() => {
        ctx.status("active", summarizeSettings(current, getSettings()));
        ctx.changed();
      });

      ctx.status("active", summarizeSettings(current, getSettings()));
    },
  };
}

export function createAgentPreview(def) {
  return function preview(cmd, args = {}) {
    if (cmd === "capabilities") {
      return {
        key: def.key,
        pluginId: agentPluginId(def.key),
        name: def.name,
        aliases: [...(def.aliases || [])],
        permissions: (def.permissions || []).map((p) => ({ ...p })),
        thinkingLevels: [...(def.thinkingLevels || [])],
        thinkingEmbedded: Boolean(def.thinkingEmbedded),
        supportsApprovals: Boolean(def.supportsApprovals),
        supportsStreaming: Boolean(def.supportsStreaming),
        defaultPermission: args.permission_mode || def.defaultPermission || "inherit",
        defaultThinking: args.default_thinking || def.defaultThinking || "",
        settings: { ...args },
      };
    }
    throw Error("预览不支持此命令");
  };
}
