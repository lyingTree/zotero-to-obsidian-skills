---
name: literature-filename
version: v2.2.0
description: 为文献生成“年份-作者-原文标题.md”命名计划，处理作者人数、非法字符、长度和身份冲突。用于独立命名或改名准备，实际移动交写入步骤执行。
---

# 规范文件名

使用 Rust 命名计划和冲突检查。[入口](../literature-zotero2obsidian/references/rust-entrypoints.md#启动)。按本篇真实年份、完整原题、作者与版别命名。异文同名时保留两个身份并报告冲突。单独调用只给计划。

## 验收标准

按[规则目录](references/rules.md)与程序回执核对本次范围，保留未决项。
