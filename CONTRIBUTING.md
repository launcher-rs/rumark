# Contributing to Rumark

感谢你对 Rumark 的关注！本文档面向外部贡献者，说明如何构建、测试和提交代码。更完整的内部约定见 [AGENTS.md](AGENTS.md)。

## 开发环境

- **Rust**：2024 edition，最低 1.85（含 `let` chains 语法）
- **平台**：Windows / Linux 桌面、Android、Web/WASM 与终端 TUI
- **框架**：[rgpui](https://crates.io/crates/rgpui) 1.9.2（crates.io 正式版）
- **其他工具**：Web 构建需 `wasm32-unknown-unknown` target 与 `trunk`；Android 与打包构建使用 `rgpui` CLI

## 构建与运行

```bash
# 克隆仓库
git clone https://github.com/launcher-rs/rumark.git
cd rumark

# 桌面（默认全功能）
cargo build -p rumark
cargo run -p rumark -- [FILES...]

# 桌面发布构建 / 安装包体积档
cargo build -p rumark --release
cargo build -p rumark --profile size
rgpui windows build --release

# 纯文本 TUI（产物隔离在 target/tui）
cargo tui
cargo tui-run -- [FILES...]
# 纯文本 TUI 已含 PDF / DOCX / EPUB / HTML 导出；图形协议或高亮：cargo tui-graphics / cargo tui-full
# 注意：TUI 为实验性纯文本形态，受终端字符网格限制，整体效果并不好，
# 仅适合轻量查看与纯文本编辑；改动以不破坏桌面 / Web 行为为前提。
# 终端下无原生文件对话框，路径选择走 src/path_prompt.rs 的应用内输入浮层；
# 字符网格约定与验收方式见 AGENTS.md「TUI 字符网格渲染约定」。

# Web / WASM（独立 DOM 编辑器，产物在 dist/）
trunk build --no-default-features
rgpui web doctor
rgpui web build --release --profile size

# Android（产物在 target/android/）
rgpui android build --profile size
rgpui android build --release
```

### GitHub Release 的 Android APK 签名

推送 `v*` 标签时，Release 工作流要求固定的 Android 发布 keystore。不要把 keystore 或密码提交到仓库；在 GitHub 仓库 **Settings → Secrets and variables → Actions** 配置以下 repository secrets：

- `ANDROID_KEYSTORE_BASE64`：发布 `.jks` 文件的 Base64 单行内容
- `ANDROID_STORE_PASSWORD`：keystore 密码
- `ANDROID_KEY_ALIAS`：密钥别名
- `ANDROID_KEY_PASSWORD`：密钥密码

可在本机生成私有 keystore 后，用 `base64 -w 0 rumark-release.jks`（macOS 可用 `base64 < rumark-release.jks | tr -d '\n'`）取得 Base64，再粘贴进 Secret。务必把 keystore 和密码备份到安全位置；以后 APK 更新必须使用相同签名。手动发布 `latest` 时，如果没有这些 Secrets，会回退到 Android debug key 签名，适合侧载测试，不能作为 Google Play 发布密钥或保证覆盖安装旧版。

## 验证

提交 PR 前请确保全部通过：

```bash
# 1. 代码格式
cargo fmt --check

# 2. 静态检查（要求 0 警告）
cargo clippy -p rumark --all-targets

# 3. 单元测试（内嵌在源码 #[cfg(test)] 模块中）
cargo test -p rumark

# 4. 最小构建验证（未选 gui/tui 后端时只编译提示入口）
cargo check -p rumark --no-default-features

# 5. Web 侧检查
cargo clippy -p rumark --target wasm32-unknown-unknown --no-default-features
trunk build --no-default-features

# 6. Mermaid 渲染库的回归测试（独立仓 launcher-rs/mermaid-renderer）
cd ../mermaid-renderer && cargo test
```

涉及 Android 的改动可另跑 `cargo ndk check --lib`。

## 代码规范

- **注释**：一律使用中文（`//`、`///`、`//!`，含测试模块）
- **用户可见文案**：走 `i18n`（`src/i18n/`），不要硬编码中英文混排字符串；桌面与 Web 各有词条包，双语键集必须一致（Web 包是桌面包的子集）
- **文件写入**：统一走 `atomic_file` 模块（`write_text` / `write_bytes` / `copy_file`），不要用裸 `std::fs::write`
- **文档读取**：走 `editor::read_markdown_file` 或 `editor::read_error_detail`
- **HTML 导出**：原始 HTML 必须经 `sanitize_html_fragment` 清洗
- **平台分流**：桌面走 `rgpui` 块编辑器；Web 是 `src/web/` 下的独立 DOM 编辑器，不要复用 Android 的 `mobile.rs` / 软键盘 / SAF 代码；两端共用文档模型与 i18n
- **内部标识**：不要修改 `rumark` / `rumark-light` 主题 id、`rumark::...` action 命名空间、`rs.launcher.Rumark` 应用标识 —— 改名会破坏已存用户配置
- **依赖**：新增重型依赖前先说明理由；`rgpui` / `rgpui-platform` 统一用 crates.io 1.9.2（桌面 / wasm / Android / dev-dependencies 四处版本保持一致，不使用 `[patch.crates-io]`）；tree-sitter 版本全部 pin 死（`=x.y.z`），升级需整组对齐
- **Mermaid 渲染库**：`mermaid-renderer` 在独立仓 [launcher-rs/mermaid-renderer](https://github.com/launcher-rs/mermaid-renderer) 维护（MIT），当前为 crates.io `0.1.x`；改布局代码请在该仓提交、以 `fork:` 注释标注改动点、跑其测试套件并升级版本。Web 端通过 `src/bin/mermaid_wasm.rs` 编成独立 chunk 按需加载，不要改回主 wasm 直接依赖。
- **换行符**：所有 `.rs` 文件必须为 CRLF 无 BOM（项目通过 `.gitattributes` 保证）

## 提交规范

- 提交信息使用中文，格式：`feat: / fix: / docs: / chore: / refactor: / test:` + 简短描述
- 一个 PR 只做一件事，避免混入无关改动
- PR 描述中说明改动动机和验证方式
- 面向用户的变化（新功能、修复、行为变更）请同步写入 [CHANGELOG.md](CHANGELOG.md) 的「未发布」段，条目使用中文、面向用户描述；发布说明由工作流从 CHANGELOG 自动提取
- 解释性内容（提交信息、文档、注释、Issue / PR 回复）一律使用中文

## 报告问题

- **Bug**：使用 GitHub Issues，附上复现步骤、系统信息、版本号
- **安全漏洞**：请勿在公开 issue 中报告，参见 [SECURITY.md](SECURITY.md)

## 许可证

贡献代码即表示你同意将贡献以 Apache-2.0 许可证授权给项目。详见 [LICENSE-APACHE](LICENSE-APACHE) 和 [NOTICE](NOTICE)。
