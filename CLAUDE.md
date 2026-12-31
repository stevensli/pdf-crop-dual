# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## 项目简介

pdf-crop-dual 是 Rust 命令行工具：裁剪「双栏」PDF（左栏原文、右栏译文）中间的空白带，将右栏左移使两栏相接，输出宽度变窄的新 PDF。检测到空白的页面采用「格式保留式」重写：直接改写页面级内容流，左侧墨迹原样、右侧墨迹物理左移 cut，原有 Form XObject 结构不动、内容只存在一份（文本层不翻倍，PDF 编辑工具中段落不被拆块）；Form 联合墨迹跨带（同一 Form 内混有左右两团内容，如 BabelDOC 翻译件）时**下探 Form 内容流就地重写**（右侧内容在 Form 流内物理左移，仍保持内容单份）；不可重写时按页回退传统方案（整页封装新 Form + clip 绘制两次）。代码分两部分：`src/lib.rs`（PDF 内容分析：对象访问、矩阵几何、字体宽度、内容流词法器与 `Walk` 遍历、`detect_gap`、`rewrite_page` 重写器）与 `src/main.rs`（CLI、两遍算法的并行编排与页面重建），依赖 lopdf 0.48、anyhow（顶层错误处理）与 rayon（逐页并行，见「架构」节）。代码注释和输出信息使用中文，修改时保持一致。

## 构建与运行

```bash
cargo build
cargo run -- <输入.pdf> <输出.pdf> <要裁剪掉的空白宽度(pt)>
```

- `test.pdf` 是测试文件：74 页，页面 1008×661.5pt，每页由两个 504pt 的 Form XObject 组成（左栏英文、右栏中文，右栏经 `Matrix [1 0 0 1 504 0]` 定位）；第 30/48/74 页为空白页（无空白检测→传统方案）；左栏内容约 [72, 432]，右栏约 [566/576, 935–944]，真实空白带约 123–140pt
- `homlp.pdf` 是 BabelDOC 翻译的真实文档（875 页、73MB，已被 .gitignore 忽略、不提交）：第 12 页为「纯空格残影串」案例（右栏原点处 `( )Tj` 空格串把左栏 Form 墨迹右缘拉进移除带）、第 169 页为「包装 Form 下探」案例（外层 Form 仅 `q /FI Do Q` 包装、内层 Form 混有左栏正文与右栏语法高亮代码副本）；e2e `--ignored` 测试 `e2e_homlp_descent_pages_12_and_169` 在文件存在时验证这两页（homlp.pdf 不存在时自动跳过）
- 成功保存输出后打印「处理总结」：总页数/重写/回退/跳过计数、**实际裁剪宽度**（指定值超过实际最窄空白时说明收敛）、回退页面逐页列出原因（`build_summary` 纯函数生成，原因文本来自重写器回退时记录的首个触发点）
- 部分页的**页面级**内容流不止两个 `Do`，还含直接绘制的内容（重写器必须全部支持，见「第二遍」节）：语法高亮代码文本块（`Tf/Td/Tm/Tj` 混用 + 块内 `rg`/`g` 颜色操作、第 6/9 页块内还有 `i` 平坦度）、小路径装饰（圆形/数字字形，`m/l/c/h/f/S` + 嵌套 `q cm … cm … Q`）、`/TouchUp_TextEdit MP` 标记内容（第 6/9/46 页）
- 测试套件见「测试与验证」节（tests/ 目录，`cargo test` 一键运行）

## 测试与验证

测试全部位于 `tests/` 目录（src/ 内不含测试代码；测试所需的 lib 私有项已加 `pub`，main.rs 的 6 个纯函数已迁入 lib）：

```bash
cargo test                  # 全量：单元测试 + 集成测试（209 项，约 25 秒）
cargo test -- --ignored     # 追加 e2e 像素深检：test.pdf 全 74 页 + homlp 第 12/169 页（约 80 秒）
```

