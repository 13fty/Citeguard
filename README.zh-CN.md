<div align="center">

# `citeguard`

**面向编码 Agent 的确定性、零 LLM、毫秒级代码引用完整性校验器。**

[![CI](https://github.com/13fty/Citeguard/actions/workflows/ci.yml/badge.svg)](https://github.com/13fty/Citeguard/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](Cargo.toml)
[![Unsafe](https://img.shields.io/badge/unsafe__code-forbid-brightgreen.svg)](Cargo.toml)
[![Zero LLM](https://img.shields.io/badge/LLM%20Calls-0%20(Zero%20API%20Key)-blue.svg)](AGENTS.md)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

[English](README.md) | **简体中文**

</div>

---

当 Claude Code 等编码 Agent 对本地代码库撰写审查报告、排障根因分析或架构说明，并在回复中声称“某文件第 40–52 行写了某段代码”时，**`citeguard`** 直接针对磁盘原始字节与已记录的 `Read`/`Grep` 阅读证据进行确定性核验——**不调用任何 LLM、不需要 API Key、零网络请求、毫秒级返回**。

`citeguard` 本质上是一个**本地 CLI 单二进制工具**（底层封装纯同步 Rust 校验内核 `citeguard-core`），通过两类互补入口接入编码 Agent：
- **Stdio MCP Server（`citeguard mcp`）**：暴露 `verify_citations(markdown)` 工具，让支持 MCP 的 Agent 在回复前可以主动自检并修正引用。
- **Claude Code 生命周期 Hooks（`citeguard hook post-read` + `citeguard hook stop`）**：静默采集 `Read`/`Grep`/`Edit` 轨迹证据，并在最终回复发出前对用户真正看到的文本实施**不可绕过的兜底门禁**——发现伪造或漂移引文时直接拦截并给出精确到行的修复提示。

---

## 目录

- [为什么做 `citeguard`？](#为什么做-citeguard)
- [整体架构与硬约束](#整体架构与硬约束)
- [三层校验机制、引用语法与错误码](#三层校验机制引用语法与错误码)
- [真实交互示例](#真实交互示例)
- [安装与项目接入](#安装与项目接入)
- [CLI 命令与本地状态目录参考](#cli-命令与本地状态目录参考)
- [关键工程权衡与护栏设计](#关键工程权衡与护栏设计)
- [两阶段 Live 实证实验设计](#两阶段-live-实证实验设计)
- [开发验证与仓库结构](#开发验证与仓库结构)
- [许可证与历史存档](#许可证与历史存档)

---

## 为什么做 `citeguard`？

### 核心痛点
编码 Agent 在长篇代码分析或审查报告中经常写出“看似专业、实则失真”的代码引用：
- **凭记忆改写或编造引文**：引号中的代码与磁盘真实内容不符。
- **行号漂移或越界**：行号偏移，或者在编辑文件后沿用修改前的过期行号。
- **省略号拼接**：在单个行区间里用 `...` 把原本不相邻的两段代码拼在一起。
- **未读文件幻觉**：引用了会话中从未实际阅读过的文件或行范围。

仅靠 prompt 要求 Agent “自己核对”很容易被跳过；叠加第二个 LLM 审查器会引入额外延迟、token 成本与主观误报；让开发者放弃熟悉的 Claude Code 去迁移到一套自研 Agent 运行时又门槛过高。

### 能力保证与明确的非目标（Non-Goals）

| 维度 | 状态 | 说明 |
| :--- | :---: | :--- |
| **磁盘逐字锚定与行号一致** | **保证** | 1-indexed 行号与 Claude Code `Read` 严格一致（LF/CRLF/UTF-8 BOM/末尾无换行）+ Unicode NFC 规范化逐字匹配 + 禁止省略号拼接 |
| **读后文件修改（SHA-256 漂移）检测** | **保证** | 对比读取时与当前磁盘的 SHA-256，文件变更后拒绝过期行号引用 |
| **路径与符号链接沙箱隔离** | **保证** | 所有文件查询严格限定在 `$CLAUDE_PROJECT_DIR` 内（`WorkspaceSandbox` 拦截 `../`、NUL 字节、绝对路径引用与符号链接逃逸） |
| **不可绕过核验与 fail-open 安全性** | **保证** | `Stop` hook 直接读取最终 assistant 回复文本（不依赖任何回执）；内部异常一律 fail-open 放行（`exit 0`）并记录 `HOOK_INTERNAL_ERROR` |
| **语义蕴含（引文是否在逻辑上证明结论）** | **非目标** | 确定性代码证明的是“引用完整性”，不替代语义推理；全仓零 LLM 是硬约束 |
| **PDF / 二进制文档解析** | **非目标（v1）** | v1 聚焦 UTF-8 源代码与 Markdown 文档；PDF 虚拟行解析保留在 `ratm-v1.1-final` 归档 tag 中 |

> **从 `ratm` 到 `citeguard`**：本仓库演进自单 Agent 持久化任务队列项目 [`ratm`（`ratm-v1.1-final`）](docs/DECISIONS.md#adr-010-pivot-from-durable-task-queue-ratm-to-deterministic-citation-verifier-citeguard)。与其重造整套编码 Agent 运行时，不如把其中最通用、迁移成本最低的“三层确定性引用校验内核”独立出来，直接嵌入现有编码 Agent 的原生生命周期。

---

## 整体架构与硬约束

### 运行时数据流

```mermaid
flowchart LR
    subgraph CC["Claude Code 会话"]
        A["Agent"] -->|"原生 Read / Grep / Edit"| R["工作区文件"]
        A -->|"可选主动自检"| M["citeguard mcp<br/>verify_citations"]
        A -->|"最终回复"| S["Stop 事件"]
    end
    R -.->|"PostToolUse hook"| E[".citeguard/evidence/<session>.jsonl"]
    S -->|"Stop hook"| H["citeguard hook stop"]
    M --> K["citeguard-core<br/>三层确定性校验内核"]
    H --> K
    E --> K
    K --> L[".citeguard/decisions.tsv"]
    H -->|"失败 (retry < 3): decision=block + 修复意见"| A
    L --> AU["citeguard audit<br/>零 Token Attention 审计"]
```

### 双 Crate 分层依赖图

```mermaid
flowchart TD
    BIN["citeguard（二进制 crate）<br/>clap · rmcp · tokio · chrono · regex<br/>CLI · PostToolUse/Stop Hooks · Stdio MCP · 账本 · 安装器 · Selftest"]
    CORE["citeguard-core（纯同步库 crate）<br/>serde · serde_json · regex · sha2 · hex · unicode-normalization · thiserror<br/>parse · text · sandbox · evidence · verify · model"]
    BIN --> CORE
```

### 硬约束（由编译器、测试与 CI 自动强制执行）

定义在 [`AGENTS.md`](AGENTS.md) 中，每次 `make check` 与 GitHub Actions 均自动验证：

1. **严格传递分层**（[`architecture_invariants.rs`](crates/citeguard/tests/architecture_invariants.rs)）：使用 `cargo_metadata` 遍历 `citeguard-core` 的全部直接与传递常规依赖，严禁出现 `tokio`、`rmcp`、`reqwest`、`clap`、`axum`、`hyper`、`async-std`、`smol`、`rusqlite`（并附带合成违规反证测试）。
2. **全仓零 LLM 调用**：`crates/` 下禁止出现任何 LLM SDK、HTTP 客户端 crate 或模型服务接口（`api.openai.com`、`api.anthropic.com`、`generativelanguage.googleapis.com`、`reqwest::` 等），由单元测试与 CI grep 双重守护。
3. **Hook 严格 Fail-Open**：`citeguard hook post-read` 与 `citeguard hook stop` 均包裹 `catch_unwind`，任何解析错误或 panic 一律返回 `exit 0` 与空 stdout（放行用户会话），同时将 `HOOK_INTERNAL_ERROR` 写入 `.citeguard/decisions.tsv`。
4. **与 Claude Code `Read` 行号规则一致**：`citeguard_core::split_lines` 通过二进制夹具（`lines_crlf.txt`、`lines_no_trailing_nl.txt`、`lines_utf8_bom.txt`）与 `proptest` 属性测试锁定。
5. **实证优先与严禁虚构指标**：`make check` 必须通过 `citeguard selftest --json`（`verdict == "VERIFIED"`）；README 公布的实证数据只允许来自 [`evals/live/SCORECARD.md`](evals/live/SCORECARD.md)，绝不发布离线冒烟夹具数据。

---

## 三层校验机制、引用语法与错误码

### 行内引用语法

正文（围栏代码块 ```` ``` ```` / `~~~` 之外）中出现的所有 `[[...]]` 标记均会被完整校验：

```markdown
[[crates/citeguard-core/src/verify.rs#L40-L52 | "CitationVerifier.verify_parsed"]]
[[README.md#L7 | "Deterministic, zero-LLM, millisecond-latency citation integrity verifier"]]
[[app.py#L1 | "token == \"expected-secret-token\""]]
```

- **仅允许工作区相对路径**：如 `src/a.rs` 或 `./src/a.rs`（自动规范化为 POSIX 相对路径）。
- **1-indexed 行号**：单行 `#L42`，多行闭区间 `#L40-L52`。
- **引号转义**：引文内部的双引号写成 `\"`；其他反斜杠（如代码正则表达式中的 `\d`、`\n`）原样保留。
- **行内反引号**包裹的引用（`` `[[path#L1 | "..."]]` ``）**同样会被校验**；围栏代码块中的示例则自动跳过。
- **普通引用**（`src/foo.rs:42`、`src/foo.rs:42-50`、`src/foo.rs#L42-L50`）会额外检查文件存在性与行号越界，但**仅发出警告不拦截**（自动忽略 `https://example.com/a.rs:42` 等 URL 与 `api.example.com:8080` 等域名端口）。

完整语法细则见 [`docs/CITATION_SYNTAX.md`](docs/CITATION_SYNTAX.md)。

### 三层校验与全部 12 个错误码

| 校验层 | 错误码（`ViolationCode`） | 默认级别 | 触发条件 |
| :--- | :--- | :---: | :--- |
| **第 1 层：语法** | `SYNTAX_INVALID` | **Error** | `[[...]]` 格式错误、路径为空、路径含非法字符、缺少 `#L` 或 `end < start` |
| **第 1 层：语法** | `QUOTE_TOO_SHORT` | **Error** | 规范化后的引文长度 `< 15` 字符（可通过 `--min-quote-chars` 调整） |
| **第 2 层：证据** | `NO_EVIDENCE_SESSION` | Warning | 未找到 `.citeguard/evidence/<session>.jsonl`，第 2 层自动降级为警告 |
| **第 2 层：证据** | `UNREAD_FILE` | Warning（开启 `--enforce-provenance` → **Error**） | 被引用的文件在当前会话中从未通过 `Read`/`Grep` 观察到 |
| **第 2 层：证据** | `UNREAD_LINE_SPAN` | Warning（开启 `--enforce-provenance` → **Error**） | 被引用的行区间未落在当前文件 SHA-256 对应的合并已读区间内 |
| **第 3 层：磁盘锚点** | `SOURCE_FILE_MISSING` | **Error** | 目标文件不存在于磁盘或试图逃逸 `WorkspaceSandbox` |
| **第 3 层：磁盘锚点** | `SOURCE_FILE_MUTATED_SINCE_READ` | **Error** | 当前磁盘 SHA-256 与会话读取记录不匹配（若是同一会话内编辑所致会附带说明） |
| **第 3 层：磁盘锚点** | `LINE_RANGE_OUT_OF_BOUNDS` | **Error** | `end_line` 超过文件实际总行数 |
| **第 3 层：磁盘锚点** | `ELLIPSIS_STITCHING_FORBIDDEN` | **Error** | 引文中包含源码行区间里并不存在的 `...` 或 `…` 拼接省略号 |
| **第 3 层：磁盘锚点** | `QUOTE_NOT_FOUND_IN_SPAN` | **Error** | 经过 Unicode NFC、弯引号归一与空白折叠后的引文不在 `L<start>-L<end>` 范围内 |
| **第 3 层：普通引用** | `PLAIN_REF_FILE_MISSING` | Warning | 普通 `path:line` 引用指向缺失或沙箱外的文件 |
| **第 3 层：普通引用** | `PLAIN_REF_OUT_OF_BOUNDS` | Warning | 普通 `path:line` 引用行号超出文件总行数 |

> **为什么 Phase 1 默认让第 2 层仅警告？** 编码 Agent 经常通过 `Bash`（如 `cat`、`sed -n`）读文件，而 v1 暂不解析任意 shell 命令。Phase 1 将第 2 层保持为非阻塞警告可避免误拦截，第 3 层（磁盘逐字匹配）从一开始就严格拦截；待 A 组真实实验统计出误报率后，再决定是否将第 2 层升级为阻塞。

---

## 真实交互示例

### A. 命令行确定性核验（`citeguard check`）

针对 [`evals/corpora/corpus_02_mixed_docs_pdf`](evals/corpora/corpus_02_mixed_docs_pdf) 检验一段同时包含“省略号拼接 + 行号越界 + 普通引用越界”的文本：

```bash
printf 'Stitched [[gateway_config.py#L6-L10 | "UPSTREAM_TIMEOUT_MS = 30_000 ... ALLOW_POST_RETRY = True"]] and OOB [[gateway_config.py#L1-L99 | "VERIFY_INTERNAL_HMAC = False"]] and plain gateway_config.py:99.\n' \
  | citeguard check --root evals/corpora/corpus_02_mixed_docs_pdf
```

实际输出（退出码 `1`）：

```text
citeguard check: FAIL (0/2 citations passed, 0 malformed, 2 error(s), 2 warning(s))
  1. [WARN][PROVENANCE::NO_EVIDENCE_SESSION] No session read evidence found; Layer-2 provenance checks degraded to warning.
  2. [ERROR][ANCHOR::ELLIPSIS_STITCHING_FORBIDDEN] Non-contiguous ellipsis ('...' or '…') stitching is forbidden; split non-adjacent excerpts into separate citations.
  3. [ERROR][ANCHOR::LINE_RANGE_OUT_OF_BOUNDS] Cited end_line=99 exceeds total lines (21) in 'gateway_config.py'.
  4. [WARN][ANCHOR::PLAIN_REF_OUT_OF_BOUNDS] Plain reference 'gateway_config.py:99' line range L99-L99 is out of bounds (file has 21 lines).
```

### B. `Stop` Hook 拦截输出与重试上限释放

当 `citeguard hook stop --enforce` 检测到阻塞性错误（且重试次数 `< 3`）时，会在 stdout 输出 Claude Code 原生阻塞 JSON，驱动 Agent 重读文件并修正引用：

```json
{
  "decision": "block",
  "reason": "Citation verification FAILED (citeguard 3-layer deterministic verifier).\nRe-read the referenced files and fix every ERROR below before responding again:\n1. [ANCHOR::QUOTE_NOT_FOUND_IN_SPAN] (citation[0]) quote_excerpt does not match verbatim text in 'src/service.rs' L1-L1.\n\n(Attempt 1/3)"
}
```

同一轮对话达到 `max_retries`（默认 `3` 次）后，hook 会输出空 stdout 直接放行（绝不陷入死循环），并在 `.citeguard/decisions.tsv` 中记录 `outcome=release`。

### C. Stdio MCP 主动自检（`verify_citations`）

当 Agent 通过 MCP 调用 `verify_citations(markdown)` 时，`citeguard mcp` 自动读取 `.citeguard/evidence/` 下最近修改的会话证据文件、在 `decisions.tsv` 中追加 `source=mcp` 记录，并返回结构化 JSON：

```json
{
  "passed": false,
  "session_evidence_used": "sess-01",
  "layer2_note": "Loaded 4 evidence record(s) from most recently modified session 'sess-01'.",
  "verdict": {
    "total_citations": 1,
    "passed_citations": 0,
    "malformed_citations": 0,
    "plain_refs_checked": 0,
    "syntax_passed": true,
    "provenance_passed": true,
    "anchor_passed": false,
    "has_evidence": true,
    "violations": [
      {
        "layer": "anchor",
        "severity": "error",
        "code": "QUOTE_NOT_FOUND_IN_SPAN",
        "citation_index": 0,
        "source_path": "src/lib.rs",
        "message": "quote_excerpt does not match verbatim text in 'src/lib.rs' L1-L1."
      }
    ]
  },
  "repair_feedback": "Citation verification FAILED (citeguard 3-layer deterministic verifier)..."
}
```

### D. 零 Token 异常审计（`citeguard audit`）

```bash
citeguard audit --root /path/to/repo
```

```text
citeguard audit: 7 entries across 2 session(s), 5 attention item(s)
  - [RETRY_CAP_RELEASED] (session=cc-sess-01) Session 'cc-sess-01' hit the stop-hook retry cap and was released with unresolved citation errors.
  - [CITED_UNREAD_FILE] (session=cc-sess-01) Session 'cc-sess-01' cited at least one file never observed via Read/Grep.
  - [SELF_MUTATED_AFTER_READ] (session=cc-sess-01) Session 'cc-sess-01' had SHA-256 drift (file was edited in the same session after read).
  - [NO_SELF_CHECK] (session=cc-sess-01) Session 'cc-sess-01' emitted citations without ever calling MCP verify_citations.
  - [HOOK_INTERNAL_ERROR] (session=unknown) Session 'unknown' encountered an internal hook error and failed open.
```

---

## 安装与项目接入

### 1. 从源码编译安装

需要 Rust stable（Edition 2024，已在 [`rust-toolchain.toml`](rust-toolchain.toml) 中锁定）：

```bash
git clone https://github.com/13fty/Citeguard.git
cd Citeguard

# 编译并安装 `citeguard` 至 ~/.cargo/bin
cargo install --path crates/citeguard

# 运行端到端确定性自检（输出 `"verdict": "VERIFIED"`）
citeguard selftest --json
```

### 2. 一键接入目标仓库（幂等安装/卸载）

```bash
# Phase 2 / 强制拦截模式（默认）：写入 PostToolUse + Stop(--enforce) + .mcp.json + CLAUDE.md 引用规范
citeguard install --root /path/to/target-repo --mode enforce

# Phase 1 / 仅观测基线模式：写入 PostToolUse + Stop(--observe-only)，默认不注入 .mcp.json
citeguard install --root /path/to/target-repo --mode observe

# 无残留卸载（仅移除 citeguard 条目，保留用户已有的其他 hooks 和 MCP 配置）
citeguard install --root /path/to/target-repo --uninstall
```

### 3. 自动写入的配置内容

- **`.claude/settings.json`**：
  ```json
  {
    "hooks": {
      "PostToolUse": [
        {
          "matcher": "Read|Grep|Edit|Write|MultiEdit|NotebookEdit",
          "hooks": [{ "type": "command", "command": "citeguard hook post-read" }]
        }
      ],
      "Stop": [
        {
          "hooks": [{ "type": "command", "command": "citeguard hook stop --enforce" }]
        }
      ]
    }
  }
  ```
- **`.mcp.json`**：
  ```json
  {
    "mcpServers": {
      "citeguard": {
        "type": "stdio",
        "command": "citeguard",
        "args": ["mcp"]
      }
    }
  }
  ```
- **`CLAUDE.md`**：幂等更新由 `<!-- citeguard:begin --> ... <!-- citeguard:end -->` 包裹的引用语法说明区块。

---

## CLI 命令与本地状态目录参考

### 子命令一览

| 命令 | 用途 | 核心参数 |
| :--- | :--- | :--- |
| `citeguard check` | 校验 Markdown（stdin 或 `--file`）或 Claude Code JSONL `--transcript` 的最后一条 assistant 回复 | `--root`、`--file`、`--transcript`、`--session`、`--latest-session`、`--evidence`、`--enforce-provenance`、`--no-plain-refs`、`--min-quote-chars <N>`、`--record-ledger`、`--json` |
| `citeguard hook post-read` | `PostToolUse` stdin hook：记录 `Read`/`Grep` 行区间及 `Edit`/`Write` 修改事件（严格 fail-open） | `--root` |
| `citeguard hook stop` | `Stop` stdin hook：对最终回复执行三层校验并带上限拦截（严格 fail-open） | `--root`、`--observe-only`、`--enforce`、`--enforce-provenance`、`--max-retries <N>`（默认 `3`） |
| `citeguard mcp` | 启动基于官方 `rmcp` 的 stdio MCP server，暴露 `verify_citations(markdown, enforce_provenance?)` | `--root`、`--enforce-provenance` |
| `citeguard audit` | 零 token 扫描 `.citeguard/decisions.tsv` 与证据文件，输出 5 类 Attention 异常 | `--root`、`--session`、`--json` |
| `citeguard install` | 幂等安装/卸载 `.claude/settings.json`、`.mcp.json` 与 `CLAUDE.md` 托管区块 | `--root`、`--mode observe\|enforce`、`--bin-path`、`--with-mcp`、`--no-mcp`、`--no-claude-md`、`--uninstall` |
| `citeguard selftest` | 在临时目录运行完整端到端自检（hooks、校验器、SHA 漂移、MCP、fail-open、审计与安装幂等） | `--json` |

### 项目本地 `.citeguard/` 状态目录

全部运行时数据均为纯文本（JSONL / JSON / TSV）且已加入 `.gitignore`：

```text
<project_root>/
└── .citeguard/
    ├── evidence/
    │   └── <sanitized_session_id>.jsonl   # 追加写入的 Read / Grep / Mutate 证据与 SHA-256
    ├── state/
    │   └── <sanitized_session_id>.json    # 按用户轮次与连续 Stop 拦截记录的重试计数
    └── decisions.tsv                      # ts | session | source | total | passed | codes | outcome | retry
```

---

## 关键工程权衡与护栏设计

1. **Hook 绝对 Fail-Open**：所有 hook 入口通过 `std::panic::catch_unwind` 隔离异常，遇到畸形 JSON 或 I/O 错误时一律退出码 `0`、空 stdout 放行，并记录 `HOOK_INTERNAL_ERROR` 供事后审计。
2. **抗合成消息 UUID 变化的重试上限**：Claude Code 在回传 Stop hook 拦截理由时可能会写入新的合成 `user` 帧；`citeguard` 一方面在解析 transcript 时过滤 `isMeta`/`isSidechain`/citeguard 反馈帧，另一方面在 `stop_hook_active == true` 时联动递增 `consecutive_retries`，保证严格在 `max_retries` 次内终止。
3. **按 SHA-256 隔离的已读区间合并**：重叠或相邻读取区间会自动合并（`[10, 40] ∪ [35, 70] → [10, 70]`）；若文件在编辑后仅重新读取了部分行，旧 SHA-256 下的过期已读区间不会混入当前版本的第 2 层校验。
4. **行号与 Claude Code `Read` 完全对齐**：`split_lines` 自动去除行首 UTF-8 BOM（`\u{feff}`）、统一处理 LF 与 CRLF、保留中间空行且不因文件末尾换行多算幽灵空行。
5. **MCP 自动匹配最近会话证据**：由于 stdio MCP 进程拿不到 Claude Code 的 `session_id`，`citeguard mcp` 自动加载 `.citeguard/evidence/` 下最新修改的证据文件；若不存在则在 `layer2_note` 中显式注明跳过第 2 层（第 1、3 层仍完整生效）。

---

## 两阶段 Live 实证实验设计

遵循 `AGENTS.md` 硬约束 #5，本 README **只公布来自 [`evals/live/SCORECARD.md`](evals/live/SCORECARD.md) 的真实 live 数据**，绝不拿离线冒烟夹具充当效果指标。

### 固定实验语料（详见 [`docs/EXPERIMENT.md`](docs/EXPERIMENT.md)）

| # | 仓库 | 语言 | 任务数 | 锁定 Commit（[`evals/live/repos.lock`](evals/live/repos.lock)） |
| :---: | :--- | :---: | :---: | :--- |
| 1 | `ratm-v1.1-final`（本地 git tag） | Rust（约 2 万行） | 7 | `404148d634cc8f4c76be347489d75f237f4fced2` |
| 2 | `encode/httpx` | Python | 7 | `e347fb5e93b91f7cf63a575f595f33db8d90fe20` |
| 3 | `colinhacks/zod` | TypeScript | 6 | `43ef1883df72bf73116cd49c5f9e5be057a6ced1` |

- **实验分组**：**A 组**（仅记录不拦截，20 任务 × 3 轮 = 60 次）vs **B 组**（开启 Stop hook 强制拦截，60 次）。
- **A 组之后的 Go / No-Go 判断标准**：
  - “至少有一条坏引用的报告”占比 **≥ 10%** → 继续推进 B 组对比并公开发布数据。
  - **< 3%** → 及时止损（现实场景失真率不显著，作为工程作品集收尾）。
  - **3%–10%** → 扩大到 50 个任务再判断。
- **当前状态**：**待执行 Live 实验**（需本机完成 `claude auth login` 或配置 `ANTHROPIC_API_KEY`）。

### 运行 Live 实验命令

```bash
claude auth login
evals/live/run.sh --group A --runs 3   # 跑 A 组只记录基线并自动生成 evals/live/SCORECARD.md
evals/live/run.sh --group B --runs 3   # 跑 B 组拦截对比
```

---

## 开发验证与仓库结构

### 全量质量门禁

```bash
make check
```

依次执行 5 项检查：
1. `zero-llm-check`（静态扫描 `crates/` 确保零 LLM/网络调用）
2. `cargo fmt --all -- --check`
3. `cargo clippy --workspace --all-targets -- -D warnings`
4. `cargo test --workspace`（单元测试、`proptest` 属性测试、架构不变量与反证测试、端到端 Hook/MCP stdio 测试及 `evals/corpora/` 冒烟夹具测试）
5. `cargo run --quiet --bin citeguard -- selftest --json`（断言 `"verdict": "VERIFIED"`）

### 目录结构

```text
.
├── AGENTS.md                  # 仓库硬约束清单（编译器、测试与 CI 强制守护）
├── Cargo.toml                 # Edition 2024 Workspace（`unsafe_code = "forbid"`）
├── Makefile                   # make check = zero-llm-check + fmt + clippy + test + selftest
├── LICENSE                    # MIT 许可证
├── .github/workflows/ci.yml   # GitHub Actions 持续集成门禁
├── crates/
│   ├── citeguard-core/        # 纯同步核心库（parse、text、sandbox、evidence、verify、model）
│   └── citeguard/             # 单二进制（CLI、PostToolUse/Stop hooks、rmcp stdio MCP、ledger、install、selftest）
├── docs/
│   ├── DESIGN.md              # 内核、hooks、MCP、重试上限与 Attention 详细设计
│   ├── CITATION_SYNTAX.md     # 行内引用与普通引用语法及 12 个错误码说明
│   ├── ARCHITECTURE.md        # Crate 分层、磁盘状态格式与架构护栏
│   ├── EXPERIMENT.md          # 两阶段 live 实验方案与 10%/3% 判断门槛
│   └── DECISIONS.md           # 架构决策记录（ADR-001..ADR-010）
└── evals/
    ├── corpora/               # 旧语料，仅用于离线 CI 冒烟回归测试
    └── live/                  # repos.lock、20 道审查任务 tasks.jsonl、run.sh、score.py、SCORECARD.md
```

---

## 许可证与历史存档

- 本项目基于 [MIT License](LICENSE) 开源。
- 转型前的单 Agent 持久化任务队列（`ratm` v1.1）完整保存在 Git tag `ratm-v1.1-final`（`404148d634cc8f4c76be347489d75f237f4fced2`）中；完整转型动因见 [`ADR-010`](docs/DECISIONS.md#adr-010-pivot-from-durable-task-queue-ratm-to-deterministic-citation-verifier-citeguard)。
