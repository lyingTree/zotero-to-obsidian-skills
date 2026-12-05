# Rust 运行入口

## 启动

从同组的 `literature-zotero2obsidian` 目录执行对应命令，将占位符替换为**当前调用技能**的 `SKILL.md` 绝对路径。

- Windows：`& ./scripts/ensure-runtime.ps1 -SkillFile "<当前 SKILL.md 绝对路径>" -Run @('--version')`
- macOS/Linux：`bash ./scripts/ensure-runtime.sh "<当前 SKILL.md 绝对路径>"`

脚本按该文件声明的版本在 `~/.z2o` 校验或更新运行器。Windows 的 `-Run` 返回子命令标准输出，退出码见 `$LASTEXITCODE`。例如传 `-Run @('invoke', $requestFile)` 执行 UTF-8 请求文件。单次子进程的默认超时为 120 秒，可用 `-TimeoutSeconds` 调整。省略 `-Run` 时仅返回已安装程序的普通绝对路径。macOS/Linux 用返回的路径执行。

## 统一协议

每次 z2o 调用在 stderr 末行输出 `z2o_elapsed` JSON 事件和 `elapsed_ms`。保持 stdout 与 stderr 分开，stdout 仍是结果 JSON。 `note_pipeline.process_markdown` / `process_content` 支持 `compact: true`，直接返回 `summary`、候选稿路径、完整回执路径与各阶段耗时。查询现有产物时读取回执。

来源准备传 `compact: true` 时，按返回的文件绑定读取清稿、术语表和完整回执。将 `crop_batches` 中的绑定逐个作为批量裁图的 `regions` 参数。PDF 阶段的页渲染和 OCR 推理耗时包含在逐页处理耗时内。

候选流水线传 `preflight_resources: true` 和实际暂存根 `resource_root`。来源准备返回 `tex_structure` 时，将原文件绑定传入 `contract: {schema_version: 1, tex_structure: <绑定>}`，按 `summary` 处理结构差异与各类提示。遇到 `needs_resources` 时按 `issues` 中的行号与解析路径修复。正式发布时将流水线的 `receipt` 作为 `acceptance_receipt` 传入 `publish_standalone` 或 `commit_markdown`。写库计划改写链接后须重新验收计划候选。

需要精确 schema 时仅按操作名查询，**禁止常规流程整份倾倒 `z2o describe`（注意 `z2o describe` 不支持 `--output` 参数）**：
- `z2o describe`：查看运行器版本及注册的操作清单。
- `z2o describe <operation>`：查询单个操作的位置参数 `args`、关键字参数 `kwargs`、默认值、`request_template` 与核心复合接口的 `parameter_examples`（也可用 `z2o describe --all` 或 `z2o --help`）。
- 只有 `describe` 中注册的操作才能调用。将 UTF-8 JSON 请求写到实际任务文件，或通过标准输入传给 `z2o invoke -`，例如：

```json
{
  "schema_version": 1,
  "operation": "deterministic_stage_checks.author_token",
  "args": [["Smith", "Jones"]],
  "kwargs": {}
}
```

Windows 启动器支持 `$requestJson | & $bootstrap -SkillFile $skill -Run @('invoke','-')`，也可用 `-InputText $requestJson`。多行管道输入按行拼接为 UTF-8。使用 `2> errors.txt` 保存诊断，使用 `$LASTEXITCODE` 读取退出码。需要保留子进程的原始字节或末尾换行时，传入 `-StderrFile $path`；PowerShell 5.1 的 `2>` 使用宿主的文本编码和行结束符。错误流中的诊断也会进入 `$Error`。指定 `-StderrFile` 后，本次调用的 stderr 只写该文件。启动器以 `Continue` 转发诊断，调用方使用 `-ErrorAction Stop` 或 `Continue` 均可获取 stdout 与原退出码。

`-Run $null` 与 `-Run @()` 都传零个参数；`-Run @('')` 传一个空字符串。数组内的 `$null` 元素也各传一个空字符串。