- 单元测试：`geometry.rs`（矩阵/裁剪）、`lexer.rs`（词法器、孤立分隔符进度保护、EOF 与词法错误标记区分）、`fonts.rs`（字体宽度与 advance、CID `/W` 扁平数组状态机解析、间接 `Widths`/`W`/`DW` 解引用与内联字体）、`object_access.rs`（MediaBox/Resources 解析、多级 `Parent` 继承、严格 `page_content_decoded`）、`detect_gap.rs`（空白判定）、`walk.rs`（Walk 墨迹区间口径、连续显示文本矩阵前移、纯空格显示不计墨迹、重复 Form 逐次量测与自引用防环）、`rewrite.rs`（重写器分类/移位/回退及回退原因、Form 跨带下探就地重写与守卫、跨页共享 Resources 下探守卫、下探子重写器继承调用方 Resources、BMC 回退、整数操作数形式、词法错误截断回退、`Do` 无法分类回退、`v`/`y` 两点平移）、`main_logic.rs`（收敛算法/总结文本/传统方案内容流/页面框/数值规范化、宽度参数校验、间接 `/XObject` 注册、继承 CropBox 收窄、`/Rotate` 跳过判定与 `prune_unreferenced` 孤儿清理）
- 集成测试 `e2e.rs`：CLI 参数与收敛行为、输出页框、格式保留结构（gap 页不新增 XObject、回退页 2 个 Do + 裁剪在 cm 之前）、gs 文本层 1×/2×、gs 像素级「输出 == 原始页手工裁剪」全等、homlp 下探页 12/169 验证（回退清单不含两页 + 第 169 页打印下探信息 + 像素/文本层全等）、并行确定性（同输入两次运行输出逐字节一致）、扫描剔除页进入总结跳过清单（计数对账：总页数 = 重写 + 回退 + 跳过）、空白页与无空白内容页的回退原因分别措辞、CropBox 为检测基准、`/Rotate` 90 度页跳过与 180 度照常处理；gs 或 homlp.pdf 缺失时对应项自动跳过
- 手工验证（调试用）：`gs -dNOPAUSE -dBATCH -sDEVICE=pgmraw -r72 -sOutputFile=/tmp/x-%d.pgm <file.pdf>`（72dpi 使 1px=1pt；PGM P5 头含 # 注释行需逐 token 跳过）；文本层用 `-sDEVICE=txtwrite`，过滤 `[ \t\r\n\x00-\x1f]` 后数码点。系统只有 gs，没有 pdftoppm
- 页面结构调试工具见 `examples/README.md`

## 架构（src/main.rs 约 591 行 + src/lib.rs 约 3138 行）

`main.rs` 的 `main()` 只做顶层错误处理（anyhow：出错时以 `{e:#}` 单行打印上下文链并退出码 1，不再裸 `expect`/panic）；实际编排在 `run() -> anyhow::Result<()>`，采用「**并行只读分析 + 按页序串行写回**」的四段结构（rayon，默认线程数 = CPU 核数，可用 `RAYON_NUM_THREADS` 调整）：

1. **第一遍扫描（并行）**：`scan_page` 逐页只读分析（`Walk` + `detect_gap`），产物 `ScanResult { page_num, plan, skip_reason, logs }`；单页失败优雅跳过（plan=None、skip_reason 记录原因）。被剔除的页在第二遍按页序合成 `PageOutcome::Skipped`（原因 = skip_reason）进入总结跳过清单，保证总结计数对账（总页数 = 重写 + 回退 + 跳过）。日志行不直接打印，收集后经 `emit_logs` **按页序**输出。内容流经严格解码 `page_content_decoded`（任一流缺失/非流/解压失败即剔除页，不用 lopdf `get_page_content` 的压缩字节回退）；检测基准取可见页框（页本地或继承的 `CropBox` 优先于 `MediaBox`）；`/Rotate` 90/270 度（或非数字）页面直接剔除——水平平移会变成视觉竖直平移（0/180 度几何安全，照常处理，见 `blocked_rotate_angle`）。宽度参数经 `parse_gap_width` 校验（拒 `NaN`/`inf`/非正值）
2. **`compute_cut`（串行，极轻）**：全局收敛点，必须在两遍之间
3. **第二遍阶段一 `plan_page`（并行）**：逐页计算移除带（`removal_band`）、`gap` 为 `Some` 时尝试 `rewrite_page_with_guard` 并重写器产物**就地编码**为新内容流字节；跨页共享的 `OnceLock<DescendGuard>` 由 run() 创建、传入每页（首次真正下探时才惰性构建，见「Form 跨带下探」）；重写失败或未检测到空白时经 `build_fallback_work` 并行构建回退用 Form 流与裁剪内容流。产物 `PageWork`（`Skipped`/`Rewritten { encoded, form_updates }`/`Fallback { reason, page_dict, form_stream, encoded_crop }`）；致命错误（获取页面对象失败）存入 `PlanResult.work` 的 `Err`，不在线程内上抛
4. **第二遍阶段二 `apply_page`（串行写回）**：按页序逐页 `emit_logs` 后写回文档——`form_updates` 就地改写 Form 流（替换 `st.content`、删 Filter/DecodeParms、设 Length，后续 `doc.compress()` 会重新压缩）、`add_object` 登记新内容流、`register_form_xobject` + `update_page_boxes` 更新页框；`pr.work?` 在此按页序传播致命错误（与串行运行的中断语义一致）；`form_updates` 写回目标缺失或非流时打 stderr 警告（不中断——规划阶段刚验证过该对象是流，此分支实际不可达，警告仅作兜底）。返回 `(PageOutcome, 旧内容流 ID 列表)`（`Rewritten`/`Fallback`/`Skipped` + 原因）；全部页面写回后由 `prune_unreferenced` 一次性删除引用计数为 0 的旧内容流孤儿（只做 `doc.objects.remove`，绝不改写引用；共享内容流计数 > 0 时保留）

