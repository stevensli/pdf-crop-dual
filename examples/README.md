# examples/ 调试工具

排查「空白误判 / 重写回退 / 内容错位」类问题时，对指定页做结构 X 光检查的一组 example。
都以 `<输入.pdf> <页码>` 为基本参数，与具体文件无关；除 `page_only_do` 会生成新文件外，其余均为只读。

运行方式统一为：

```bash
cargo run --example <名字> -- <输入.pdf> <页码> [可选参数]
```

## inspect_page — 看页面级内容流

```bash
cargo run --example inspect_page -- <in.pdf> <page> [max_bytes]   # max_bytes 默认 3000
```

打印指定页 `/Resources /XObject` 的键名列表，以及页面级内容流的开头 `max_bytes` 个字符（解码后）。

**用途**：回答「页面级流里直接画了什么、引用了哪些 XObject 名」。页面级流可能不止两个 `Do`——
语法高亮代码文本块（`Tf/Td/Tm/Tj` + 块内颜色操作）、小路径装饰、`MP` 标记内容都直接画在页面级，
重写器必须逐操作处理它们，出问题时先来这里看原始操作序列。

## inspect_xobj — 看工具第一遍「看到」什么

```bash
cargo run --example inspect_xobj -- <in.pdf> <page>
```

打印：页面 `MediaBox`；**第一遍口径**的整页 `Walk` 墨迹区间列表 + `detect_gap` 判定结果；
各 Form XObject 的 `BBox` 与 `Matrix`。

**用途**：复现 `scan_page`（第一遍）的视角——区间是否被某处异常墨迹撑开、gap 判定是否如预期、
Form 的 BBox 是否覆盖了其实际内容（BBox 比内容大/小都会影响量测口径）。
这是诊断「为什么这页判成有/无空白」的第一站。

## dump_forms — 看 Form 内部

```bash
cargo run --example dump_forms -- <in.pdf> <page> [maxb]   # maxb 默认 800，为内容流截断长度
```

递归 dump 指定页各 Form XObject 的 `BBox`/`Matrix`/内容流（解码后截断），并显示其内部引用的
XObject（再深一层只打印 BBox/Matrix）。

**用途**：当某个 `Do` 的量测结果不符合预期（如左栏 Form 的墨迹延伸到右栏区域）时，
直接看该 Form 的内容流里到底画了哪些文本/路径、坐标落在哪里。

## dump_fonts — 看字体解析结果

```bash
cargo run --example dump_fonts -- <in.pdf> <page>
```

递归打印指定页 Resources 与各级 Form 自带 Resources 的 `/Font` 字典：条目是间接引用还是
直接字典、`Subtype`/`BaseFont`，以及 `build_font_info` 的实际解析结果（`Simple`/`Cid`/
`Unknown`）与样例码字宽度；Type0 字体另打印 CIDFont 的 `/DW` 与 `/W` 前若干元素的原始形态
（数字/数组、值）。

**用途**：文本 advance 异常（墨迹区间右缘/左缘离像素实测差很远）时的第一站——区间被 1em
回退撑开多半是字体没解析出来：条目非间接引用、`Widths` 缺失、或 CID `/W` 形态异常
（ahdual.pdf 的扁平 `W` 曾被旧解析器整只丢掉，见 CLAUDE.md「文本宽度计算」节）。

## page_only_do — 隔离渲染单个 XObject

```bash
cargo run --example page_only_do -- <in.pdf> <page> <xobj-name> <out.pdf>
```

把指定页的 `Contents` 替换为 `q /<xobj-name> Do Q` 并保存为新 PDF（不改输入文件）。
配合 gs 单独渲染该 XObject：

```bash
gs -dNOPAUSE -dBATCH -dFirstPage=<page> -dLastPage=<page> \
   -sDEVICE=pgmraw -r72 -sOutputFile=/tmp/x-%d.pgm <out.pdf>
```

**用途**：「这段墨迹到底是谁画的」的终极手段——把整页拆成单 XObject 逐一看。
`-r72` 使 1px=1pt，渲染图上量出的像素坐标即设备坐标，可与内容流坐标直接对勘。

## 典型排查流程

1. `inspect_xobj`：看第一遍区间/gap 与各 Form 的 BBox/Matrix，定位异常量测
2. `inspect_page`：看页面级流的原始操作序列（跨带内容/不支持操作多半在这里或下一步找到）
3. `dump_forms`：钻进可疑 Form 的内容流，确认异常内容的具体位置
4. `dump_fonts`：文本区间离像素实测远时，核对字体宽度解析（1em 回退 = 区间被撑开）
5. `page_only_do` + gs：隔离渲染，肉眼验证归属与位置

注意：`inspect_xobj` 使用 lib 的公开项（`Walk`/`detect_gap`/`page_resources_dict`/
`get_mediabox`/`clip_intervals_to_bbox`）复现第一遍口径，修改这些 API 时需同步本目录。
