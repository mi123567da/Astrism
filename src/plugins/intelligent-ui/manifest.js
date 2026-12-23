export default {
  id: "intelligent-ui",
  name: "Intelligent UI",
  version: "1.0.0",
  apiVersion: 1,
  author: "Herdeck",
  category: "界面渲染",
  icon: "blocks",
  accent: "violet",
  description:
    "将声明式组件标签与 ui-spec JSON 围栏块编译为受白名单约束的原生界面，在对话流中安全渲染卡片、指标、表格、表单、进度条与 SVG 图表。",
  permissions: ["settings", "commands", "services", "copy"],
  services: ["intelligentUi"],
  fields: [
    {
      key: "enableInChat",
      label: "在 Herdr 对话流中启用 (true/false)",
      type: "text",
      default: "true",
      placeholder: "true 或 false",
    },
    {
      key: "allowJsonFence",
      label: "允许 ui-spec JSON 围栏 (true/false)",
      type: "text",
      default: "true",
      placeholder: "true 或 false",
    },
  ],
};