之后 `doc.compress()` 后经同目录临时文件 `rename` 原子保存（保存失败清理临时文件、输入=输出时中途失败不丢原文件）→ 打印 `build_summary` 总结。并行的正确性前提：lopdf `Document` 是纯数据容器（自动 `Sync`），并行阶段只经 `&Document` 读取（`get_object`/`page_content_decoded`/`rewrite_page` 等均为 `&self` 口径）；一切 `&mut Document` 变更集中在串行阶段且按页序，`add_object` 顺序分配 ID 保证**输出与串行实现逐字节一致**（homlp.pdf 875 页已验证 cmp 全等；单线程/3 线程/8 线程输出亦一致）。homlp.pdf 实测：并行两阶段较串行快约 7×（扫描 684→104ms、规划 784→113ms），整体 wall time 1.6s→0.65s；字体缓存与区间表优化后 homlp 875 页整体约 0.32s（release，8 线程）；实测 thin LTO 对本工作负载（I/O+压缩Bound）无收益，未引入 `[profile.release]`。输出比输入大 1–2% 的主因是 lopdf `save` 不写 ObjStm（输入 609 个对象流、输出 0 个），三者共性，非孤儿流——`prune_unreferenced` 仅回收旧内容流孤儿（homlp 约 −375KB）。内容分析机制（`Walk`、词法器、字体宽度、`detect_gap`、重写器、对象访问助手）与 6 个纯函数（`compute_cut`/`build_summary`/`build_form_stream`/`build_crop_content`/`register_form_xobject`/`update_page_boxes`，为测试迁入 lib）在 `lib.rs`，main 导入 `DescendGuard`/`PageOutcome`/`PageOutcomeKind`/`SharedFonts`/`Walk`/`blocked_rotate_angle`/`prune_unreferenced`/`build_crop_content`/`build_form_stream`/`build_summary`/`compute_cut`/`detect_gap`/`get_mediabox`/`get_page_box`/`get_resources`/`page_content_decoded`/`page_resources_dict`/`parse_gap_width`/`register_form_xobject`/`rewrite_page_with_shared`/`update_page_boxes`，其余编排逻辑（含并行分段）留在 main。

**第一遍：空白检测（`scan_page`，并行）**
- 每页取严格解码的合并内容流（`page_content_decoded`）与 Resources，`Walk` 遍历内容流收集墨迹 x 区间
- `Walk` 跟踪：q/Q 图形状态栈、CTM（`cm` 与 Form Matrix）、文本状态（BT/ET、Tm/Td/TD/T*、TL/Tf/Tw/Tc/Tz）、路径坐标（m/l/c/v/y，绘制操作 S/f/… 时汇总为区间，W/n 丢弃）、`Do`（Form XObject 递归进入并应用 BBox 裁剪；Image XObject 按单位正方形）。操作分派在 `Walk::exec`，按类别分为 `exec_state`/`exec_path`/`exec_text`（文本再按定位/显示分派到 `exec_text_move`/`exec_text_show`）；Form 递归在 `walk_form`。文本状态分行矩阵 `tlm` 与当前矩阵 `tm`：定位操作同时重置二者，显示操作只前移 `tm`（与重写器 `check_and_advance` 同口径，同一行内连续 `Tj`/`TJ` 逐串量测）；`seen_forms` 是递归栈集合（进入插入、退出移除），防环与重复 `Do` 逐次量测兼得
- 文本宽度计算：Type1 用 `FirstChar`+`Widths`；CID(Type0) 用 DescendantFonts 下 CIDFont 的 `/W`+`DW`——`/W` 按 PDF 32000 §9.7.4 是**扁平数组**（数字与宽度数组在顶层交替），由 `parse_w_array` 状态机解析，支持 `c [w1 w2 ...]` 与 `c1 c2 w` 两种可混用形式（区间逆序自动交换）；无宽度信息时回退 1em（对内容是保守方向：过估只会欠裁/回退，不会切到真墨迹；但**左栏侧过估会把墨迹右缘推进空白带**，空白被误判偏窄、cut 收敛偏小——ahdual.pdf 教训：旧实现只挑 W 里的数组子元素解析，扁平形式下 CID 数字全丢、宽度全落 1em，左栏墨迹右缘被 Form BBox 截断在 540，真实 199pt 空白带误判为 68pt，全书 cut 从 ~133 收敛到 67）。`FirstChar`/`Widths`/`W`/`DW` 及其数组元素均可为间接引用（逐元素 `deref_num`/`deref_array` 解引用后解析，不克隆整表）；`/Font` 条目可为内联字典（`resolve_font` 直接构建，间接引用走本地缓存，未命中再查文档级 `SharedFonts` 共享缓存——并行阶段跨页复用，构建在锁外完成）。`FontInfo::Cid` 存**规范化区间表**（按 lo 升序、互不重叠、相邻等宽已合并，`normalize_ranges` 以 lo/hi+1 事件扫描 + 激活堆 O(n log n) 构建，重叠时后者覆盖前者，`glyph_width` 二分查找）：不按 CID 展开——全 CID 空间区间逐 CID 展开成哈希表时单次构建达数万次插入，逐页重建曾把 homlp 处理拖到 6.6s。advance 计算（`str_advance`/`tj_advance`）与字体解析（`resolve_font`）是 `Walk` 与重写器共用的自由函数（口径单点实现），两侧只保留同名薄封装
- `detect_gap`：页面中线左侧区间的最大右缘 = 空白左界，右侧区间的最小左缘 = 空白右界；有内容横跨中线或空隙 < 10pt 判为无清晰空白；两侧各留 2pt 安全余量
- 实际移除宽度 `cut = min(用户指定宽度, 所有页最小空白宽)`，保证所有输出页宽度一致

