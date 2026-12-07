---
name: literature-fulltext-extract
version: v2.2.0
description: 将已确定的文献全文提取为原语言 Markdown，支持 PDF 按页 OCR 及 DOCX、HTML、EPUB、文本等格式，修复版面断行并保留来源定位。不负责翻译或写入 Obsidian。
---

# 提取全文与段落

PDF 用 prepare_source_inventory.prepare_paper，同传本地 PDF、已确认 TeX 和 render_crops:true。DOCX 等用 prepare_sources。[入口](../literature-zotero2obsidian/references/rust-entrypoints.md#启动)。

按来源清稿和对象清单核对缺项。视觉待核时打开对应页图、拼图或[裁图规则](references/figure-crop.md)。OCR 或来源不足时记录位置。

## 验收标准

按[规则目录](references/rules.md)与程序回执核对本次范围，保留未决项。
