---
name: literature-inspect-zotero
version: v2.2.0
description: 只读检查指定 Zotero 条目的完整可用信息、集合层级、文献语言、全文及补充附件。用于全文处理前取证，不负责翻译、分类修改或下载文献。
---

# 读取条目与全文状态

用 zotero_local.inspect_item 按键查条目，按题名用 search_items。全库任务才用 catalog。[入口](../literature-zotero2obsidian/references/rust-entrypoints.md#启动)。

采用库身份、条目键、版本及附件绑定。重名、多版本或附件角色有歧义时列候选。只读本机记录。

## 验收标准

按[规则目录](references/rules.md)与程序回执核对本次范围，保留未决项。
