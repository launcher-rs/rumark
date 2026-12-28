#!/usr/bin/env python3
"""在 Cargo.toml 中切换 rgpui 系列依赖的 git / 本地 path 源。

用法（仓库根执行）：
    python .cargo/rgpui-source.py path   # 联调本机 ../rgpui，无需反复推送
    python .cargo/rgpui-source.py git    # 提交/发布前切回 GitHub git 源

只替换 rgpui 系列包的那一行，保留其余配置与注释；切换后 Cargo.lock 需同步：
    - path 模式：构建会自动把锁文件改成 path 源，别提交该 Cargo.lock。
    - git 模式：先推送 rgpui main，`git checkout -- Cargo.lock` 恢复后执行
      `cargo update -p rgpui` 把 12 个 rgpui 系列包一起锁到最新 main 提交。
"""

import re
import sys
from pathlib import Path

CRATES = {
    "rgpui",
    "rgpui-android",
    "rgpui-dom",
    "rgpui-linux",
    "rgpui-macos",
    "rgpui-macros",
    "rgpui-platform",
    "rgpui-render",
    "rgpui-tui",
    "rgpui-web",
    "rgpui-windows",
}
GIT_PART = 'git = "https://github.com/launcher-rs/rgpui.git", branch = "main"'
LINE = re.compile(r"^(\s*)([a-z0-9_-]+) = \{ (git = [^,]+, branch = \"main\"|path = \"[^\"]+\")(.*)$")


def main() -> int:
    if len(sys.argv) != 2 or sys.argv[1] not in ("path", "git"):
        print(__doc__.strip(), file=sys.stderr)
        return 2
    mode = sys.argv[1]
    root = Path(__file__).resolve().parent.parent
    cargo_toml = root / "Cargo.toml"
    if mode == "path" and not (root.parent / "rgpui" / "crates" / "rgpui").is_dir():
        print(f"未找到 {root.parent / 'rgpui'}，请把 rgpui 仓库放在 rumark 同级目录", file=sys.stderr)
        return 1

    lines = cargo_toml.read_text(encoding="utf-8").splitlines(keepends=True)
    changed = 0
    for index, line in enumerate(lines):
        match = LINE.match(line.rstrip("\r\n"))
        if not match or match.group(2) not in CRATES:
            continue
        indent, name, current, rest = match.groups()
        target = f'path = "../rgpui/crates/{name}"' if mode == "path" else GIT_PART
        if current == target:
            continue
        newline = "\r\n" if line.endswith("\r\n") else "\n"
        lines[index] = f"{indent}{name} = {{ {target}{rest}" + newline
        changed += 1

    cargo_toml.write_text("".join(lines), encoding="utf-8")
    print(f"已将 {changed} 处 rgpui 依赖切到 {mode} 源")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
