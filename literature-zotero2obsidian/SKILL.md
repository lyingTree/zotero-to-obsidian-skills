---
name: literature-zotero2obsidian
version: v2.2.0
description: 编排 Zotero 全文到 Obsidian 文献笔记的完整流程，默认译为中文，支持保留原文、指定步骤、断点续做和逐篇验收。只改文件名、属性或链接时，转交对应子 skill。
---

# Zotero → Obsidian 文献流程

1. 按[启动入口](references/rust-entrypoints.md#启动)找到同版 z2o，直接调用程序。本地 PDF 用 [prepare-item](references/rust-entrypoints.md#原生单篇阶段)。只按回执确认条目、附件或配置缺项。
2. 从 `source_scaffold` 或清稿形成原文候选，按 `staged_media` 嵌入图片。TeX 优先使用 `tex_table_fragments` 的表块与 `table_delivery`，只补 `pending`。保留来源语言、结构、书目和补材。格式疑义查[速查](references/writing-cheatsheet.md)，补材疑义查[补材入口](../literature-supplement-materials/SKILL.md)。
3. 授权内用 `finish-item` 发布原文。非中文默认按[翻译技能](../literature-translate-zh/SKILL.md)完成整篇翻译，再用本地运行器校验和回填。发布后确认双稿回读。
4. 沿用工作目录和已验证 SHA，按回执续做或续验。旧目录按[兼容入口](references/rust-entrypoints.md#旧阶段兼容)。离线候选及 Zotero 子笔记按[项目配置](references/project-profile.md)，子笔记须明确授权。

只读本篇来源和诊断所指材料。禁止拿其他笔记当模板、读取整份模板脚本或全量词表。交付实际路径、读写回执和未决项。

## 验收标准

按[规则目录](references/rules.md)与程序回执核对本次范围，保留未决项。
