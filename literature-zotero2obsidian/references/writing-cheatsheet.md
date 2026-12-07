# 文献笔记写作速查

## 模板与排版

原文版沿用源语言与结构，附录图与视频两版共用资源。显式 TeX 章节调用按 `section_calls` 逐处链接本版完整标题。check 的 `section_delivery.headings[目标块ID]`、`calls[调用ID]` 可用 `{"contains":"本版该行唯一短语"}` 或规范化后的一基行号。PDF/DOCX 疑似指代留待复核，外文献指代保留原义。

多工作表用 `table_delivery[围栏后锚ID].source_tables` 绑定源表一基序号。每 sheet 各一表时依序列出；同一源表跨 sheet 时填一个序号，附 `coordinates`，依序为各 sheet 列出源 `rows`（含表头，第零行）和 `columns`（从一开始）。书目索引传本版根和 `publication_role`。

- **原文版**：采用 `template_skeleton.source_note`。YAML 使用 `type`、`year`、`keywords`，期刊论文加 `journal`。类型、关键词和期刊名使用英文，年份使用整数。H1 后直接空行，省略译名。摘要、书目标题、图表标签及题注照录源语言，例如 `## Abstract`、`## N References`、`**Figure 1:**`。
- **译文版 Frontmatter（YAML `[PROP-C01]`）**：仅允许以下键（**禁写** `作者`/`标题`/`DOI`/`链接`/`库内参考文献`）：
  ```yaml
  ---
  类型: "预印本"   # 期刊论文 | 会议论文 | 学位论文 | 预印本（按 template_skeleton.type_label）
  年份: 2026       # 发表年整数；无来源留空
  关键词: ["..."]
  期刊名: "..."    # 仅 journalArticle 保留
  ---
  ```
- **译文版题头（H1 + 译名 + 作者 + 单位）**：
  ```markdown
  # Original Paper Title
  中文译名

  [First Author](mailto:a@b.edu)${}^{1,\ast}$; Second Author${}^{1,2}$

  ${}^{1}$ First Affiliation, City, Country  
  ${}^{2}$ Second Affiliation, City, Country
  ```
  作者、单位照录原文，单位行末加两空格。原文有通讯说明时，在单位后保留角色、作者对应与邮箱。
- **摘要与章节**：译文有摘要写 `## 摘要` 下接首段，无摘要略。保留原文章节层级、已有编号和附录标识，书目标题译为参考文献。相邻 H2→H3、H3→H4、H4→H5、H5→H6 之间无正文时紧接下一行。
- **参考文献**：标题后紧接 Markdown 有序列表 `1. 原条目 ^ref-1`、`2. 原条目 ^ref-2`，条间无空行，DOI 使用可点击链接。
- **混排与块结构**：中文与英文/数字/行内 `$...$` 间**不加空格**（数值与单位如 `100 km` 保留）。
  - **图块**（三行紧贴无空行）：`![[<suggested_asset_bucket_relative>/fig1.png]]` ↵ `**图1：** 题注` ↵ `^fig-1`；此为译文版示例，原文版的标签和引用显示文字均照录源语言。
  - **表块**：编号和源题注写入 Rich Table 的 `title`，围栏外紧跟 `^tbl-1`。每工作表各对应一张源表时，各写 `sheets[].title`；一张源表跨多个工作表时，只写顶层 `title`。保持原列数、合并跨度及锚点。无源题注不造题。
  - **公式**：数学图式完整保留 TeX 行列、箭头与标注。原有式号照录 `\tag{1}`，无原号只加 `^eq-n`。报告分别统计原号和导航锚。
  - **引文**：数字 `<sup>\[[1](<#^ref-1>),[2](<#^ref-2>)\]</sup>` 或 `<sup>\[[1](<#^ref-1>)-[5](<#^ref-5>)\]</sup>`；作者年份 `[Hines (1960)](<#^ref-22>)` / `（[Hines, 1960](<#^ref-22>)）`。
  - **文末**：`---` ↵↵ `## [Zotero Item](zotero://select/library/items/<KEY>)`。