子进程只读取显式提供的 UTF-8 输入。管道忽略 `$null` 元素。省略管道或管道没有非 `$null` 元素（例如 `@() |`、`$() |`、`$null |`、`@($null) |`）时，采用显式的 `-InputText`，以保留调用方提供的文本；若也省略 `-InputText`，则传零字节，即使宿主 stdin 已重定向。管道含非 `$null` 元素（包括空字符串）时，使用管道文本；若同时指定 `-InputText`，启动器在启动子进程前将 `$LASTEXITCODE` 设为 1 并抛出终止错误。`-ErrorAction Continue` 和 `Stop` 均如此。

主进程正常退出后，后台后代可继续运行。继承了 stdout、stderr 的后代会继续持有对应文件；默认的两个临时输出文件在最后一个句柄关闭后删除。

通过 `z2o invoke request.json [--output response.json]`（或 `-o <file>`，也支持 `z2o invoke -` 从标准输入读取）执行（使用已确认的实际可执行文件、请求文件路径）。传入 `--output` 时完整美化 JSON 写入 `<file>`，标准输出只打印紧凑 `saved_output` 回执，避免大 JSON 挤占对话上下文；非终端管道上标准错误自动抑制中间进度刷新。上例只演示虚构姓名接口。非零退出、未注册操作、字段错误、未完成证据或工作流门禁都保持阻断或待核；不从退出码为零推断来源语义通过。路径用实际 Unicode 路径字符串或协议规定的路径对象。所有文件、来源定位、哈希、范围和决定必须来自本次任务，不复制示例值。

## 五阶段驱动脚本

原文 `finish` 使用 `publication_role=source_note`，传入对源核实的 `source_title` 并回读保存 `summary.source_publication`。译前向 `start-translation` 传 `vault_root`、`source_publication`，按返回的 `translation_input` 哈希读取快照。译文 `finish` 传 `publication_role=translated_note` 及同一凭证。更新已发布版本时，同时传该版 `previous_publication`（前次的 `publication_receipt`）与前次回执的 `expected_existing_sha256`。

单篇新任务使用 `scripts/run-paper-stage.ps1`。首轮 preflight 确认 Zotero 条目后，在项目根的 `.z2o_work` 下创建 `<年份>/<第一作者>/<附件资源桶>/<UTC 时间戳及随机后缀>`。年份或作者缺失时使用 `无年份` 或 `未知作者`。条目待确认时返回空 `work_dir` 和检索结果，确定条目后再传 `item_key`。已有工作目录通过 `-WorkDir` 复用。脚本校验 `-Runtime --version`，在工作目录的 `work/stage-runs` 为每次调用保存独立请求和结果，失败时返回诊断。

```powershell
$skill = '<已安装主技能绝对目录>'
$exe   = '<ensure-runtime 返回的 z2o.exe 绝对路径>'
$preflight = & "$skill/scripts/run-paper-stage.ps1" -Stage preflight -Runtime $exe -InputFile '<本次预检输入.json>' | ConvertFrom-Json
$work = $preflight.work_dir
& "$skill/scripts/run-paper-stage.ps1" -Stage prepare   -Runtime $exe -WorkDir $work -InputFile "$work/input-prepare.json"
& "$skill/scripts/run-paper-stage.ps1" -Stage crop      -Runtime $exe -WorkDir $work -InputFile "$work/input-crop.json"
& "$skill/scripts/run-paper-stage.ps1" -Stage finish    -Runtime $exe -WorkDir $work -InputFile "$work/input-finish.json" -Authorized
```

各阶段输入（`input-*.json`）：

| Stage | 必需字段 | 说明 |
|---|---|---|
| finish | 合并 check、publish 输入，省略 acceptance_receipt。传 `link_bibliography: true` 时可选 `references_path` | 自动传递书目链接稿、规范化稿及检查回执 |
| preflight | 无（可带 `query`/`item_key`） | 确认条目后返回 `work_dir`；重跑传原 `-WorkDir`。检查模板、附件目录和 `supplementary_candidates` |
| prepare | `pdf_path` 和/或 `tex_target` | 返回 `crop_batches`、`tex_structure`、`supplementary_sources` 和 `receipt`。PDF 另返回 `engine_comparison` 和 `visual_review_regions` |
| crop | `pdf_path`、`prepare_result` | 先在渲染前验证 prepare 证据回执自身 SHA-256，并按回执 `pdf_layout.source_file.sha256` 核对输入 PDF；再把全部批次文件中的区域逐项对回执 `crop_regions`，最后核对批次声明 SHA-256。任一不一致即停。多批各生成独立拼图 |
| check | `candidate_path`、`prepare_result` | 本次 prepare 有 `tex_structure` 时核对 `path`/`sha256` 并构造 `contract.schema_version=1`；`tex_status` 表示有 TeX 但缺少绑定则停止，不降级为 PDF-only；固定 `compact`、`preflight_resources`、`resource_root`、`write_normalized_to`、`force_lf`、`convert_markdown_tables`、`strip_display_trailing_punctuation` |
| publish | `vault_root`、`candidate_path`、`literature_relative`、`assets_relative`、`note_relative` | 需显式 `-Authorized`；可选 `acceptance_receipt`、`backup_root`、`asset_source_dir`、`report_output`、`expected_existing_sha256` |

