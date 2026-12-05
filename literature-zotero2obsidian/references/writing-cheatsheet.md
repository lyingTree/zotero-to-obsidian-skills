# 文献笔记写作速查

## 1. 处理流程

1. 使用 `ensure-runtime` 返回的运行器。需要接口参数时只查 `describe <operation>`。
2. `user_profile.preflight` 传 `query` 或 `item_key` 和 `create_work_dirs: true`。先读 `config_selection`：`status = "selected"` 时直接采用其模板与术语表，不提问；`requires_user_confirmation = true` 时才用候选一次提问。再从 `result.item_inspection.template_skeleton` 取模板，从 `result.naming_plan` 取笔记和附件相对路径，从 `result.work_dirs` 取工作目录。
3. **源码与术语**：`prepare_source_inventory.prepare_paper`（`compact: true`、`work_dir`、`pdf_path`、`tex_target`、`glossary_path`）。一次读回执中的清稿、`matched-glossary.md` 与拼图，按 **400–600 行大块**通读，不逐段往返取同一来源。
4. **批量裁图**：`crop_batches` 的文件绑定原样作为 `regions`（不重建清单），各批使用独立的拼图文件名。裁图目标须在库外暂存目录，发布复用同一目录。最多每批 32 张，查看拼图并优先检查 `priority_visual_review`，只重裁异常图。SI 图用 `figS1` / `fig-s1`。
5. 按第 2 节分段写完候选稿，核对图注、公式与书目。
6. **机械规范化**：一次 `note_pipeline.process_markdown`（`preflight_resources: true`、`resource_root`、`compact: true`、`write_normalized_to`、`force_lf: true`、`convert_markdown_tables: true`、`strip_display_trailing_punctuation: true`）。有 `tex_structure` 时传 `contract: {schema_version: 1, tex_structure: <文件绑定>}`。调用同时返回 `summary`、完整审计、`normalized` 候选与 `receipt`；按 `summary.failed_checks` 和各类复核样例定位修复，输入变更后才重验。
7. 用户要求入库时，先对照原文贡献、定理原号与交叉引用，逐边核对交换图起点、终点和标签并留行号/边表证据，再调用 `vault_publish.publish_standalone`（`acceptance_receipt` 取 `receipt`，传 `authorized: true`、`asset_source_dir`、`report_output`）。回读后汇报路径、资源数、机械状态、实际复核范围与未核项。

## 2. 模板与排版精确语法（照抄即可）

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
- **摘要与章节**：译文有摘要写 `## 摘要` 下接首段，无摘要略。摘要不编号，其后各章节连续编号，保留原附录标识，译文书目写 `## N 参考文献`。相邻 H2→H3、H3→H4、H4→H5、H5→H6 之间无正文时紧接下一行。
- **参考文献**：标题后紧接 Markdown 有序列表 `1. 原条目 ^ref-1`、`2. 原条目 ^ref-2`，条间无空行，DOI 使用可点击链接。
- **混排与块结构**：中文与英文/数字/行内 `$...$` 间**不加空格**（数值与单位如 `100 km` 保留）。
  - **图块**（三行紧贴无空行）：`![[<suggested_asset_bucket_relative>/fig1.png]]` ↵ `**图1：** 题注` ↵ `^fig-1`；此为译文版示例，原文版的标签和引用显示文字均照录源语言。
  - **表块**：编号和源题注写入 Rich Table 的 `title`，围栏外紧跟 `^tbl-1`。每工作表各对应一张源表时，各写 `sheets[].title`；一张源表跨多个工作表时，只写顶层 `title`。保持原列数、合并跨度及锚点。无源题注不造题。
  - **公式**：数学图式完整保留 TeX 行列、箭头与标注。原有式号照录 `\tag{1}`，无原号只加 `^eq-n`。报告分别统计原号和导航锚。
  - **引文**：数字 `<sup>\[[1](<#^ref-1>),[2](<#^ref-2>)\]</sup>` 或 `<sup>\[[1](<#^ref-1>)-[5](<#^ref-5>)\]</sup>`；作者年份 `[Hines (1960)](<#^ref-22>)` / `（[Hines, 1960](<#^ref-22>)）`。
  - **文末**：`---` ↵↵ `## [Zotero Item](zotero://select/library/items/<KEY>)`。