**第二遍：内容重建（阶段一 `plan_page` 并行规划 + 阶段二 `apply_page` 串行写回，双路径）**

*路径 A（优先，`gap` 为 `Some` 时先尝试）：`rewrite_page` 格式保留式重写，返回 `Result<RewriteOutcome, String>`（`RewriteOutcome { content, form_updates }`）*
- 逐操作按**设备空间 x 范围**分类：右缘 < band_left → 原样；左缘 > band_left + cut → 整体左移 cut；跨越移除带 → 整页回退路径 B（Form 跨带先尝试下探，见下）
- **Do（Form）**：临时 `Walk` 子遍测其真实墨迹范围（`w.ctm = form矩阵·ctm`，文本状态与字体缓存继承，口径与空白检测一致；空墨迹原样通过），全右则包 `q cm(1,0,0,1,wx,wy) Do Q`，**Form 内部流不动**（格式保留的关键）；Image 按单位正方形四角·(Matrix·ctm)。**Form Resources 解析（Walk 与重写器同口径）**：Form 自身 `/Resources` 优先，缺失时回退调用方（页面级）Resources——PDF 规范的资源继承规则；不回退时嵌套 `Do` 既量测不到墨迹也移不了位，会静默产出坏页（嵌套内容留在移除带内或被误判「全左」不下探）。**无法分类的 `Do` 一律回退**（缺名称/无 Resources/条目未找到/非字典/未知子类型/内联 Form/流解压失败）：原样发射会让右侧墨迹不平移、留在移除带内。流解压统一经 `decompress_stream` 校验（声明了 `/Filter` 但解码为空而原始字节非空视为失败——lopdf zlib 解码对损坏输入容错返回 `Ok(空)`，只看 `Err` 抓不住）
- **Form 跨带下探（`descend_form`）**：Form 联合墨迹跨带（同一 Form 内混有左右两团，如 BabelDOC 把右栏副本混入左栏 Form）时，创建子 `Rewriter`（ctm = Form矩阵·当前CTM、文本状态继承、共享 `DescentCtx`）递归处理 Form 内容流：右侧内容在 Form 局部坐标中物理左移。子重写器 `modified` 标志为 true（确实发生移位）才登记就地重写——纯包装 Form（如 `q /FI Do Q`）不重写、其 Do 调用点两侧都原样发射；`form_updates: Vec<(ObjectId, Vec<u8>)>` 由 main.rs 的 `apply_page`（串行写回阶段）写回（替换 `st.content`、删 Filter/DecodeParms、设 Length，后续 `doc.compress()` 会重新压缩）。守卫（不满足则保守回退、原因记录首个触发点）：循环引用（`ctx.path` 含目标 Form）、下探嵌套超 `MAX_FORM_DESCENT`(8，与 Walk 的 Form 深度上限一致)、同一 Form 在本页被多次下探（就地重写无法为多个 Do 提供不同平移）、**下探链上任一 Form 全文档引用计数 ≠ 1 或 Resources 可达页面数 ≠ 1**（由 `DescendGuard` 统一判定：构建时一遍深扫 doc.objects 统计全部引用计数 + 逐页沿 Resources 树收集可达对象集（`/XObject` 条目递归进带自身 Resources 的嵌套 Form，reach 集兼作 visited 防环），查询 O(1)；经 `OnceLock` 跨页共享、首次真正下探时惰性构建，无下探的文档不付构建成本。引用计数守卫防同一 Form 被多处引用；**页面可达守卫防跨页共享/继承的 Resources 字典引用的 Form——此类 Form 引用计数仍为 1 却可能被多页下探，就地重写会污染其他页面**（仅靠引用计数挡不住，审查发现的盲区））；子重写器失败时冒泡其内部首个原因（比笼统「跨带」更具体）
- **纯空格显示不计墨迹（`space_only`/`str_is_spaces`）**：BabelDOC 残影——右栏原点处有 `(     )Tj` 纯空格串，若计入区间会把左栏 Form 墨迹右缘拉进移除带（homlp 第 12 页根因）。Walk 与重写器同口径：Tj/TJ 操作数全为空格时不推区间、不校验范围，但**文本矩阵照常前移**保持流动链；TJ 混合数组（含可见字形）正常计入
- **文本块（BT..ET）**：缓冲整块，逐显示操作（Tj/TJ/'/"）校验范围不跨带；`Tm` 的 e/f 加 CTM 逆修正（文本原点 (e,f) 不受 Tm 线性部分影响）；`Td/TD` 的 δ 加 `(s_t - s_p)` 文本空间修正（偏移经行矩阵线性部分缩放）；`T*`/`'`/`"` 无/少操作数，**分解改写**为 `Td(δx, -TL+δy)`（`"` 先补发 `Tw`/`Tc`）；无 Tm/Td 的右侧块由 `ensure_block_position` 合成 Tm 携带移位
- **路径**：按子路径累积（`m`/`re` 起新子路径），终结操作（S/f/…/W/n）时逐子路径分类，右侧子路径的构造坐标加操作空间平移 `(-cut·ctm.d/det, cut·ctm.b/det)`；`h` 不增点
- 文本块内允许颜色/线条外观/平坦度/渲染模式/标记内容操作（`g/rg/i/Tr/Ts/MP/…`）原样入缓冲；**ET 必须发射**（历史 bug：漏发 ET 使 gs 把后续路径操作当作文本对象内操作而丢弃绘制）
- **数值操作数规范化（`num_to_obj`/`f64_to_obj`）**：整数值一律写整数形式（`Object::Integer`）。PDF 规范要求 `J`/`j`（线帽/线连接）操作数为整数，gs 对 `1.0 J` 报「found real number when expecting int」并标记文件有错（lopdf writer 对 `Object::Real` 恒补 `.0` 保证回读为 Real，故必须在本侧规范化）；非整数仍经 `From<f32>` 加宽写最短可回读十进制。`add_to_real`/`shift_path_op` 对 Real/Integer 皆可移位（读取经 `read_num_obj`、结果经 `f64_to_obj` 规范化重写），零分量跳过
- 回退触发：内联图像 BI、未知操作（含带字典操作数的 BDC/DP/sh/BMC，词法器无法重发字典——BMC 曾误在放行清单，裸重发产生非法 PDF，已移出）、块内 cm/q/Q/BT、任何范围跨带（Form 跨带下探失败时）、退化矩阵、BT 未闭合、畸形操作数（如 `"` 缺字符串，`note_reason` 记录具体原因）、**词法错误**（`Tok::error` 标记：`next_item` 的 `None` 兼表 EOF 与错误，`Rewriter::run` 遇错回退而非以处理前缀冒充成功；词法器对孤立分隔符/空名称/字典键未推进一律以 `Err` 截断，保证每个解析循环都有进度）
- 回退时 `rewrite_page` 返回 `Err(原因)`：各触发点经 `note_reason` 记录**首个**失败点（含具体坐标/带范围，如「子路径横跨移除带：x=[lo, hi]，带=[l, r]」），供总结输出
- 重写成功时不创建/注册任何 Form XObject，直接以重写结果为新 `Contents`（下探页另有 `form_updates` 就地改写既有 Form 流）
- 已知限制：文本块原点（Td/Tm 的 e）落在移除带内仍回退（纯空格块的原点落带情形不触发）；下探子重写器继承父级 Resources 解析字体，共享 Resources 的残余风险与 pdfgutter 方案相同（接受）

