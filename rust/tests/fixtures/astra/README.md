# Astra 回归样例

本目录保存从 Karaguler 与 Wei（2026）*Persistent Mayer path homology and Mayer path Laplacian*（arXiv:2611.26982v1）摘取的最小回归样例。`paper-regression.json` 同时给出原文结构、正确候选和对应错误候选，供 `rust/tests/astra_regression.rs` 读取。

样例覆盖：

- 交换图的 7 个节点、9 条 `(起点, 终点, 标签)` 边，包括三条从上往下 `G_u` 到 `G_v` 的包含 `i` 和一条对角 `d_{n+N-q}^{N-q}`；错误候选把包含画反，增加 `Ω_{n,q}^N(u,v)`，并漏掉对角映射。
- 正文原号 Proposition 3.1、Corollary 3.2、Proposition 4.1，以及引言中指向它们的交叉引用；错误候选重排为 1、2、1。
- 引言贡献第五项的两条结论：`H_0^{3,2}` 检测首个闭合前馈三角形的接触，最小非零特征值指示仅部分形成的前馈三角形组；错误候选只留下“几乎四倍”。

## 两类复核

`mechanical_checks` 只做机械核对：节点和边集合是否逐项相等、标签是否等于由来源 `kind/number` 生成的字面量、每条引言引用是否等于目标标题、两组标记是否出现。它不判断译义、数学正确性或论证完整性。

`manual_source_review` 记录本代理逐行阅读 `main.tex` 指定范围后手工抄录的依据，并单列未核项。它也不是自动语义判定。运行测试只能证明样例结构和这些字面约束未被改坏，不能证明真实交付笔记的译文正确。

## 运行

```powershell
cargo test --test astra_regression
```