# MCP 目录上架材料包

> 用途：把 Loong Recall 递交到 MCP 生态目录，获取「用户在主动搜索」的精准曝光。
> 更新：2026-12-14
> 维护：每次发版后核对「版本号」「工具数量」「MCP 端点」三项。

---

## 一、先决条件（提交前必须确认）

| 项 | 要求 | 当前状态 |
|---|---|---|
| 仓库公开可访问 | 无需登录即可 clone | ✅ github.com/zhibaiYingChuan/LRC |
| README 含 MCP 配置段 | 用户能照着配起来 | ✅ `README.md:113-137` |
| 有可下载的发行版 | 至少一个平台的预编译包 | 需确认 Releases 是否含 CLI 二进制 |
| LICENSE 明确 | 目录站会读 | ✅ 根 `LICENSE` = Apache License 2.0（全仓统一） |
| 有截图或图标 | 目录站列表页需要 | 待确认（见第五节） |

---

## 二、通用字段（所有平台复用）

**Display name**

```
Loong Recall
```

**Tagline（≤ 60 字符，英文）**

```
Local memory layer for AI coding tools. No cloud.
```

**Short description（≤ 160 字符，英文）**

```
A local-first memory layer for Claude Code, Cursor and other MCP clients. Remembers code, decisions and context across sessions. Zero cloud dependency.
```

**Short description（≤ 60 字，中文）**

```
面向 AI 编程工具的本地记忆层。跨会话记住代码、约定与决策，不依赖云。
```

**Long description（英文，约 90 词）**

```
Loong Recall gives AI coding tools a persistent memory that stays on your machine.

It stores four kinds of memory — project facts, preferences, decisions, and code
context — and recalls them through hybrid retrieval: semantic search fused with
BM25 and an association graph built from events rather than similarity.

Because memories carry an event_id, items that happened together stay linked even
when their text is unrelated. That is what similarity search alone cannot produce.

Everything lives in a local data directory. No API key, no account, no telemetry.
The MCP server listens on http://127.0.0.1:3099/mcp and exposes 18 tools.
```

**Category**

```
Knowledge & Memory   （备选：Developer Tools）
```

**Tags**

```
memory, mcp, local-first, privacy, rust, claude-code, cursor, knowledge-graph, rag, context-engineering
```

**Links**

```
GitHub      https://github.com/zhibaiYingChuan/LRC
Website     https://sfang.cc/longyi
Docs        https://sfang.cc/docs/longyi
Benchmarks  https://github.com/zhibaiYingChuan/LRC/blob/main/BENCHMARKS.md
```

---

## 三、MCP 配置（用户最关心的部分）

**HTTP 直连（支持 remote 的客户端）**

```json
{
  "mcpServers": {
    "loong-recall": {
      "url": "http://127.0.0.1:3099/mcp"
    }
  }
}
```

**stdio 桥接（多数客户端只认 stdio，必须给这个）**

```json
{
  "mcpServers": {
    "loong-recall": {
      "command": "npx",
      "args": ["-y", "mcp-remote", "http://127.0.0.1:3099/mcp"]
    }
  }
}
```

**Docker**

```bash
docker run -d -p 3099:3099 -v lrc-data:/app/data loong-recall
```

> ★ 多数目录站的用户装的是 stdio 型 server。**必须把第二条写进提交材料的正文**，
> 否则用户配不上，装上也会卸。

---

## 四、提交地址与字段对照

| 平台 | 地址 | 提交方式 | 需要账号 | 需要的字段 |
|---|---|---|---|---|
| **mcp.so** | https://mcp.so/submit | 表单 | GitHub 登录 | name / url / description / tags / 配置示例 |
| **PulseMCP** | https://www.pulsemcp.com/submit | 表单 | 邮箱即可 | name / url / description / category |
| **Glama** | https://glama.ai/mcp/servers | GitHub 登录后自动索引 | GitHub | 无需手填，靠仓库 README 结构 |
| **Smithery** | https://smithery.ai | CLI `smithery publish` | GitHub + npm | 需 `smithery.yaml`（见下方说明） |
| **awesome-mcp-servers** | https://github.com/punkpeye/awesome-mcp-servers | PR | GitHub | 一行，需按分类字母序插入 |
| **MCP Registry（官方）** | https://github.com/modelcontextprotocol/registry | `server.json` + CLI | GitHub | 需 `server.json` 在仓库根目录 |

**Smithery 的例外说明**

Smithery 主要面向「能由它自己拉起的 stdio / 容器进程」。Loong Recall 是常驻 HTTP 服务，
不是 stdio server，直接上架需要额外做一层包装。**建议先跳过 Smithery**，
优先做 mcp.so / PulseMCP / Glama 三个，覆盖的搜索量更大。

---

## 五、仍需补齐的两项

**① 图标与截图**

目录站列表页需要 256×256 图标与至少 1 张界面截图。仓库内 `.screenshots/` 已有素材，
需要挑一张能体现「MCP 工具列表」或「recall 返回结果」的图，导出为 1200×750。

**② 发行版确认**

若 Releases 里只有桌面安装包、没有独立 CLI 二进制，则 Linux/macOS 用户无法快速试用，
会在目录站评论区被指出。建议确认 `lrc-vX.Y.Z-{windows,macos,linux}` 三平台产物是否齐全。

---

## 六、提交后的验证动作

提交完成 7 天后，检查三项：

1. 目录站页面是否已收录（搜 `site:mcp.so loong-recall`）
2. 来自目录站的引荐访问（`/api/admin/traffic` 里 ref 字段）
3. GitHub star 与 clone 数变化

若 7 天内引荐访问为 0，说明「上架」不等于「有人看」，需要改的是描述与分类，而不是继续铺更多目录。
