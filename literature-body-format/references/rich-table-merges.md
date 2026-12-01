# Rich Table 合并单元格

本说明用于保留来源表格的合并结构。表中被合并的组标签只写入左上角单元格；后续数据行仍保留各自的数据单元格。重复组标签的展平表不能代替原合并结构。

## 已核对的字段

字段依据为官方 `SdKay/obsidian-rich-table` 仓库的固定提交 `d1717904a5d0b4f42d11671ee6129b721394d0a1`，核对日期为 2026-11-23。按下述数据格式核对 Markdown 中的合并字段。

| 字段或位置 | 语义 | 固定来源 |
|---|---|---|
| `merges` | 合并范围列表 | [model.ts](https://github.com/SdKay/obsidian-rich-table/blob/d1717904a5d0b4f42d11671ee6129b721394d0a1/src/model.ts#L98) |
| `anchor` | 左上端点，形式为 `行ID.列ID` | [MergeRangeV2](https://github.com/SdKay/obsidian-rich-table/blob/d1717904a5d0b4f42d11671ee6129b721394d0a1/src/model.ts#L99) |
| `end` | 右下端点，范围包含该单元格 | [官方格式说明](https://github.com/SdKay/obsidian-rich-table/blob/d1717904a5d0b4f42d11671ee6129b721394d0a1/skills/obsidian-rich-table/SKILL.md#L137) |
| v2 位置 | 与 `columns`、`rows` 同层 | [TableModelV2](https://github.com/SdKay/obsidian-rich-table/blob/d1717904a5d0b4f42d11671ee6129b721394d0a1/src/model.ts#L168) |
| v3 位置 | 每个 `sheets` 成员自己的字段 | [SheetDefV2](https://github.com/SdKay/obsidian-rich-table/blob/d1717904a5d0b4f42d11671ee6129b721394d0a1/src/model.ts#L260) |
| `header.列ID` | 表头作为合并端点时使用的形式 | [表头合并说明](https://github.com/SdKay/obsidian-rich-table/blob/d1717904a5d0b4f42d11671ee6129b721394d0a1/skills/obsidian-rich-table/SKILL.md#L148) |

行列位置取相应表或工作表中的实际顺序，不能从 ID 的数字后缀推断顺序。`anchor` 和 `end` 均引用该表已经存在的 ID。左上单元格保存显示内容，被覆盖单元格为空或省略。解析器只接受 `anchor` 和 `end` 都是字符串的项；通过 YAML 解析不等于合并范围有效。参见[实际解析代码](https://github.com/SdKay/obsidian-rich-table/blob/d1717904a5d0b4f42d11671ee6129b721394d0a1/src/parser.ts#L230)。

## v2 虚构示例

下例的“组甲”跨两行。量值各占一个数据行。这是格式示例，不是文献数据。

```rich-table
---
version: 2
title: "**表1：** 虚构的分组量值"
columns:
  - id: c_000001
    name: 组别
  - id: c_000002
    name: 量值
rows:
  - id: r_000001
    cells:
      c_000001: 组甲
      c_000002: '$5$'
  - id: r_000002
    cells:
      c_000001: ''
      c_000002: '$7$'
merges:
  - anchor: r_000001.c_000001
    end: r_000002.c_000001
theme: grid
locked: true
---
```
^tbl-1

## v2 真实双层表头正例

下例摘自 Karaguler 与 Wei（2026）表1实际交付的 v2 块，不是虚构数据；其 5 个合并范围已按本文规则机械核对。源表首行（`$N=2$`、`$N=3$` 分组）对应 Rich Table 的 `header` 行；源表第二、三行（`$q$` 与同调群标签）作为数据行 `r_000001`、`r_000002`。源表首行有两个合并：第 2–3 列、第 4–7 列，分别写作 `header.c_000002`→`header.c_000003` 与 `header.c_000004`→`header.c_000007`。源表第二行的三个 `q` 合并在 `r_000001` 上，不能移到 `header`。整块共 5 个 `merges`，每个端点都引用本表实际存在的 ID。

```rich-table
---
version: 2
title: '**表1：** $L_1,L_2,L_3$的路径同调与迈耶路径同调比较'
columns:
- id: c_000001
  name: ''
- id: c_000002
  name: $N=2$
- id: c_000003
  name: ''
- id: c_000004
  name: $N=3$
- id: c_000005
  name: ''
- id: c_000006
  name: ''
- id: c_000007
  name: ''
locked: true
merges:
- anchor: header.c_000002
  end: header.c_000003
- anchor: header.c_000004
  end: header.c_000007
- anchor: r_000001.c_000002
  end: r_000001.c_000003
- anchor: r_000001.c_000004
  end: r_000001.c_000005
- anchor: r_000001.c_000006
  end: r_000001.c_000007
rows:
- cells:
    c_000001: ''
    c_000002: $q=1$
    c_000004: $q=1$
    c_000006: $q=2$
  id: r_000001
- cells:
    c_000001: ''
    c_000002: $H_0^{2,1}$
    c_000003: $H_1^{2,1}$
    c_000004: $H_0^{3,1}$
    c_000005: $H_1^{3,1}$
    c_000006: $H_0^{3,2}$
    c_000007: $H_1^{3,2}$
  id: r_000002
- cells:
    c_000001: $L_1$
    c_000002: $\mathbb{C}$
    c_000003: $\mathbb{C}$
    c_000004: $\mathbb{C}^4$
    c_000005: $0$
    c_000006: $0$
    c_000007: $\mathbb{C}^4$
  id: r_000003
- cells:
    c_000001: $L_2$
    c_000002: $\mathbb{C}$
    c_000003: $0$
    c_000004: $\mathbb{C}^3$
    c_000005: $\mathbb{C}$
    c_000006: $\mathbb{C}$
    c_000007: $\mathbb{C}^3$
  id: r_000004
- cells:
    c_000001: $L_3$
    c_000002: $\mathbb{C}$
    c_000003: $\mathbb{C}$
    c_000004: $\mathbb{C}^4$
    c_000005: $\mathbb{C}$
    c_000006: $\mathbb{C}$
    c_000007: $\mathbb{C}^4$
  id: r_000005
theme: grid
---
```
^tbl-1

来源首行写成 `\multicolumn{2}{c|}{$N=2$}` 与 `\multicolumn{4}{c|}{$N=3$}`（`main.tex:407`），对应上述两个 `header.cN` 合并。不要把 `header` 合并下移成 `r_000001`；否则目标表头行没有组标签，交付的合并坐标也会整体错位。

## v3 所在层级

下例表达同一虚构表。多工作表时，各工作表的合并关系独立保存。

```rich-table
---
version: 3
active_sheet: s_000001
sheets:
  - id: s_000001
    name: 分组量值
    title: "**表1：** 虚构的分组量值"
    columns:
      - id: c_000001
        name: 组别
      - id: c_000002
        name: 量值
    rows:
      - id: r_000001
        cells:
          c_000001: 组甲
          c_000002: '$5$'
      - id: r_000002
        cells:
          c_000001: ''
          c_000002: '$7$'
    merges:
      - anchor: r_000001.c_000001
        end: r_000002.c_000001
    theme: grid
    locked: true
---
```
^tbl-1

## 错位摘要

`TABLE_MERGES_MISMATCH` 按排序后的首个差异报告 `source` 与 `target` 范围，并给出目标表头行（`header.cN`）。只有全部范围的列跨度和行高一致、行偏移也完全相同时，摘要才追加整体上/下移提示；部分范围偏移不提示整体错行。逐条修复后重跑，不要只按整体提示平移。

## 验收边界

来源合并范围保存在 source-map 或 si-map 的对象记录中。Rich Table 的 `merges` 是交付结构；只有来源映射而没有交付合并字段，仍未完成合并结构交付。现有四份模板会保留已输入 v2/v3 的 `merges`，但普通管道表自动转换不会推断合并关系。

直接解析 Markdown 中每张表的数据块，按实际行列顺序核对 `merges` 的字段位置及范围端点。逐格核对左上内容与被覆盖单元格。使用模板处理已有数据时，比较处理前后的合并字段是否一致。