*路径 B（回退）：传统 clip 方案*
- `build_form_stream` 将原页内容流封装为新 Form XObject（BBox = 原页面框，Resources 从页复制），`register_form_xobject` 注册进页面 `/Resources /XObject`
- `build_crop_content` 构建新内容流：左半 `clip [x1, band_left]` + Do；右半 `clip [band_left, x2-cut]` + `cm(-cut)` + Do
- 输出内容存在两份（clip 隐藏一半），文本层 2×——仅作回退，检测到空白的页面应尽量走路径 A

两条路径共用 `update_page_boxes`（均在串行写回阶段调用）：更新页面 `Contents`/`MediaBox`（新宽 `x2-cut`）与页框继承处理——`CropBox` 页本地或继承任一存在时写页本地收窄版（`x_max` 钳制到新右缘、其余三边保留，不把窄 CropBox 撑回整幅）；`TrimBox`/`BleedBox`/`ArtBox` 页本地删除、仅继承且超出新右缘时物化收窄副本。`register_form_xobject` 遇间接 `/XObject` 先解引用克隆既有条目再并入新条目（不丢既有条目）。移除带位置（`removal_band`，规划与回退构建共用同一口径）：检测到空白时居中于检测到的空白带；未检测到时退回页面对称（以页面中心为心）。页树继承 `page_inherit` 沿 `Parent` 链递归上溯（多级页树 + 防环），`MediaBox` 校验长度为 4 且元素解引用。

