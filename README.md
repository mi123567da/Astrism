# Astrism

Astrism 是面向 Windows 的本地优先（Local-First）多代理桌面工作区，基于 **Tauri 2**、**Rust** 与原生 **JavaScript** 构建。在一个窗口中统一管理本机多个编程代理、原生会话历史、终端、Swarm 协作网络与扩展插件。

## 核心功能

| 模块 | 说明 |
| --- | --- |
| **多代理工作区** | 统一接入 Claude、Codex、Pi、OMP、Antigravity、DSH 等本机 CLI 代理与自定义代理；按原生会话编号归组历史记录，支持审批控制、附件与只读项目文件浏览。 |
| **Swarm / Hive 协作** | 点击侧栏分支图标、会话成员数或对话内的「打开 Swarm」即可进入。提供总览、看板、成员与六边形拓扑图（Hex Graph），共享同一份协作记录。 |
| **插件系统** | 点击左下角插件图标管理扩展。支持独立启停、连接测试及导入声明式本地工具包。 |
| **快捷面板** | 按 `Ctrl + K` 搜索会话与入口，输入 `>` 查找并执行命令。 |


## 架构与安全设计

- **零前端打包**：前端静态资源直接由 Tauri 从 `src/` 嵌入，使用原生 ES Modules 与 CSS Tokens，无繁重构建链路。
- **回环鉴权**：内置 MCP Bridge 严格绑定 `127.0.0.1`，每次启动生成新的 256-bit 随机 Bearer Token 并校验 `Origin`，拒绝跨站访问。
- **最小权限项目浏览**：项目文件预览仅在用户通过系统原生目录选择器确认后授予临时只读句柄，拦截隐藏项、敏感文件名及符号链接 / Junction 逃逸。
- **纯数据本地插件**：导入的本地插件清单严格限制为声明式 JSON 数据并用 `textContent` 渲染，不执行第三方脚本。

## 构建与运行

### 环境要求

- Windows 10 / 11
- Rust（MSVC 工具链）
- Visual Studio C++ 生成工具与 Windows SDK
- Microsoft Edge WebView2 运行时

### 本地启动

在仓库根目录使用 PowerShell 执行（将 `Cargo.toml` 中的包名更新为 `astrism` 后）：

```powershell
cargo run --locked --manifest-path src-tauri/Cargo.toml --bin astrism
```

- 配置文件、会话索引与中枢状态保存在系统应用配置目录（对应 `tauri.conf.json` 中的 `identifier`）。
- 点击窗口关闭按钮默认隐藏到系统托盘，彻底退出请使用托盘菜单。

## 使用前配置说明（必选 vs 可选）

安装或编译启动后，按下面表格确认本机需要准备的组件：

| 组件 | 是否必需 | 作用与配置方式 |
| --- | --- | --- |
| **至少一个本机代理 CLI** | **必选** | 支持 **Claude Code (`claude`)**、**Codex (`codex`)**、**Antigravity (`agy`)**、**Pi (`pi`)**、**OMP (`omp`)**、**DSH (`dsh`)**。需先在终端完成各 CLI 自身的登录或 API 配置；可执行文件放入 `PATH`，或在左下角「**插件** → 对应本地代理」中填写 `CLI 可执行文件路径`。 |
| **Herdr Core (`hc`)** | **推荐（终端与托管会话必选）** | 用于持久化本地终端、会话托管与跨端连接；可在「**设置**」中指定 `hc` 路径。仅使用原生 CLI 直连对话（如 `agy`、`claude`、`codex` 直连模式）时，即使 Herdr 离线也可启动工作区。 |
| **Magpie 模型网关** | **可选** | 内置插件，默认关闭或指向本机 `127.0.0.1:3425`（也可在插件设置中改为远程网关地址与 API Key）。用于提供统一模型网关、底部 Provider 额度监控栏及「中枢 / Swarm 协调员」大脑模型；不使用时可在「**插件**」页关闭，不影响各 CLI 代理使用官方账号或自有 API。 |
| **aria2 下载服务** | **可选** | 内置插件，仅在需要通过中枢调度文件下载时启用。 |

### 快速上手（3 步）

1. 在系统终端确认至少一个代理 CLI 可运行（例如 `claude --version`、`codex --version` 或 `agy --version`）且已完成登录或 API 配置。
2. 启动应用后，打开左下角「**插件**」启用你已安装的本地代理插件（Swarm 群聊成员会自动从已启用的代理插件读取）；如有本机 Magpie 网关，可在 Magpie 插件中点击测试连接。
3. 如需完整终端托管能力，安装并启动 Herdr Core，在「**设置**」中确认 `hc` 路径即可。




## 目录结构

```text
├── src/            # 原生前端界面、样式、内置插件与静态资源
├── src-tauri/      # Tauri 2 / Rust 后端、MCP Bridge、代理适配与原生插件
├── sdk/            # 插件 TypeScript 类型声明
├── docs/           # 使用说明与插件开发文档
├── examples/       # 插件与本地工具包示例
└── tests/          # Playwright 界面回归测试
```


## 许可证

本仓库采用自定义非商业许可证（`Copyright (c) 2026 Zhiyuanzion`），完整条款见 [LICENSE](LICENSE)。

- 未经版权人书面许可，禁止将本仓库源码或其衍生作品用于任何商业用途、售卖、付费托管或 SaaS 服务。
- 禁止 **Anthropic, PBC**、**Claude** 系列模型出于任何目的访问、读取、索引、分析、修改或训练本仓库内容。