`prepare_result` 传本篇 prepare 的 `results` 所列文件，驱动自动解包。check 的 `summary.failed_checks` 给出机械检查代码和位置，`unresolved_items` 指向规范化阶段，`issues` 列出资源问题。候选路径和完整回执见 `summary.candidate` 与 `summary.receipt`。finish 的 `CHECK_BLOCKED`、`PUBLISH_BLOCKED` 在 `detail` 保留对应阶段结果。按诊断修复后再重跑。

publish 要点：候选必须仍是 check 验收时的字节（check 后不得再改）；`acceptance_receipt` 取该次 check 的 `summary.receipt`，驱动会在发布前核对回执中的候选 SHA，不一致直接停止。嵌入链接按库根相对书写（如 `![[文献/attachments/fig1.png]]`），并在 `resource_root` 下放置同相对路径的镜像文件；只写文件名会被拒绝。目标笔记已存在时传 `expected_existing_sha256`；`backup_root` 默认在工作目录 `work/backups`（库外），相对路径统一用 `/`。驱动默认 `disambiguate_conflicts: false`，同名异内容资产会以 `ASSET_CONFLICT` 拒绝且不改候选；只有显式传 `true` 才按 Rust 默认策略自动改名，此时须对改写后的候选重新 check。

## 正文组装与机械验收

