---
name: literature-translate-zh
version: v2.2.0
description: 根据已核实的文献语言和项目术语表，将原文 Markdown 完整译成中文；中文文献复用原稿，混合文献按内容块分流。用于全文翻译或已有译文的指定部分修订。
---

# 按术语表翻译

从已发布原稿运行 `translation-request`。按本篇命中的术语一次翻译全部槽位，原样保留占位符和槽位绑定。将完整结果保存为一份响应文件，再按[原生单篇阶段](../literature-zotero2obsidian/references/rust-entrypoints.md#原生单篇阶段)用 `apply-translations` 校验和回填。复杂未决项按[逐段复核](references/translation-review.md)处理。

按 [启动入口](../literature-zotero2obsidian/references/rust-entrypoints.md#启动) 使用同版 z2o。

## 验收标准

按[规则目录](references/rules.md)与程序回执核对本次范围，保留未决项。