**处理总结**：`apply_page` 每页产出 `PageOutcome`（`Rewritten`/`Fallback`/`Skipped` + 原因），main 收集后在「完成」消息后打印 `build_summary` 文本：总页数/各类计数、实际裁剪宽度（指定值超过实际最窄空白时注明收敛）、回退页与跳过页逐页列出原因（未检测到空白的回退页原因为「未检测到中间空白，按页面对称处理」；**整页无墨迹的空白页**单独措辞「空白页（无墨迹），页宽随全书对齐」——机制仍是页面对称移除带，仅措辞不与「有内容但未检测到清晰空白」的内容页混淆，`PagePlan.blank` 由 `scan_page` 按 Walk 墨迹区间为空判定）。下探重写的页在逐页日志中额外打印「第 N 页：内层 Form 下探重写（M 个 Form 流就地平移）」，便于核对 `form_updates` 写回。

## 关键不变量（历史 bug 根因，改动时务必保持）

- **裁剪矩形必须在 cm 之前定义**（路径 B）：clip 区域以执行 W 时的坐标系为准，若先写 cm 平移，裁剪区会随内容左移 cut，导致右栏右缘每页被切掉 cut 宽度（本工具最初的 bug）
- **空白比指定值窄时必须收敛**（`cut = min(...)`），否则移除带右缘伸入右栏切掉内容
- `Mat` 用行向量约定 `p·M`；`mul(m1, m2)` 表示先应用 m1 再应用 m2；`cm` → `ctm = mul(m, ctm)`；文本→设备坐标 `ptm = mul(tlm, ctm)`
- **页面内容只允许存在一份**：检测到空白的页面输出不得把原内容封装 Form 再绘制两次（clip 方案的 2× 文本层会让 PDF 编辑工具把段落拆成独立文本块——本工具要解决的核心症状）
- **重写器分类口径必须与 `Walk` 一致**：Form 墨迹范围用 `Walk` 子遍量测、文本 advance 用同一套字体宽度逻辑，否则分类与 `detect_gap` 的「带内无墨迹」保证脱节
- **Walk 路径点集为累积语义**：`m`/`re` 追加子路径、`l`/`c`/`v`/`y` 追加点，绘制终结（S/f/B/…）汇总全部子路径后清空、`W`/`W*`/`n` 丢弃——与重写器多子路径累积口径一致；「多子路径共享一次绘制终结」（如两个矩形一次 S 描边）的内容按全部子路径量测墨迹范围（旧实现 m/re 替换式只量测最后一条子路径，会欠量测此类内容致 Form 误判「全右」）
- **Td 偏移在文本空间**（经行矩阵线性部分缩放，`Walk` 与重写器同口径）；而 **Tm 的 (e,f) 原点不受 Tm 线性部分影响**，其移位修正只取 CTM 逆 `(s·ctm.d/det, -s·ctm.b/det)`，Td 的修正才用 ptm 逆
- **ET 必须发射**：漏发 ET 后 gs 会丢弃后续路径绘制（实测丢墨迹）
- **纯空格 show 串不计墨迹**：`Walk` 与重写器对 Tj/TJ 全空格操作数跳过区间/校验但照常推进文本矩阵；漏掉此口径时 BabelDOC 残影空格串（右栏原点处）会把左栏 Form 判为跨带（homlp 第 12 页）
- **数值操作数整数值必须写整数形式**：`J`/`j` 的操作数按 PDF 规范为整数，写成 `1.0` 会让 gs 报「found real number when expecting int」并在整份输出标记 errors repaired（homlp 输出曾全局出现此警告，规范化后清零）；改写 `val_to_obj`/`add_to_real`/`shift_path_op` 时务必保持 `num_to_obj`/`f64_to_obj` 规范化与 Real/Integer 双读取
- **Form 就地重写的前提是引用计数为 1 且 Resources 可达页面数为 1**：下探链上每个 Form 都须 `DescendGuard::ref_count == 1` 且 `page_count == 1`，否则重写会波及引用/共享同一 Form 的其他页面——特别注意经跨页共享或 /Pages 树继承的 Resources 字典引用的 Form，其引用计数仍为 1，仅靠引用计数守卫挡不住跨页污染；守卫不满足时保守回退而非冒险改写
- **Walk 文本状态分行矩阵与当前矩阵双轨**：定位操作（BT/Tm/Td/TD/T*）同时重置 `tlm` 与 `tm`，显示操作只前移 `tm`——同一行内连续 `Tj`/`TJ` 逐串量测时必须以当前 `tm` 为基准，拿 `tlm` 量测会把整行文本的墨迹右缘欠量测到首串起点（compare 评估发现：旧实现显示后不前移 `tm`，连续显示的右栏墨迹被误判全左、不移位）；重写器 `check_and_advance` 同口径
- **`seen_forms` 是递归栈集合而非全局已访问集**：进入 Form 插入、退出移除——防环与「同一 Form 在不同位置绘制两次各计一次」兼得；改成全局去重会漏测第二次绘制的墨迹（位置不同时分类错误）
- **词法器必须保证每次解析有进度且区分 EOF 与错误**：`next_item` 先探 EOF（`peek()?`）再解析，遇词法错误置 `Tok::error` 并由重写器回退；孤立分隔符/空名称/字典键位未推进一律 `Err` 截断——把错误截断当 EOF 正常结束会以处理前缀冒充成功，输出缺尾内容
- **无法分类的 `Do` 一律回退**：缺名称/无 Resources/条目未找到/非字典/未知子类型/内联 Form/流解压失败时，原样发射会让右侧墨迹留在移除带内、既不移位也不裁剪；「找不到就原样」是静默产坏页的根因
- **`/Rotate` 90/270 度页必须跳过**：用户空间的水平平移在 90/270 度旋转下会变成视觉竖直平移，裁剪会破坏版面；0/180 度几何安全可照常处理，`/Rotate` 非数字时无法证明未旋转、保守跳过（`blocked_rotate_angle`，含 `Parent` 继承与间接引用）
- **孤儿清理只删引用计数为 0 的对象**：`prune_unreferenced` 只做 `doc.objects.remove`、绝不改写任何引用（不用 lopdf 的 `delete_objects_in_turn`，后者会主动摘除指向目标的引用）；共享内容流计数 > 0 时保留
- **页面内容流必须严格解码**：`page_content_decoded` 任一 Contents 流缺失/非流/解压失败即剔除页，禁用 lopdf `get_page_content` 的压缩字节回退（压缩字节喂词法器会解析出垃圾操作、墨迹量测全错）
- **页树继承沿 `Parent` 链递归上溯**（`page_inherit`，防环）：单跳只查父字典会漏多级页树的 `MediaBox`/`Resources`/`CropBox`；检测基准取页本地或继承的 `CropBox` 优先于 `MediaBox`（可见页框口径）
- **并行只读、写回串行按页序**：rayon 并行阶段（`scan_page`/`plan_page`）只经 `&Document` 读取，一切 `&mut Document` 变更（`form_updates` 写回、`add_object`、`register_form_xobject`、`update_page_boxes`）集中在 `apply_page` 按页序串行执行——`add_object` 顺序分配 ID，串行写回保证输出与串行实现逐字节一致、与 rayon 线程数无关；每页日志行也必须收集后按页序输出（`LogLine`/`emit_logs`），不得在并行 worker 内直接打印（否则交错乱序）。给并行阶段添加任何文档变更或页内打印都会破坏确定性（e2e `e2e_deterministic_byte_identical_runs` 钉住此保证）；跨页共享 Form 的冲突由 `DescendGuard` 双守卫排除（引用计数 == 1 且 Resources 可达页面数 == 1；「计数为 1 的 Form 只可能被一页下探」的旧断言不成立——经跨页共享/继承 Resources 引用的 Form 计数为 1 却可被多页下探，系审查发现的盲区）