| Rust operation | args（依序） | kwargs |
|---|---|---|
| `user_profile.preflight` | 无 | `skill_root`（支持仓库根目录自动钻取）、`query`、`item_key`、`zotero_storage_dir`、`create_work_dirs`（默认 `false`；单次返回档案+Zotero+模板骨架+`naming_plan`+工作目录） |
| `prepare_source_inventory.prepare_paper` | `work_dir` | `pdf_path`、`tex_target`、`glossary_path`、`render_pages`（默认 `"auto"`）、`dpi`、`expected_pdf_sha256`、`arxiv_timeout_seconds`、`compact`（一站式 TeX+`pdf-inspector` 预检+PDF 版面+`ocr-verify-sheet.png`+`figure_candidates`+`matched-glossary.md`） |
| `prepare_source_inventory.inspect_pdf_quality` | `source_pdf` | `expected_source_sha256`（纯 Rust `pdf-inspector` + `lopdf` Type-3/CMap/乱码/表格/多栏诊断） |
| `prepare_source_inventory.fetch_arxiv_tex` | `target`（arXiv ID/URL/DOI/item JSON）、`destination` | `source_id`（默认 `"main"`）、`pdf_path`、`timeout_seconds`、`compact`（默认 `true`） |
| `prepare_source_inventory.prepare_pdf_layout` | `source_path`、`destination` | `source_id`、`render_pages`（`selective`\|`all`\|`none`，默认 `selective`）、`dpi`、`expected_source_sha256`（含 `pdf_quality`、`visual_required_items`、`ocr_verify_sheet`、`figure_candidates`） |
| `prepare_source_inventory.prepare_sources` | `source_pdfs` 映射对象（支持 PDF/DOCX/HTML/EPUB/ODT/TXT/MD，如 `{"main": "<文件路径>"}`）、`work_directory` | `source_roles`、`glossary_path`、`dpi`、`ocr`（按实际需要） |
| `pdf_image_objects.render_page_regions_batch` | `source_pdf` | `regions`（数组，含 `page_number`/`bbox`/`destination`/`transparent`/`auto_trim`/`label`）、`overwrite`、`contact_sheet_destination`、`contact_sheet_columns`（单会话批量裁图并输出序号拼图） |
| `pdf_image_objects.render_page_region` / `inspect_crop_boundaries` | `source_pdf` | `page_number`、`bbox`、`coordinate_system`、`destination` / `context_destination`、可选 `overwrite`、`transparent`（默认 `true`） |
| `pdf_image_objects.render_pdfcraft_region` | `source_pdf` | `page_number`、`bbox`、`coordinate_system`、`destination`；`transparent` 默认 `true`，保留透明背景，不合成白底 |
| `prepare_source_inventory.inspect_tex_source` | 实际 `.tex` / `.zip` / `.tar` / `.tar.gz` / `.gz` 路径 | `source_id`（必填）、`expected_source_sha256`（可选） |
| `prepare_source_inventory.prepare_tex_source` | 实际源码路径、证据目录 | `source_id`（必填）、`expected_source_sha256`（可选） |
| `note_pipeline.prepare_content_job` | 实际 plan、sources、output_root | 无 |
| `note_pipeline.process_content` | plan、实际 content、output_root | `contract`、`resource_root`、`write_normalized_to`、`strip_display_trailing_punctuation`、`force_lf`、`convert_markdown_tables` |
| `note_pipeline.process_markdown` | 实际 source_path、output_root | `contract`、`resource_root`、`write_normalized_to`、`strip_display_trailing_punctuation`、`force_lf`、`convert_markdown_tables`（精简 `normalization.json` 并将详细缺项摘要输出到 `summary`） |
| `render_note.render_note` / `normalize_note.normalize_note` / `accept_note.accept_note` | 按当前实际接口与来源合同 | 不伪造来源 |
| `validate_delivery.validate_delivery` | 实际 manifest_path | 无 |
| `lint_presentation.lint_file` | 实际候选路径 | 无 |
| `complete_workflow.*`（仅旧工作目录恢复：`resume_workflow` / `set_naming_plan` / `bind_candidate` / `write_manifest` / `set_vault_write_scope`） | 实际 run_path 等 | 仅用于已有 `complete_pdf_candidate_v1` 目录恢复 |

仅在候选版本固定后绑定。写交付索引前，运行入口检查实际附件、目标路径，以及来源清单引用的验收台账；未通过的预检不改动台账。相对路径以各自记录所在目录解析。首次绑定与写索引分别原子落盘，不是跨文件原子操作；如中断，保留台账目录中 `.z2o-workflow-manifest-*` 的恢复记录，按 `plan.json` 对照实际哈希后再处理，不覆盖期间的外部修改。

不得把局部机械结果替代完整交付验收。先核定实际来源和独立合同，再调用；旧 schema 不兼容时保留原始记录并阻断。

## 翻译复核

先以 `prepare_translation_review.prepare_translation_review` 建立真实骨架。`args` 依次为实际 inventory_path、candidate_path、output_path；`kwargs.unit_ids` 必须为实际选定来源单元，`glossary_path`、`candidate_locations` 按实际需要填写。

后续 `translation_review_tasks.next_review_task`、`translation_review_tasks.require_unit_records`、`translation_review_writer.ReviewWriter.*`、`translation_review_writer.UnitReview.*`、`translation_review_writer.TermReview.*` 均使用实际 prepared_path 和完整 decisions 数组作为前两个参数（首次未有决定可使用空数组）。每次选择/记录必须由实际来源支持，按对应操作传入命名参数；保留返回的真实决定记录及选区，不手造完整台账。`require_unit_records` 另需 `kwargs.unit_id`。选择源/候选位置使用 `translation_review_writer.select_source` / `select_candidate`，另需 unit_id 和 selector；追加决定使用 `append_decision` 的 command。

如果一个原样片段在允许范围内重复，先用行段缩小范围，再显式填写从 1 开始的 `selector.occurrence`。工具将候选原样片段与 `char_range: [start, end]` 一起记录；此范围用全文从 0 开始的 Unicode 码点（不含结尾），不是 UTF-8 字节，不能手写或改动它来迁移旧结论。保存或回读时，验证器会按实际文件重新核对字符、行段和所属单元。后续判断传回选择结果中的 `selector`，不要把 `locator` 或渲染后的译文当作原文选择条件。

