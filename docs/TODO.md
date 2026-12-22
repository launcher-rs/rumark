# TODO — 拾墨（rumark）待办交接单

> 用途：只记录**尚未完成**的事项与下一次可直接执行的任务；完成的内容写入 `CHANGELOG.md`，不在这里留档。
> 中长期方向与优先级见 `docs/ROADMAP.md`；项目约定、构建命令与长期坑位见 `AGENTS.md`。

## 1. 待决事项（需要拍板）

暂无。

## 2. 待办任务（可直接执行）

按 `docs/ROADMAP.md` 的优先级排列，完成一项就删掉对应条目。

### P1 — 写作效率与组织

- [ ] **双向链接 `[[wiki]]`**（D / W / A）：解析 `[[页面名]]`，点击跳转到工作区对应文档，悬停预览，断链提示。
- [ ] **标签与文档元数据**（D / W）：从 Front Matter 读取 `tags`，在面板中筛选并与工作区搜索联动。
- [ ] **正文 TOC 语法**（D / W）：插入 `[TOC]` 块后随标题变化自动更新，导出同步生成目录。
- [ ] **通用自动补全与表格对齐**（D / W）：输入时补全列表 / 表格，`Tab` 在表格单元格间跳转。
- [ ] **拼写检查（可选）**（D / W）：默认关闭，支持中英词典与自定义词库。
- [ ] **多光标编辑**（D / W）：多选区输入 / 删除 / Esc 退出，源码往返正确。

### P2 — 图片、发布与输出

- [ ] **图床适配器（可配置上传）**（D / W）：支持 PicGo / 自定义 HTTP / 公众号 `material/add_material`，未配置时保持现有行为。
- [ ] **图片尺寸调整 UI（拖拽手柄）**（D / W）：拖拽改变宽高并写回 Markdown 属性。
- [ ] **附件管理面板**（D）：列出文档引用图片，支持重命名与清理。
- [ ] **EPUB 导出**（D / A）：纯 Rust 生成，章节与图片正确。
- [ ] **博客 / 静态站点发布**（D）：配置输出目录，生成带 Front Matter 的 `.md`。
- [ ] **PDF 打印样式控制**（D）：页边距、页眉页脚、字号可配置。
- [ ] **本地版本快照 / 差异**（D / W）：按保存点留快照，支持查看与回滚。

### P3 — 远期

- [ ] 知识图谱、块引用、插件系统、Vim / Emacs 键位模式、AI 辅助写作、Git 集成、云同步 / 多人协作（详见 `docs/ROADMAP.md` P3，暂不启动）。

## 3. 验证流程（每次改完照跑）

```pwsh
cargo fmt --check
cargo clippy -p rumark --all-targets          # 期望 0 warning
cargo test -p rumark                          # 当前基线 1163 passed / 0 failed / 10 ignored
cargo check -p rumark --no-default-features   # 期望少量既有 warning
cargo clippy -p rumark --target wasm32-unknown-unknown --no-default-features --bin rumark -- -D warnings
cargo clippy -p rumark --target wasm32-unknown-unknown --no-default-features --features web-mermaid --bin mermaid_wasm -- -D warnings
trunk build --no-default-features             # Web 产物（主 wasm + Mermaid 懒加载 chunk）
git diff --check -- 'src/*.rs' 'AGENTS.md'    # 期望无输出
```

- 测试总量会随用例增删变化，比较时以「失败数为 0」为准。
- 所有 `.rs` 必须是 **CRLF 无 BOM**（校验：LF 计数 == CR 计数，首字节不是 `EF BB BF`）。

## 4. 已知陷阱（长期有效）

1. **edit 工具偶发把整文件写成 LF**：发现后按字节转回（不要用文本读写）：

   ```pwsh
   $p = 'src/xxx.rs'
   $b = [IO.File]::ReadAllBytes($p)
   $o = New-Object System.Collections.Generic.List[byte]
   foreach($x in $b){ if($x -eq 10){ $o.Add(13); $o.Add(10) } else { $o.Add($x) } }
   [IO.File]::WriteAllBytes($p, $o.ToArray())
   ```

   新文件（`write` 工具创建）默认也是 LF，同样要转。
2. **禁止**用 PowerShell `Get-Content` / `Set-Content` 改源码文件 —— 曾因此毁掉 `src/editor/source_mapping.rs` 的换行，只能按字节抢救。取 git 内文件请用 `cmd /c "git show HEAD:path > file"`。
3. **`cargo fmt` 会把被改写的文件落成 LF**（`cargo fmt --check` 不会）——跑完 `cargo fmt` 要按第 1 条转回 CRLF。
4. 跨块复制/删除的源码映射：任何字符串切片/替换都要经 `normalize_utf8_range` + `get()` 兜底（多字节 UTF-8 文本），不要按 usize 裸切。
5. 表格是**唯一**没有自身 `SourceTargetMapping` 的块（只推单元格映射），整表复制走 `src/editor/selection.rs` 的回退分支，改动表格相关映射时两边都要看。
6. `rgpui` / `rgpui-platform` 现为 crates.io 正式版 `1.9.0`：桌面 / wasm / Android / dev-dependencies 四处依赖要一起改，不再保留 `[patch.crates-io]`（rgpui-extra 要求 `>=1.8.3,<2`，自动复用同一版本）。若临时切回 git 版，必须五处依赖同 URL 并恢复 patch，否则 rgpui-extra 会拉入 crates.io 版造成双版本类型冲突。
7. 行内强调：`has_closing_delimiter` 预扫描与 `parse_until` 的闭合判定**必须共用 `emphasis_close_at`**，且递归解析前要 `builder.checkpoint`、闭不上时 `builder.rollback`。两者任一失配都会让未闭合区间的正文被外层重放，产出重复文本并且**保存即把重复写进文件**（`__foo__bar` 曾写出三段）。口径对齐只挡住扁平场景，区间内还有更短的嵌套分隔符时预扫描必然偏乐观，回滚才是兜底。已知与规范的偏差逐条写在 `commonmark_emphasis_documented_deviations`，新增偏差要写明原因。
8. 实机脚本合成 Shift：`keybd_event` 送 Shift 时 `GetAsyncKeyState` / `GetKeyState` 偶发拿不到修饰键，Shift+方向键会退化成单键；改用 `System.Windows.Forms.SendKeys` 的 `"+{RIGHT}"`。键盘行为以 `cx.simulate_keystrokes` 的单测为准。
9. `zip` 依赖必须保持 `default-features = false, features = ["deflate"]`：一旦恢复默认 feature，wasm 目标会拉入 bzip2/zstd/lzma 的 C 库而编译失败；DOCX 导入走 `src/import/docx.rs` 的纯 Rust 管线，不新增图片解码依赖。

## 5. 参考

- `AGENTS.md`：项目约定、构建/验证顺序、结构与平台注意事项。
- `docs/ROADMAP.md`：中长期功能路线图与优先级。
- `docs/render-sample.md`：手动渲染回归样本。
- `CHANGELOG.md`：已完成变更的用户向记录。