## lopdf 0.48 API 陷阱

- **`Object::Real` 自 0.48 起为 `f64`**（此前 f32）；本工具内部几何统一用 f32（页面坐标量级下精度足够，且避免大面积改 f64 的风险），仅在对象访问边界做 f32↔f64 转换：读取经 `onum` 收窄（`*f as f32`，对源自 f32 的值无损），写入经 `val_to_obj`/`num_to_obj`——整数值写 `Object::Integer`，非整数用 `From<f32>` 加宽（取最短可回读十进制，避免 `0.1f32 as f64` 写出 `0.10000000149011612` 脏数字）；`add_to_real`/`shift_path_op` 用 `+ delta as f64` 后经 `f64_to_obj` 规范化重写。测试助手构造同理用 `Object::Real(*x as f64)`，`view_ops` 读取时 Real/Integer 统一 `as f32` 收窄回 `Vec<f32>`（断言容差 1e-3）；**lopdf writer 对 `Object::Real` 恒补 `.0`**（保证回读为 Real 而非 Integer，见 writer.rs 注释），故整数形式必须由本侧的 `Object::Integer` 产生
- `Object::as_f32()`/`as_float()` 仍返回 f32（as_f32 只接受 Real，兼容 Integer 用 as_float；MediaBox 等常为 Integer）；`as_float_f64()` 保留全部位数
- `lopdf::Error` 经 thiserror 实现 `std::error::Error`，可被 anyhow 以 `?`/`with_context` 直接接收
- `Error::ObjectNotFound` 是元组变体，需传 ObjectId：`Error::ObjectNotFound(page_id)`
- Stream 对象是 `Object::Stream(Stream)`，`as_dict()` 对它失败；取字典用 `obj_dict()` 辅助函数（Stream 有公有字段 `dict`）——Form XObject 全是 Stream，忘记这点会导致内容扫描在第一个 Do 处静默中止
- lopdf 不提供内容流解析器（只有编码器），`Tok`/`Val`/`Item`/`Parsed` 词法器与 `Walk` 遍历均为本项目自写
- `Document::get_pages()` 返回 `BTreeMap<u32, ObjectId>`（页码 → 对象 ID）
- `Document::get_page_content()` 直接返回 `Vec<u8>`（0.44 起不再是 `Result`）；某内容流解压失败时会静默回退为原始压缩字节，拿到的不一定是解码结果——本工具改用自写 `page_content_decoded`（逐流严格解压，任一失败即 Err）；`get_page_content_with_limit` 仍会回退压缩字节，不可用作严格解码
- **Form 流解压带上限**：`walk_form`/`do_form`/`page_content_decoded` 统一经 `decompressed_content_with_limit(MAX_STREAM_DECOMPRESS)`（沿用 lopdf `DEFAULT_MAX_DECOMPRESSED_SIZE` = 256MiB）+ `decompress_stream` 校验，超限/损坏按「跳过/回退」路径降级，防解压炸弹；注意 lopdf 的 zlib 解码对损坏输入容错返回 `Ok(空)`（先试 zlib 再退 raw deflate），只看 `Err` 抓不住损坏流，须以「声明了 `/Filter` 但解码为空而原始字节非空」判失败；`doc.compress()` 是 `impl Document` 方法（在 processor.rs），返回 `()`
- `Dictionary::get()` 返回 `Result<&Object>`，模式匹配时除 `Ok(Dictionary)`/`Ok(Reference)` 外还有其他 Ok 变体，需要通配臂
- test.pdf 是 PDF 1.7 并使用压缩对象流（ObjStm）：无法用原始字节搜索对象，只能经 lopdf 的 `get_object` 访问；调试对象结构可临时在 `examples/` 下写 example 运行