使用 `translation_review_writer.save_decision_draft`（kwargs.output_path）保存增量，`restore_decision_draft`（args: 实际 draft_path）恢复；`translation_review_writer.save_review`（kwargs.output_path，可选 terminology_path）保存审阅。最后 `validate_translation_review.validate_translation_review` 接收实际审阅路径及可选 inventory_path、candidate_path。逐方法参数与证据内容以实际实现及证据约定为准；未覆盖或不兼容时保持待核。

## 其余机械操作

| 步骤 | 主要 Rust operation 命名空间 |
|---|---|
| 用户状态配置 | `user_profile.preflight`、`user_profile.locate`、`user_profile.load`、`user_profile.save`、`user_profile.patch`（固定写入 `~/.z2o/profile.json`）、`user_profile.migrate_legacy`（把旧版技能目录 `user/profile.json` 一次性迁移到 `~/.z2o`，只读旧文件、不写技能树） |
| Zotero 只读检查 | `zotero_local.search_items`、`zotero_local.inspect_item`、`zotero_local.catalog`（全库或大结果建议传入 `output_path` 落盘） |
| Zotero 子笔记同步 | `zotero_local.sync_child_note`（依次提供 `library_type`、`library_id`、`parent_key`、`sync_id`、`html_path`；默认预检，`authorized: true` 写入；更新需提供已核实的 `expected_version` 和 `expected_server_id`） |
| 文件名 | `format_helpers.build_naming_plan`、`format_helpers.validate_naming_plan` |
| 属性、来源绑定和回读 | `deterministic_stage_checks.*` |
| 来源、草稿队列与图件 | `prepare_source_inventory.*`、`docx_source_inventory.*`、`pdf_image_objects.*`、`draft_queue.*` |
| PDF 质量预检、内置 PP-OCRv6 与零乱码核对 | 见[PDF 质量预检、内置 PP-OCRv6 与零乱码视觉核对指南](ocr-and-minicpm.md)（10 个 `prepare_source_inventory.*` 操作） |
| 表格、图件与篇内锚 | `format_helpers.build_rich_table_block`、`format_helpers.new_figure_table_anchor`、`format_helpers.plan_supplement_figure_caption` |
| 原文草稿、全库书目与回读 | `prepare_source_inventory.draft_from_tex`、`vault_library.match_zotero_catalogs`、`vault_publish.verify_bilingual_pair`，均可用 `z2o stage` 调用。 |
| 库内链接身份 | `vault_library.index`（支持 `use_cache: true` 目录指纹缓存与 `output_path`）、`vault_library.match_reference`、`vault_library.match_references_batch`（批量 O(N+M) 匹配） |
| 写库与恢复 | `vault_publish.publish_standalone`（一步预检+`asset_source_dir` 扁平资产查找+冲突消歧+事务写入+生成 `report.md`）、`vault_publish.plan_standalone`、`vault_publish.plan`（legacy）、`vault_publish.commit_markdown`、`vault_publish.rollback` |

表中的 `*` 仅表示命名空间，不可作为实际 operation。只调用 `describe` 中的精确名称。库内操作需明确本地库和真实文件，写入需明确授权、完整实际写前条件、备份及回读。不得用独立 Markdown 模式绕开完整文献门禁。

Windows 的 `runtime-state-path.ps1` 分别验证两种超时行为。1 秒用例检查启动器报告超时且主进程已经退出。10 秒用例在前 8 秒内核对后代写入的本轮随机标记、PID 和进程创建时间，并打开存活进程的句柄，随后检查超时清理使该进程退出。使用 `-TimeoutRounds` 可在每种路径长度下重复两个用例，输出每轮毫秒耗时。

Windows 上，Vault 边界以已存在祖先的卷序列号和文件索引判定。未创建的尾部逐分量去除末尾 ASCII 空格和点，使用 Windows 序数忽略大小写比较（CompareStringOrdinal），保留多码点拼写差异。

`z2o stage clean-pages <project> <工作目录名> <visual-review-regions.json>` 列出经哈希核对的页面预览。使用 `work_dir` 的最后一级名称。复核和发布完成后可加 `--apply` 清理。草稿、回执及回滚资料可继续使用。
