---
name: workspace-management
description: 工作区管理方案。覆盖目录结构、文件归档、Git 提交溯源与恢复手段，供 AI Agent 在需要整理/恢复工作区时参考。
---

# 工作区管理方案

适用于 `war3-plugin-manager` 工作区的日常维护、文档归档与异常恢复。

## 基本约束

- 目标平台固定为 `i686-pc-windows-msvc`，需兼顾 Win7 SP1 x86。
- **不修改 `build.rs`、`rust-toolchain.toml`、`.cargo/config.toml`**，除非用户明确要求。
- 注释和汇报使用中文；只提交与当前任务相关的文件。
- 提交前必须检查 `git diff`，不得一并提交无关内容。
- 不推送远端，除非用户明确要求。

## 目录结构约定

| 路径 | 用途 | 说明 |
|------|------|------|
| `src/` | 生产源码 | 库 + 二进制，不得随意移动或重命名 |
| `test/` | 集成测试 | 通过 `[[test]]` 显式声明，不在默认 `tests/` 目录 |
| `test/st/` | ST 手工用例归档 | 每个用例独立文件夹 `ST-<三位序号>/`，编号从 `001` 开始连续 |
| `skills/` | 技能文档 | 每个 skill 独立子目录，包含 `SKILL.md` |
| `.opencode/skills/` | 技能符号链接 | 指向 `skills/` 下的实际目录，不入库 |
| `.plan/`、`.sketch/`、`.opencode/`、`node_modules/` | 本地产物 | 不得提交 |

### ST 用例文件夹结构

```
test/st/ST-<序号>/
├── ST-<序号>_<功能点>_<场景>.md   # 用例正文
└── *.py / *.ps1                  # 所属脚本（如有）
```

## Git 提交溯源与恢复手段

当工作区文档或代码因整改导致索引丢失、路径引用失效时，可通过 Git 提交信息进行溯源修复。

### 1. 筛选特定类型的 Commit

使用 `git log` 的 `--grep` 筛选提交信息中的类型字段，例如 `test(st)`：

```powershell
# 列出所有 test(st) 类型的提交，用于溯源 ST 用例相关变更
git log --oneline --grep="test(st)"

# 查看某次提交的完整 diff，定位哪些文件被加入/移出
git show <commit-id> --stat
```

### 2. 定位文件历史

```powershell
# 查看某文件的所有修改记录
git log --oneline -- <文件路径>

# 查看文件在某次提交前后的内容差异
git diff <commit-id>^ <commit-id> -- <文件路径>
```

### 3. 恢复误删除或路径错误的文件

```powershell
# 从特定提交恢复文件到当前工作区
git checkout <commit-id> -- <文件路径>

# 或将文件恢复到新路径
git show <commit-id>:<旧路径> > <新路径>
```

### 4. 验证工作区一致性

```powershell
# 检查工作区是否干净
git status --short

# 检查未推送的提交
git log origin/main..main --oneline
```

## 技能入口

- 与 UI 布局、Win7 兼容、资源嵌入相关的任务：使用 `win32-resource-embedding`
- 与 Rust 编码约束、构建测试命令相关的任务：使用 `rust-workspace-coding`
- 与工作区目录结构、ST 用例归档、Git 溯源恢复相关的任务：使用 `workspace-management`

## 符号链接

本 skill 的真实源目录为 `skills\workspace-management\`，随项目 Git 跟踪；`.opencode\skills\workspace-management\` 以符号链接指向该目录。