## 对比评估借鉴与取舍（../compare/report.md 复评后）

报告中 pdfgutter 的 CTM 共轭、Form 下探 8 层、两阶段并行与 pdf_gutter 的 `reference_counts` 只算一次、测量并行组织，本项目早已具备且更强（下探守卫、OnceLock 惰性构建、rayon 两遍），无需借鉴。复评后实际采纳与评估后未采纳的取舍如下（均以「不放宽假设、实测验证」为前提）：

- **采纳：`/Rotate` 90/270 度页跳过**（三者共性缺口）——显式检查替代隐含「页面未旋转」假设，0/180 度几何安全照常处理（见「关键不变量」）
- **采纳：旧内容流孤儿清理**（`prune_unreferenced`）——回收全量重写留下的孤儿对象，仅删引用计数为 0 者
- **未采纳：pdfgutter 的字节拼接单遍 transform**——本项目已 0.32s、快于 pdfgutter 实测 0.40–0.51s；重写器是像素级 e2e 验证最彻底的部分，为不存在的收益重写它得不偿失
- **未采纳：Form 解码缓存**——`SharedFonts` + 区间表后解码不再是瓶颈，额外可变状态穿透 `Walk`/重写器子遍的风险大于收益
- **未采纳：pdf_gutter 的模块拆分与分层错误类型**——纯结构重构，不改变健壮性与假设；当前 anyhow + 首个回退原因设计已测试覆盖
- **未采纳：thin LTO / `[profile.release]`**——实测 homlp 中位耗时与无 LTO 相同（I/O+压缩Bound），无收益不引入
- **未采纳：加密处理、非 Identity CID 编码解析、增量保存**——三者共性缺口，并非对方的优点；Type3 字体已有 `/Widths` 度量路径；增量保存受 lopdf 限制
- **输出比输入大 1–2% 的主因**是 lopdf `save` 不写 ObjStm（输入 609 个、输出 0 个），三者共性；`prune_unreferenced` 仅回收旧内容流孤儿（homlp 约 −375KB）
