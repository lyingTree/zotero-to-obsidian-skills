---
name: literature-note-properties
version: v2.2.0
description: 按文献类型及既有模板构建或修复 Obsidian 文献 YAML 属性，保留人工自定义字段。只处理属性，不重写题头、正文或参考文献。
---

# 构建笔记属性

基于本篇条目、版别与选中模板，调用 Rust 属性构建、修复或检查。[入口](../literature-zotero2obsidian/references/rust-entrypoints.md#启动)。仅编辑起始 YAML，保留自定义字段和正文。冲突值依来源确认。

## 验收标准

按[规则目录](references/rules.md)与程序回执核对本次范围，保留未决项。
