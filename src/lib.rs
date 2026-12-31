//! PDF 内容分析库：对象访问、几何、字体宽度、内容流词法器与遍历、空白检测、内容重写。

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat, dictionary};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

/// 单个流解压后大小上限（防解压炸弹），沿用 lopdf 默认值；
/// 超限的流解压失败，按既有的「跳过/原样通过」路径降级处理
const MAX_STREAM_DECOMPRESS: usize = lopdf::DEFAULT_MAX_DECOMPRESSED_SIZE;

/// Form 下探重写的最大嵌套层数（与 Walk 的 Form 递归深度上限一致）
const MAX_FORM_DESCENT: usize = 8;

/// 获取条目：优先页面字典，否则沿 `Parent` 链向上递归继承（多级页树均可）；
/// 全部祖先都没有或 Parent 链成环时报 ObjectNotFound
fn page_inherit<'a>(
    doc: &'a Document,
    page_dict: &'a Dictionary,
    page_id: ObjectId,
    key: &[u8],
) -> Result<&'a Object, lopdf::Error> {
    if let Ok(v) = page_dict.get(key) {
        return Ok(v);
    }
    let mut seen: HashSet<ObjectId> = HashSet::new();
    let mut cur = page_dict.get(b"Parent").ok().and_then(|o| match o {
        Object::Reference(id) => Some(*id),
        _ => None,
    });
    while let Some(pid) = cur {
        if !seen.insert(pid) {
            break; // Parent 链成环，停止上溯
        }
        let parent = match doc.get_object(pid) {
            Ok(Object::Dictionary(d)) => d,
            _ => break,
        };
        if let Ok(v) = parent.get(key) {
            return Ok(v);
        }
        cur = parent.get(b"Parent").ok().and_then(|o| match o {
            Object::Reference(id) => Some(*id),
            _ => None,
        });
    }
    Err(lopdf::Error::ObjectNotFound(page_id))
}

/// 沿 `Parent` 链（不含页面字典本身）查找条目，`page_inherit` 的祖先专用版：
/// 用于区分「页本地框」与「继承框」，写回时据此决定删除还是物化收窄副本
fn ancestor_inherit<'a>(
    doc: &'a Document,
    page_dict: &'a Dictionary,
    key: &[u8],
) -> Option<&'a Object> {
    let mut seen: HashSet<ObjectId> = HashSet::new();
    let mut cur = page_dict.get(b"Parent").ok().and_then(|o| match o {
        Object::Reference(id) => Some(*id),
        _ => None,
    });
    while let Some(pid) = cur {
        if !seen.insert(pid) {
            break;
        }
        let parent = match doc.get_object(pid) {
            Ok(Object::Dictionary(d)) => d,
            _ => break,
        };
        if let Ok(v) = parent.get(key) {
            return Some(v);
        }
        cur = parent.get(b"Parent").ok().and_then(|o| match o {
            Object::Reference(id) => Some(*id),
            _ => None,
        });
    }
    None
}

/// 解引用为数字（Reference → 目标；Integer/Real 兼容）
fn deref_num(doc: &Document, o: &Object) -> Option<f32> {
    doc.dereference(o).ok().and_then(|(_, r)| onum(r))
}

/// 解引用为数组（Reference → 目标数组）
fn deref_array<'a>(doc: &'a Document, o: &'a Object) -> Option<&'a Vec<Object>> {
    doc.dereference(o).ok().and_then(|(_, r)| r.as_array().ok())
}

/// 将页框条目（页本地或经 `Parent` 继承，Reference 元素亦解引用）读为
/// `[x1, y1, x2, y2]`；条目缺失/非 4 元数值数组时返回 None
pub fn get_page_box(
    doc: &Document,
    page_dict: &Dictionary,
    page_id: ObjectId,
    key: &[u8],
) -> Option<[f32; 4]> {
    let obj = page_inherit(doc, page_dict, page_id, key).ok()?;
    let arr = deref_array(doc, obj)?;
    let vals: Vec<f32> = arr.iter().filter_map(|o| deref_num(doc, o)).collect();
    let v: [f32; 4] = vals.try_into().ok()?;
    Some(v)
}

/// 获取页面的 MediaBox（页本地或经 `Parent` 继承）
pub fn get_mediabox(
    doc: &Document,
    page_dict: &Dictionary,
    page_id: ObjectId,
) -> Result<Vec<f32>, Box<dyn std::error::Error>> {
    let obj = page_inherit(doc, page_dict, page_id, b"MediaBox")?;
    let arr =
        deref_array(doc, obj).ok_or_else(|| "MediaBox 不是数组（或引用不可解）".to_string())?;
    if arr.len() != 4 {
        return Err(format!("MediaBox 长度应为 4，实际 {}", arr.len()).into());
    }
    arr.iter()
        .map(|obj| {
            // as_float 同时兼容 Integer 和 Real（as_f32 只接受 Real）
            deref_num(doc, obj).ok_or_else(|| format!("MediaBox 包含非数字值: {:?}", obj).into())
        })
        .collect()
}

/// 获取页面的 Resources
pub fn get_resources(
    doc: &Document,
    page_dict: &Dictionary,
    page_id: ObjectId,
) -> Result<Object, Box<dyn std::error::Error>> {
    let obj = page_inherit(doc, page_dict, page_id, b"Resources")?;
    Ok(doc.dereference(obj)?.1.clone())
}

/// 借用方式获取页面 Resources 字典（用于内容扫描）
pub fn page_resources_dict<'a>(
    doc: &'a Document,
    page_dict: &'a Dictionary,
    page_id: ObjectId,
) -> Option<&'a Dictionary> {
    page_inherit(doc, page_dict, page_id, b"Resources")
        .ok()
        .and_then(|o| match o {
            Object::Dictionary(d) => Some(d),
            Object::Reference(id) => doc.get_object(*id).ok().and_then(|o2| o2.as_dict().ok()),
            _ => None,
        })
}

/// 页面 `/Rotate` 是否禁止按用户空间水平裁剪：仅 0/180 度时用户空间的
/// 水平平移仍对应视觉上的水平位移（180 度左右镜像，间隙照样收拢）；90/270
/// 度时水平平移会变成视觉上的竖直平移，裁剪会破坏版面。返回被禁用的
/// 归一化角度（`[0, 360)`；非法角度如 45 度也禁用），`None` 表示可处理
/// （缺失、0、180、360 度）。`/Rotate` 存在但非数字（或引用不可解）时
/// 返回 `Some(f32::NAN)`：无法证明页面未旋转，保守禁用——这是显式检查，
/// 不再隐含「页面未旋转」的假设
pub fn blocked_rotate_angle(
    doc: &Document,
    page_dict: &Dictionary,
    page_id: ObjectId,
) -> Option<f32> {
    let obj = page_inherit(doc, page_dict, page_id, b"Rotate").ok()?;
    match deref_num(doc, obj) {
        Some(v) if v.is_finite() => {
            let r = ((v % 360.0) + 360.0) % 360.0;
            if r == 0.0 || r == 180.0 {
                None
            } else {
                Some(r)
            }
        }
        _ => Some(f32::NAN),
    }
}

/// 解压内容流并校验：声明了 `/Filter` 但解码结果为空而原始字节非空时视为
/// 解码失败——lopdf 的 zlib 解码对损坏输入容错返回 `Ok(空)`（先试 zlib 再
/// 退 raw deflate），只看 `Err` 抓不住损坏流；合法的空流原始字节亦为空，
/// 不会误判
fn decompress_stream(st: &Stream) -> Option<Vec<u8>> {
    let data = st
        .decompressed_content_with_limit(MAX_STREAM_DECOMPRESS)
        .ok()?;
    if data.is_empty() && !st.content.is_empty() && st.dict.get(b"Filter").is_ok() {
        return None;
    }
    Some(data)
}

/// 严格解码页面 Contents（数组/单引用均可）：每个流逐一解压，任一流缺失、
/// 非流或解压失败即 Err——不像 `Document::get_page_content` 那样在解压失败时
/// 静默回退为原始压缩字节（回退路径会把压缩字节当作 Form 内容封装、输出不可
/// 渲染）。无 Contents 时返回空字节（空白页）。单流解压带
/// `MAX_STREAM_DECOMPRESS` 上限防解压炸弹
pub fn page_content_decoded(
    doc: &Document,
    page_id: ObjectId,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut out: Vec<u8> = Vec::new();
    for id in doc.get_page_contents(page_id) {
        let stream = doc
            .get_object(id)?
            .as_stream()
            .map_err(|e| format!("页面内容对象 {:?} 不是流: {}", id, e))?;
        let data =
            decompress_stream(stream).ok_or_else(|| format!("页面内容流 {:?} 解压失败", id))?;
        out.extend_from_slice(&data);
        out.push(b'\n');
    }
    Ok(out)
}

/// Object 转 f32（兼容 Integer 和 Real）
/// lopdf 0.48 起 `Object::Real` 为 f64；本工具内部几何统一用 f32，
/// 在对象访问边界收窄（f64→f32 对源自 f32 的值无损）
fn onum(o: &Object) -> Option<f32> {
    match o {
        Object::Real(f) => Some(*f as f32),
        Object::Integer(i) => Some(*i as f32),
        _ => None,
    }
}

/// 获取对象字典（Stream 对象附带字典，as_dict 无法处理）
fn obj_dict(o: &Object) -> Option<&Dictionary> {
    match o {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    }
}

/// 取子字典：Ok(Dictionary) 或 Ok(Reference)→deref，其余 None
fn sub_dict<'a>(doc: &'a Document, d: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
    match d.get(key) {
        Ok(Object::Dictionary(dd)) => Some(dd),
        Ok(Object::Reference(id)) => doc.get_object(*id).ok().and_then(|o| o.as_dict().ok()),
        _ => None,
    }
}

/// 查找 XObject：res→/XObject→name→对象。返回 (对象 ID, 对象)：间接引用条目
/// 解引用并带 ID；内联字典/流条目无 ID（None）——调用方按子类型分别处理
/// （Image 仅需字典即可量测；Form 需流本体与 ID 才能递归/下探）
fn find_xobject<'a>(
    doc: &'a Document,
    res: &'a Dictionary,
    name: &[u8],
) -> Option<(Option<ObjectId>, &'a Object)> {
    let xo = sub_dict(doc, res, b"XObject")?;
    let entry = xo.get(name).ok()?;
    match entry {
        Object::Reference(id) => Some((Some(*id), doc.get_object(*id).ok()?)),
        Object::Dictionary(_) | Object::Stream(_) => Some((None, entry)),
        _ => None,
    }
}

/// 下探安全守卫数据：全文档引用计数 + 逐页 Resources 可达计数。
///
/// 旧实现在 `descend_form` 中对下探链每个 Form 各跑一次全文档深扫引用计数，
/// 守卫成本 O(链长 × 全文档对象数)，对「每页都系统性下探」的文档急剧劣化；
/// 且引用计数只回答「被引用几次」，回答不了「其他页面能否也到达它」——Form
/// 仅被一个被多页共享（或经 /Pages 继承）的 Resources 字典引用时计数仍为 1，
/// 守卫放行，就地重写会污染其他页面。
///
/// `DescendGuard` 构建时一次完成两项分析：
/// - `ref_counts`：深扫全部对象，统计每个对象的 Reference 出现次数
///   （深度上限 64 防环）
/// - `reach_pages`：对每页沿有效 Resources 树（含 /Pages 继承）收集可达
///   对象 ID 集合（递归进入带自身 /Resources 的嵌套 Form，深度上限 64），
///   统计每个对象「可达它的页面数」。可达页面数 = 1 的 Form 仅被该页渲染，
///   就地重写才不会波及其他页面
///
/// CLI 并行阶段经 `OnceLock` 只构建一次、跨页共享（无下探的文档不付构建
/// 成本）；守卫查询 O(1)。
pub struct DescendGuard {
    /// 全文档中每个对象的 Reference 出现次数
    ref_counts: HashMap<ObjectId, usize>,
    /// 对象 ID → 有效 Resources 树可达该对象的页面数
    reach_pages: HashMap<ObjectId, u32>,
}

impl DescendGuard {
    /// 构建：一遍引用计数深扫 + 逐页 Resources 树可达性收集
    pub fn build(doc: &Document) -> Self {
        let mut ref_counts: HashMap<ObjectId, usize> = HashMap::new();
        for o in doc.objects.values() {
            count_walk(o, &mut ref_counts, 0);
        }
        let mut reach_pages: HashMap<ObjectId, u32> = HashMap::new();
        for &page_id in doc.get_pages().values() {
            let page_dict = match doc.get_object(page_id) {
                Ok(Object::Dictionary(d)) => d,
                _ => continue,
            };
            let mut reach: HashSet<ObjectId> = HashSet::new();
            if let Some(res) = page_resources_dict(doc, page_dict, page_id) {
                collect_reach(doc, res, &mut reach, 0);
            }
            for id in reach {
                *reach_pages.entry(id).or_insert(0) += 1;
            }
        }
        DescendGuard {
            ref_counts,
            reach_pages,
        }
    }

    /// 目标对象在全文档中的引用次数（O(1)）
    pub fn ref_count(&self, id: ObjectId) -> usize {
        self.ref_counts.get(&id).copied().unwrap_or(0)
    }

    /// 有效 Resources 树可达目标对象的页面数（O(1)）；0 表示任何页都不可达
    /// （页树缺失或对象为孤儿）
    pub fn page_count(&self, id: ObjectId) -> u32 {
        self.reach_pages.get(&id).copied().unwrap_or(0)
    }
}

/// 引用计数深扫：每遇到一个 Object::Reference 计数 +1（深度上限 64 防环）
fn count_walk(o: &Object, counts: &mut HashMap<ObjectId, usize>, depth: usize) {
    if depth > 64 {
        return;
    }
    match o {
        Object::Reference(r) => *counts.entry(*r).or_insert(0) += 1,
        Object::Dictionary(d) => d.iter().for_each(|(_, v)| count_walk(v, counts, depth + 1)),
        Object::Array(a) => a.iter().for_each(|v| count_walk(v, counts, depth + 1)),
        Object::Stream(s) => s
            .dict
            .iter()
            .for_each(|(_, v)| count_walk(v, counts, depth + 1)),
        _ => {}
    }
}

/// 收集 Resources 树可达的对象 ID：/XObject 条目逐一记入，目标为 Form（带
/// 自身 /Resources）时递归其 Resources 子树。`reach` 兼作 visited 集（防环、
/// 防重复展开）；深度上限 64 与引用计数口径一致，防病理深嵌套爆栈。
/// 注意这是过近似（同一 Form 经不同调用点可能继承不同 Resources，此处取并集）
/// ——对守卫而言过近似是安全方向（宁可多回退）
fn collect_reach(doc: &Document, res: &Dictionary, reach: &mut HashSet<ObjectId>, depth: usize) {
    if depth > 64 {
        return;
    }
    let xo: &Dictionary = match res.get(b"XObject") {
        Ok(Object::Dictionary(d)) => d,
        Ok(Object::Reference(id)) => match doc.get_object(*id).ok().and_then(obj_dict) {
            Some(d) => d,
            None => return,
        },
        _ => return,
    };
    for (_, entry) in xo.iter() {
        let id = match entry {
            Object::Reference(id) => *id,
            _ => continue,
        };
        if !reach.insert(id) {
            continue;
        }
        let st = match doc.get_object(id) {
            Ok(Object::Stream(st)) => st,
            _ => continue,
        };
        if let Some(fres) = sub_dict(doc, &st.dict, b"Resources") {
            collect_reach(doc, fres, reach, depth + 1);
        }
    }
}

/// 删除已被替换且全文档无任何引用的旧页面内容流（全部页面写回后统一调用，
/// 一次引用计数深扫）：计数为 0 的对象从未被渲染引用，删除不改变任何页面的
/// 渲染结果，仅消除全量重写留下的孤儿对象（输出体积）。只做
/// `doc.objects.remove`，绝不改写任何引用——计数口径与 `DescendGuard`
/// 一致（深扫全部对象、深度上限 64）；仍被其他页面或 Form 引用的共享内容
/// 流计数 > 0 时保留。未处理（跳过）的页面其内容流不进入 `ids`
pub fn prune_unreferenced(doc: &mut Document, ids: &[ObjectId]) {
    if ids.is_empty() {
        return;
    }
    let mut counts: HashMap<ObjectId, usize> = HashMap::new();
    for o in doc.objects.values() {
        count_walk(o, &mut counts, 0);
    }
    for id in ids {
        if counts.get(id).copied().unwrap_or(0) == 0 {
            doc.objects.remove(id);
        }
    }
}

// ===================== 内容范围扫描 =====================

/// PDF 3x2 矩阵（行向量约定：p' = p·M）
#[derive(Clone, Copy)]
pub struct Mat {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
}

impl Mat {
    pub const I: Mat = Mat {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    pub fn of(a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) -> Mat {
        Mat { a, b, c, d, e, f }
    }

    /// 平移矩阵
    pub fn translate(x: f32, y: f32) -> Mat {
        Mat::of(1.0, 0.0, 0.0, 1.0, x, y)
    }

    /// 先应用 m1 再应用 m2（p·m1·m2）
    // 静态方法形式全代码共用（不改运算符语义），保留 mul 命名
    #[allow(clippy::should_implement_trait)]
    pub fn mul(m1: Mat, m2: Mat) -> Mat {
        Mat::of(
            m1.a * m2.a + m1.b * m2.c,
            m1.a * m2.b + m1.b * m2.d,
            m1.c * m2.a + m1.d * m2.c,
            m1.c * m2.b + m1.d * m2.d,
            m1.e * m2.a + m1.f * m2.c + m2.e,
            m1.e * m2.b + m1.f * m2.d + m2.f,
        )
    }

    pub fn x_of(&self, x: f32, y: f32) -> f32 {
        self.a * x + self.c * y + self.e
    }
}

/// 点集经矩阵投影后的 x 范围 (min, max)；调用方须保证点集非空
pub fn x_extents(m: Mat, pts: &[(f32, f32)]) -> (f32, f32) {
    let mut min = f32::INFINITY;
    let mut max = f32::NEG_INFINITY;
    for &(x, y) in pts {
        let px = m.x_of(x, y);
        min = min.min(px);
        max = max.max(px);
    }
    (min, max)
}

/// 将 mark 之后产生的区间按 [bx0, bx1] 钳位；仅保留非空结果（a2 < b2）
pub fn clip_intervals_to_bbox(intervals: &mut Vec<(f32, f32)>, mark: usize, bx0: f32, bx1: f32) {
    let mut kept: Vec<(f32, f32)> = Vec::new();
    for (a, b) in intervals.drain(mark..) {
        let (a2, b2) = (a.max(bx0), b.min(bx1));
        if a2 < b2 {
            kept.push((a2, b2));
        }
    }
    intervals.extend(kept);
}

#[derive(Clone, Debug, PartialEq)]
pub enum FontInfo {
    Simple {
        first: i64,
        widths: Vec<f32>,
    },
    /// CID 字体宽度：规范化区间表（按 lo 升序、互不重叠、相邻等宽已合并）。
    /// 构建时按 PDF「后者覆盖前者」合并重叠区间，`glyph_width` 二分查找。
    /// 区间表长度受 /W 数组元素数界定（~千级），不按 CID 展开：全 CID 空间
    /// 区间（如 `0 65535 1000`）逐 CID 展开成哈希表时单次构建达数万次插入，
    /// 子缓存丢失反复重建会拖垮全书处理（homlp 曾 6.6s，区间表后 ~1s）
    Cid {
        ranges: Vec<(u16, u16, f32)>,
        dw: f32,
    },
    Unknown,
}

pub fn glyph_width(font: &FontInfo, code: u32) -> f32 {
    match font {
        FontInfo::Simple { first, widths } => {
            let i = code as i64 - *first;
            if i >= 0 && (i as usize) < widths.len() {
                widths[i as usize]
            } else {
                1000.0
            }
        }
        FontInfo::Cid { ranges, dw } => {
            let code = code as u16;
            // 第一个 lo > code 的位置；前一段若覆盖 code 即命中
            let i = ranges.partition_point(|&(lo, _, _)| lo <= code);
            match i.checked_sub(1).and_then(|j| ranges.get(j)) {
                Some(&(lo, hi, w)) if (lo..=hi).contains(&code) => w,
                _ => *dw,
            }
        }
        FontInfo::Unknown => 1000.0,
    }
}

/// 解析 CIDFont `/W` 扁平数组（PDF 32000-1 §9.7.4：数字与宽度数组在顶层交替），
/// 支持两种可混用的形式：`c [w1 w2 ...]`（从 c 起的连续 CID 各配一个宽度）与
/// `c1 c2 w`（CID 区间共用宽度，c1/c2 逆序时自动交换）。必须按状态机逐元素
/// 消费——不能只挑出其中的数组子元素单独解析：在 `1 [300] 3 [711] ...` 这种
/// 规范扁平形式下，前置 CID 数字会被丢掉、宽度数组又被误当 `[c w]` 对（ahdual.pdf
/// 的 DTVEUG 字体教训：宽度一个都没解析出来，全部字形按 1em 回退，左栏墨迹右缘
/// 被严重高估、经 Form BBox 截断后落在 540，真实空白带 ~199pt 被误判为 68pt）。
/// 返回原始区间条目（文件顺序、未规范化）：`c [...]` 形式每个元素生成一条单
/// CID 区间，`c1 c2 w` 生成一条 [lo, hi] 区间；畸形即停，不跳过中间错误。
/// 数组、宽度子数组与元素均可为间接引用（逐元素解引用后解析，不克隆
/// 整表——巨型显式数组如 31k 元素克隆一次代价不菲）
pub fn parse_w_array(doc: &Document, arr: &[Object]) -> Vec<(u16, u16, f32)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < arr.len() {
        let Some(c1) = deref_num(doc, &arr[i]) else {
            break;
        };
        if i + 1 >= arr.len() {
            break;
        }
        if let Some(wvals) = deref_array(doc, &arr[i + 1]) {
            // 形式 c [w1 w2 ...]：从 c 起的连续 CID
            for (k, o) in wvals.iter().enumerate() {
                if let Some(w) = deref_num(doc, o) {
                    let cid = (c1 as u16).wrapping_add(k as u16);
                    out.push((cid, cid, w));
                }
            }
            i += 2;
        } else {
            // 形式 c1 c2 w：CID 区间共用宽度
            if i + 2 >= arr.len() {
                break;
            }
            let (Some(c2), Some(w)) = (deref_num(doc, &arr[i + 1]), deref_num(doc, &arr[i + 2]))
            else {
                break;
            };
            let (lo, hi) = (c1.min(c2) as u16, c1.max(c2) as u16);
            out.push((lo, hi, w));
            i += 3;
        }
    }
    out
}

/// 将原始区间条目规范化为按 lo 升序、互不重叠、相邻等宽已合并的区间表。
/// 重叠时文件顺序靠后的条目覆盖靠前的（PDF /W 语义）。以 lo 与 hi+1 为
/// 事件位置扫描 CID 空间：激活集用按文件序号取最大的堆维护（失效条目
/// 惰性弹出），相邻事件位置之间激活集恒定、胜者唯一，O(n log n)——
/// 巨型显式数组（如 `c [31058 个宽度]`）下避免断点×条目的二次扫描
fn normalize_ranges(raw: Vec<(u16, u16, f32)>) -> Vec<(u16, u16, f32)> {
    use std::collections::BinaryHeap;
    let raw: Vec<(u16, u16, f32)> = raw.into_iter().filter(|&(lo, hi, _)| lo <= hi).collect();
    if raw.is_empty() {
        return Vec::new();
    }
    // 激活事件：(位置 lo, 序号, hi)；hi+1 处条目失效由扫描时的惰性
    // 清理处理，失效位置仍须作为段边界，故以 (lo, hi+1) 两个位置集合驱动
    let mut starts: Vec<(u32, usize, u32)> = raw
        .iter()
        .enumerate()
        .map(|(idx, &(lo, hi, _))| (lo as u32, idx, hi as u32))
        .collect();
    starts.sort_by_key(|&(pos, idx, _)| (pos, idx));
    let mut ends: Vec<u32> = raw.iter().map(|&(_, hi, _)| hi as u32 + 1).collect();
    ends.sort_unstable();
    ends.dedup();
    // 激活集：按 (序号, hi) 取最大序号者为胜者（宽度按序号回查 raw）；
    // 失效条目（hi < 当前位置）惰性弹出——堆顶有效时即为胜者，无需扫描
    // 堆内其他元素
    let mut active: BinaryHeap<(usize, u32)> = BinaryHeap::new();
    let mut out: Vec<(u16, u16, f32)> = Vec::new();
    let mut si = 0usize;
    let mut ei = 0usize;
    loop {
        // Option::min 中 None < Some(_)，须显式取「首个已定义位置」
        let pos = match (starts.get(si).map(|e| e.0), ends.get(ei).copied()) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => break,
        };
        // 先清理失效条目，再激活本位置条目：[pos, 下一位置) 段内激活集恒定
        while let Some(&(_, hi)) = active.peek() {
            if hi < pos {
                active.pop();
            } else {
                break;
            }
        }
        while si < starts.len() && starts[si].0 == pos {
            let (_, idx, hi) = starts[si];
            active.push((idx, hi));
            si += 1;
        }
        while ei < ends.len() && ends[ei] == pos {
            ei += 1;
        }
        let Some(&(idx, _)) = active.peek() else {
            continue;
        };
        let w = raw[idx].2;
        let next_pos = match (starts.get(si).map(|e| e.0), ends.get(ei).copied()) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => pos + 1,
        };
        if next_pos <= pos {
            continue; // 防御：无进展（正常不会发生）
        }
        let seg = (pos as u16, (next_pos - 1) as u16, w);
        if let Some(last) = out.last_mut()
            && last.2 == w
            && last.1 as u32 + 1 == pos
        {
            last.1 = seg.1;
            continue;
        }
        out.push(seg);
    }
    out
}

/// DescendantFonts 数组 → 首个 CIDFont 字典（两跳 deref）
pub fn descendant_cid_font<'a>(doc: &'a Document, d: &'a Dictionary) -> Option<&'a Dictionary> {
    let arr: &Vec<Object> = match d.get(b"DescendantFonts") {
        Ok(Object::Array(a)) => a,
        Ok(Object::Reference(id)) => doc.get_object(*id).ok()?.as_array().ok()?,
        _ => return None,
    };
    match arr.first()? {
        Object::Reference(id) => doc.get_object(*id).ok()?.as_dict().ok(),
        Object::Dictionary(dd) => Some(dd),
        _ => None,
    }
}

/// Type0/Type0C 复合字体宽度信息；缺 DescendantFonts 时返回空 Cid。
/// `/DW`、`/W` 与 `/W` 内嵌的宽度数组元素均可为间接引用（解引用后解析）
pub fn build_cid_font_info<'a>(doc: &'a Document, d: &'a Dictionary) -> FontInfo {
    let mut ranges: Vec<(u16, u16, f32)> = Vec::new();
    let mut dw = 1000.0f32;
    if let Some(cd) = descendant_cid_font(doc, d) {
        if let Some(v) = cd.get(b"DW").ok().and_then(|o| deref_num(doc, o)) {
            dw = v;
        }
        if let Some(w) = cd.get(b"W").ok().and_then(|o| deref_array(doc, o)) {
            ranges = normalize_ranges(parse_w_array(doc, w));
        }
    }
    FontInfo::Cid { ranges, dw }
}

pub fn build_font_info<'a>(doc: &'a Document, d: &'a Dictionary) -> FontInfo {
    let subtype = d.get(b"Subtype").ok().and_then(|o| o.as_name().ok());
    match subtype {
        Some(s) if s == b"Type0" || s == b"Type0C" => build_cid_font_info(doc, d),
        _ => {
            // FirstChar / Widths 及其元素均可为间接引用
            let first = d
                .get(b"FirstChar")
                .ok()
                .and_then(|o| deref_num(doc, o))
                .map(|v| v as i64)
                .unwrap_or(0);
            let widths: Vec<f32> = d
                .get(b"Widths")
                .ok()
                .and_then(|o| deref_array(doc, o))
                .map(|a| a.iter().filter_map(|o| deref_num(doc, o)).collect())
                .unwrap_or_default();
            if widths.is_empty() {
                FontInfo::Unknown
            } else {
                FontInfo::Simple { first, widths }
            }
        }
    }
}

/// 文档级共享字体缓存：字体解析是「doc + 对象 ID」的纯函数，结果可跨页
/// 复用。并行扫描/规划阶段经 `Arc` 共享，`Mutex` 只在本地缓存未命中时
/// 短暂持有（构建在锁外完成、回填时再加锁）——避免每页每个 Walk 从零
/// 重建字体（homlp 875 页共享 1718 个字体，逐页重建曾占处理耗时大头）
#[derive(Default)]
pub struct SharedFonts {
    cache: Mutex<HashMap<ObjectId, Arc<FontInfo>>>,
}

impl SharedFonts {
    pub fn new() -> Self {
        SharedFonts {
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn get(&self, id: ObjectId) -> Option<Arc<FontInfo>> {
        self.cache.lock().ok()?.get(&id).cloned()
    }

    fn insert(&self, id: ObjectId, info: Arc<FontInfo>) {
        if let Ok(mut guard) = self.cache.lock() {
            guard.entry(id).or_insert(info);
        }
    }
}

/// 解析字体名：查 /Font 子字典。间接引用条目查本地缓存，未命中再查共享
/// 缓存（`shared` 为 None 时仅本地），仍未命中才构建并回填两级缓存；
/// 内联字典条目直接构建（无对象 ID 可缓存）。失败（无 Resources / 条目
/// 缺失 / 对象不可读）返回 None。缓存与当前字体均以 `Arc<FontInfo>`
/// 共享：`Tf` 命中与 q/Q、Form 子遍的字体传递都只做指针拷贝
pub fn resolve_font(
    doc: &Document,
    res: Option<&Dictionary>,
    name: &[u8],
    fonts: &mut HashMap<ObjectId, Arc<FontInfo>>,
    shared: Option<&SharedFonts>,
) -> Option<Arc<FontInfo>> {
    let entry = sub_dict(doc, res?, b"Font")?.get(name).ok()?;
    match entry {
        Object::Reference(id) => {
            if let Some(info) = fonts.get(id) {
                return Some(info.clone());
            }
            if let Some(shared) = shared
                && let Some(info) = shared.get(*id)
            {
                fonts.insert(*id, info.clone());
                return Some(info);
            }
            let d = doc.get_object(*id).ok().and_then(obj_dict)?;
            let info = Arc::new(build_font_info(doc, d));
            fonts.insert(*id, info.clone());
            if let Some(shared) = shared {
                shared.insert(*id, info.clone());
            }
            Some(info)
        }
        Object::Dictionary(d) => Some(Arc::new(build_font_info(doc, d))),
        _ => None,
    }
}

// ===================== 内容流词法分析 =====================

#[derive(Debug)]
pub enum Val {
    Num(f32),
    Name(Vec<u8>),
    Str(Vec<u8>),
    Arr(Vec<Val>),
}

pub enum Item {
    Op(String),
    Val(Val),
}

pub enum Parsed {
    Val(Val),
    Word(Vec<u8>),
    DictSkipped,
    Err,
}

fn is_ws(b: u8) -> bool {
    b == b' ' || b == b'\t' || b == b'\r' || b == b'\n' || b == 0x0C || b == 0
}

fn is_delim(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

pub struct Tok<'a> {
    pub data: &'a [u8],
    pub pos: usize,
    /// 是否曾遇到词法错误（未闭合字符串/畸形数值/孤立分隔符等）。`next_item`
    /// 遇错返回 `None`（与 EOF 不可区分），调用方须查此标记区分「正常结束」
    /// 与「截断」——重写器据此回退而非静默丢弃剩余操作
    pub error: bool,
}

impl<'a> Tok<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Tok {
            data,
            pos: 0,
            error: false,
        }
    }
    pub fn skip_ws_comments(&mut self) {
        loop {
            while self.pos < self.data.len() && is_ws(self.data[self.pos]) {
                self.pos += 1;
            }
            if self.pos < self.data.len() && self.data[self.pos] == b'%' {
                while self.pos < self.data.len() && !matches!(self.data[self.pos], b'\n' | b'\r') {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    pub fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    pub fn peek2(&self) -> Option<u8> {
        self.data.get(self.pos + 1).copied()
    }

    pub fn read_word(&mut self) -> Vec<u8> {
        let s = self.pos;
        while self.pos < self.data.len()
            && !is_ws(self.data[self.pos])
            && !is_delim(self.data[self.pos])
        {
            self.pos += 1;
        }
        self.data[s..self.pos].to_vec()
    }

    pub fn parse_name(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(b) = self.peek() {
            if is_ws(b) || is_delim(b) {
                break;
            }
            if b == b'#' {
                let hv = self.peek2().and_then(|c| (c as char).to_digit(16));
                let lv = self
                    .data
                    .get(self.pos + 2)
                    .copied()
                    .and_then(|c| (c as char).to_digit(16));
                if let (Some(h), Some(l)) = (hv, lv) {
                    out.push((h * 16 + l) as u8);
                    self.pos += 3;
                    continue;
                }
            }
            out.push(b);
            self.pos += 1;
        }
        out
    }

    pub fn parse_num(&mut self) -> Option<f32> {
        let s = self.pos;
        if matches!(self.peek(), Some(b'+') | Some(b'-')) {
            self.pos += 1;
        }
        let mut has = false;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() || b == b'.' {
                self.pos += 1;
                has = true;
            } else {
                break;
            }
        }
        if !has {
            return None;
        }
        std::str::from_utf8(&self.data[s..self.pos])
            .ok()?
            .parse()
            .ok()
    }

    pub fn parse_lit_string(&mut self) -> Option<Vec<u8>> {
        self.pos += 1; // '('
        let mut out = Vec::new();
        let mut depth = 1usize;
        while let Some(b) = self.peek() {
            match b {
                b'(' => {
                    depth += 1;
                    out.push(b);
                    self.pos += 1;
                }
                b')' => {
                    depth -= 1;
                    self.pos += 1;
                    if depth == 0 {
                        return Some(out);
                    }
                    out.push(b);
                }
                b'\\' => {
                    self.pos += 1;
                    // None = 行续（\r / \n，消耗但不产生字节）
                    if let Some(c) = self.parse_escape()? {
                        out.push(c);
                    }
                }
                _ => {
                    out.push(b);
                    self.pos += 1;
                }
            }
        }
        None
    }

    /// 解析单个转义字符（pos 已在 '\\' 之后）：
    /// 外层 None = 数据结束；内层 None = \r / \n 行续（消耗但不产生字节）
    pub fn parse_escape(&mut self) -> Option<Option<u8>> {
        let c = self.peek()?;
        Some(match c {
            b'n' => {
                self.pos += 1;
                Some(b'\n')
            }
            b'r' => {
                self.pos += 1;
                Some(b'\r')
            }
            b't' => {
                self.pos += 1;
                Some(b'\t')
            }
            b'b' => {
                self.pos += 1;
                Some(0x08)
            }
            b'f' => {
                self.pos += 1;
                Some(0x0C)
            }
            c @ (b'(' | b')' | b'\\') => {
                self.pos += 1;
                Some(c)
            }
            b'\r' => {
                self.pos += 1;
                if self.peek() == Some(b'\n') {
                    self.pos += 1;
                }
                None
            }
            b'\n' => {
                self.pos += 1;
                None
            }
            c if (b'0'..=b'7').contains(&c) => {
                let mut v: u32 = 0;
                let mut n = 0;
                while n < 3 {
                    match self.peek() {
                        Some(d) if (b'0'..=b'7').contains(&d) => {
                            v = v * 8 + (d - b'0') as u32;
                            self.pos += 1;
                            n += 1;
                        }
                        _ => break,
                    }
                }
                Some(v as u8)
            }
            other => {
                self.pos += 1;
                Some(other)
            }
        })
    }

    pub fn parse_hex_string(&mut self) -> Option<Vec<u8>> {
        self.pos += 1; // '<'
        let mut hex = Vec::new();
        while let Some(b) = self.peek() {
            if b == b'>' {
                self.pos += 1;
                break;
            }
            if is_ws(b) {
                self.pos += 1;
                continue;
            }
            if (b as char).is_ascii_hexdigit() {
                hex.push(b);
                self.pos += 1;
            } else {
                return None;
            }
        }
        if hex.len() % 2 == 1 {
            hex.push(b'0');
        }
        let mut out = Vec::with_capacity(hex.len() / 2);
        for i in (0..hex.len()).step_by(2) {
            let h = (hex[i] as char).to_digit(16)?;
            let l = (hex[i + 1] as char).to_digit(16)?;
            out.push((h * 16 + l) as u8);
        }
        Some(out)
    }

    /// 解析单个值；裸词返回 Word，字典整体跳过。
    /// 孤立分隔符（`{`/`}`/`)`/`]`/`>` 等）与空名称返回 Err：`read_word` 在
    /// 分隔符处不推进位置，返回空 Word 会让 `next_item` 无进度递归直至栈
    /// 溢出、数组/字典跳过循环死循环——一律以 Err 截断（调用方据 `error`
    /// 标记回退/停止）
    pub fn parse_val(&mut self) -> Parsed {
        self.skip_ws_comments();
        let b = match self.peek() {
            Some(b) => b,
            None => return Parsed::Err,
        };
        match b {
            b'/' => {
                self.pos += 1;
                match self.parse_name() {
                    n if !n.is_empty() => Parsed::Val(Val::Name(n)),
                    _ => Parsed::Err,
                }
            }
            b'(' => match self.parse_lit_string() {
                Some(s) => Parsed::Val(Val::Str(s)),
                None => Parsed::Err,
            },
            b'<' => {
                if self.peek2() == Some(b'<') {
                    self.pos += 2;
                    if self.skip_dict() {
                        Parsed::DictSkipped
                    } else {
                        Parsed::Err
                    }
                } else {
                    match self.parse_hex_string() {
                        Some(s) => Parsed::Val(Val::Str(s)),
                        None => Parsed::Err,
                    }
                }
            }
            b'[' => match self.parse_array() {
                Some(arr) => Parsed::Val(Val::Arr(arr)),
                None => Parsed::Err,
            },
            b'+' | b'-' | b'.' | b'0'..=b'9' => match self.parse_num() {
                Some(n) => Parsed::Val(Val::Num(n)),
                None => Parsed::Err,
            },
            _ => match self.read_word() {
                w if !w.is_empty() => Parsed::Word(w),
                _ => Parsed::Err,
            },
        }
    }

    /// 解析数组（含 '[' 消耗）；Word/DictSkipped 元素丢弃
    pub fn parse_array(&mut self) -> Option<Vec<Val>> {
        self.pos += 1; // '['
        let mut arr = Vec::new();
        loop {
            self.skip_ws_comments();
            match self.peek() {
                None => return None,
                Some(b']') => {
                    self.pos += 1;
                    return Some(arr);
                }
                _ => {}
            }
            match self.parse_val() {
                Parsed::Val(v) => arr.push(v),
                Parsed::Word(_) | Parsed::DictSkipped => {}
                Parsed::Err => return None,
            }
        }
    }

    /// 跳过整个字典（键值对）
    pub fn skip_dict(&mut self) -> bool {
        loop {
            self.skip_ws_comments();
            match self.peek() {
                None => return false,
                Some(b'>') if self.peek2() == Some(b'>') => {
                    self.pos += 2;
                    return true;
                }
                _ => {}
            }
            // 读取键（名称或裸词）；键未推进位置（孤立分隔符）视为畸形字典
            let start = self.pos;
            if self.peek() == Some(b'/') {
                self.pos += 1;
                self.parse_name();
            } else {
                self.read_word();
            }
            if self.pos == start {
                return false;
            }
            if !self.skip_value() {
                return false;
            }
        }
    }

    /// 跳过字典中的一个值（含数组配平、字符串、嵌套字典、"n n R" 对象引用）；失败返回 false
    pub fn skip_value(&mut self) -> bool {
        self.skip_ws_comments();
        match self.peek() {
            Some(b'[') => {
                self.pos += 1;
                let mut depth = 1;
                while let Some(b) = self.peek() {
                    self.pos += 1;
                    if b == b'[' {
                        depth += 1;
                    }
                    if b == b']' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                }
            }
            Some(b'(') => {
                let _ = self.parse_lit_string();
            }
            Some(b'<') => {
                if self.peek2() == Some(b'<') {
                    self.pos += 2;
                    if !self.skip_dict() {
                        return false;
                    }
                } else {
                    let _ = self.parse_hex_string();
                }
            }
            Some(b) if b.is_ascii_digit() || b == b'+' || b == b'-' || b == b'.' => {
                let _ = self.parse_num();
                // 对象引用 "1 0 R"
                self.skip_ws_comments();
                if self
                    .peek()
                    .is_some_and(|b| b.is_ascii_digit() || b == b'+' || b == b'-' || b == b'.')
                {
                    let _ = self.parse_num();
                    self.skip_ws_comments();
                    if self.peek().is_some_and(|b| !is_ws(b) && !is_delim(b)) {
                        self.read_word();
                    }
                }
            }
            Some(b'/') => {
                self.pos += 1;
                self.parse_name();
            }
            Some(_) => {
                // 分隔符处 read_word 返回空且不推进位置：消费一字节保证进度
                if self.read_word().is_empty() {
                    self.pos += 1;
                }
            }
            None => return false,
        }
        true
    }

    pub fn next_item(&mut self) -> Option<Item> {
        // 先判 EOF：parse_val 对 EOF 也返回 Err，须在此区分「正常结束」
        self.skip_ws_comments();
        self.peek()?;
        match self.parse_val() {
            Parsed::Val(v) => Some(Item::Val(v)),
            Parsed::Word(w) if !w.is_empty() => {
                Some(Item::Op(String::from_utf8_lossy(&w).into_owned()))
            }
            // parse_val 已保证 Word 非空；此处仅作防御（空 Word 不递归）
            Parsed::Word(_) => {
                self.error = true;
                None
            }
            Parsed::DictSkipped => self.next_item(),
            Parsed::Err => {
                self.error = true;
                None
            }
        }
    }

    /// 处理内联图像 BI ... ID <原始字节> EI
    pub fn handle_inline_image(&mut self) -> bool {
        self.skip_ws_comments();
        if self.peek() != Some(b'<') || self.peek2() != Some(b'<') {
            return false;
        }
        self.pos += 2;
        let length = match self.inline_image_length() {
            Some(l) => l,
            None => return false,
        };
        self.skip_ws_comments();
        if self.peek() != Some(b'I') {
            return false;
        }
        if self.read_word() != b"ID" {
            return false;
        }
        // ID 后跟一个 EOL
        if self.peek() == Some(b'\r') {
            self.pos += 1;
            if self.peek() == Some(b'\n') {
                self.pos += 1;
            }
        } else if self.peek() == Some(b'\n') {
            self.pos += 1;
        }
        if self.pos + length > self.data.len() {
            return false;
        }
        self.pos += length;
        self.skip_ws_comments();
        if self.peek() != Some(b'E') {
            return false;
        }
        self.read_word() == b"EI"
    }

    /// 读内联图像 BI 字典（调用方已消耗 "<<"）并返回 /Length；缺 Length 或出错返回 None
    pub fn inline_image_length(&mut self) -> Option<usize> {
        let mut length: Option<usize> = None;
        loop {
            self.skip_ws_comments();
            match self.peek() {
                None => return None,
                Some(b'>') if self.peek2() == Some(b'>') => {
                    self.pos += 2;
                    break;
                }
                _ => {}
            }
            let start = self.pos;
            let key = if self.peek() == Some(b'/') {
                self.pos += 1;
                self.parse_name()
            } else {
                self.read_word()
            };
            if self.pos == start {
                return None; // 键未推进位置（孤立分隔符），畸形字典
            }
            self.skip_ws_comments();
            if key == b"Length" {
                if let Parsed::Val(Val::Num(n)) = self.parse_val() {
                    length = Some(n as usize);
                }
            } else {
                let _ = self.parse_val();
            }
        }
        length
    }
}

// ===================== 文本 advance（Walk 与 Rewriter 共用，保证口径单点实现） =====================

/// 字符串 advance：逐码字宽 + 字距 Tc；空格额外加 Tz/100·Tw。
/// CID 字体按 2 字节解码，其余按 1 字节；无字体信息按 1em（过估是安全方向）
pub fn str_advance(font: Option<&FontInfo>, s: &[u8], tfs: f32, tw: f32, tc: f32, tz: f32) -> f32 {
    let codes: Vec<u32> = match font {
        Some(FontInfo::Cid { .. }) => s
            .chunks(2)
            .filter(|c| c.len() == 2)
            .map(|c| ((c[0] as u32) << 8) | c[1] as u32)
            .collect(),
        _ => s.iter().map(|&b| b as u32).collect(),
    };
    let mut adv = 0.0f32;
    for code in codes {
        let w = font.map(|f| glyph_width(f, code)).unwrap_or(1000.0);
        adv += w * tfs / 1000.0 + tc;
        if code == 32 {
            adv += tz / 100.0 * tw;
        }
    }
    adv
}

/// TJ 数组的总 advance：Num 为缩进（千分之一 em），Str 按字宽累计
pub fn tj_advance(
    font: Option<&FontInfo>,
    items: &[Val],
    tfs: f32,
    tw: f32,
    tc: f32,
    tz: f32,
) -> f32 {
    let mut adv = 0.0f32;
    for it in items {
        match it {
            Val::Num(n) => adv += n / 1000.0 * tfs,
            Val::Str(s) => adv += str_advance(font, s, tfs, tw, tc, tz),
            _ => {}
        }
    }
    adv
}

/// 字符串是否全为空格（空串视为无可见字形）
pub fn str_is_spaces(s: &[u8]) -> bool {
    s.iter().all(|&b| b == b' ')
}

/// 一次文本显示操作的操作数是否全为纯空格串（无可见字形）。
/// TJ 数组中的数字是字距调整、不是字形；不含任何字符串的操作数不算纯空格。
/// 翻译工具（如 BabelDOC）会在跨中缝位置留下排版残影空格串
/// （如 `508.389 -0 Td (          )Tj`），Acrobat 中不可见，但几何分析会把
/// 空格字形的前进宽度算作墨迹、把右缘推过移除带而误报「墨迹横跨移除带」
/// （homlp.pdf 第 12 页教训）。Walk 与重写器共用此判定保证口径一致；
/// 文本矩阵推进不受影响（空格串之后的 Td/T* 流动链保持正确）
pub fn space_only(args: &[Val]) -> bool {
    let mut any = false;
    for v in args {
        match v {
            Val::Str(s) => {
                any = true;
                if !str_is_spaces(s) {
                    return false;
                }
            }
            Val::Arr(items) => {
                for it in items {
                    if let Val::Str(s) = it {
                        any = true;
                        if !str_is_spaces(s) {
                            return false;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    any
}

// ===================== 内容流遍历（收集墨迹 x 区间） =====================

pub struct Walk<'a> {
    doc: &'a Document,
    pub intervals: Vec<(f32, f32)>,
    ctm_stack: Vec<Mat>,
    ctm: Mat,
    ts_stack: Vec<(f32, f32, f32, f32, f32)>,
    tfs: f32,
    tw: f32,
    tc: f32,
    tz: f32,
    tl: f32,
    in_text: bool,
    // tlm = 行矩阵（行首位置，Td/Tm/T* 的基准）；tm = 当前文本矩阵（显示后
    // 沿行方向前移）。二者分离是 PDF 语义：Td 以行首为基准而非当前字形位置
    tlm: Mat,
    tm: Mat,
    font: Option<Arc<FontInfo>>,
    fonts: HashMap<ObjectId, Arc<FontInfo>>,
    /// 文档级共享字体缓存（None 时仅本地缓存）；子 Walk 继承父级
    shared: Option<Arc<SharedFonts>>,
    path: Vec<(f32, f32)>,
    // 当前递归栈中的 Form 集合（进入插入、退出移除）：防环与重复绘制
    // 各自量测兼得——同一 Form 在不同位置多次 Do 须逐次量测
    seen_forms: HashSet<ObjectId>,
}

impl<'a> Walk<'a> {
    pub fn new(doc: &'a Document) -> Self {
        Self::with_shared(doc, None)
    }

    /// 携带共享字体缓存的构造（CLI 并行阶段使用，跨页复用字体解析结果）
    pub fn with_shared(doc: &'a Document, shared: Option<Arc<SharedFonts>>) -> Self {
        Walk {
            doc,
            intervals: Vec::new(),
            ctm_stack: Vec::new(),
            ctm: Mat::I,
            ts_stack: Vec::new(),
            tfs: 0.0,
            tw: 0.0,
            tc: 0.0,
            tz: 100.0,
            tl: 0.0,
            in_text: false,
            tlm: Mat::I,
            tm: Mat::I,
            font: None,
            fonts: HashMap::new(),
            shared,
            path: Vec::new(),
            seen_forms: HashSet::new(),
        }
    }

    pub fn walk(&mut self, data: &[u8], resources: Option<&'a Dictionary>, depth: usize) {
        let mut tk = Tok::new(data);
        let mut operands: Vec<Val> = Vec::new();
        loop {
            match tk.next_item() {
                Some(Item::Val(v)) => operands.push(v),
                Some(Item::Op(op)) => {
                    if op == "BI" {
                        operands.clear();
                        if !tk.handle_inline_image() {
                            return;
                        }
                    } else {
                        self.exec(&op, &operands, resources, depth);
                        operands.clear();
                    }
                }
                None => return,
            }
        }
    }

    fn num(args: &[Val], i: usize) -> Option<f32> {
        match args.get(i) {
            Some(Val::Num(n)) => Some(*n),
            _ => None,
        }
    }

    fn exec(&mut self, op: &str, args: &[Val], resources: Option<&'a Dictionary>, depth: usize) {
        match op {
            "q" | "Q" | "cm" => self.exec_state(op, args),
            "re" | "m" | "l" | "c" | "v" | "y" | "S" | "s" | "f" | "F" | "f*" | "B" | "B*"
            | "b" | "b*" | "W" | "W*" | "n" => self.exec_path(op, args),
            "BT" | "ET" | "Tm" | "Td" | "TD" | "T*" | "TL" | "Tw" | "Tc" | "Tz" | "Tf" | "Tj"
            | "TJ" | "'" | "\"" => self.exec_text(op, args, resources),
            "Do" => {
                if let Some(Val::Name(n)) = args.last() {
                    self.draw_xobject(n, resources, depth);
                }
            }
            _ => {}
        }
    }

    /// 图形状态：q / Q / cm
    fn exec_state(&mut self, op: &str, args: &[Val]) {
        match op {
            "q" => {
                self.ctm_stack.push(self.ctm);
                self.ts_stack
                    .push((self.tfs, self.tw, self.tc, self.tz, self.tl));
            }
            "Q" => {
                if let Some(c) = self.ctm_stack.pop() {
                    self.ctm = c;
                }
                if let Some(t) = self.ts_stack.pop() {
                    (self.tfs, self.tw, self.tc, self.tz, self.tl) = t;
                }
            }
            "cm" => {
                if let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                    Self::num(args, 0),
                    Self::num(args, 1),
                    Self::num(args, 2),
                    Self::num(args, 3),
                    Self::num(args, 4),
                    Self::num(args, 5),
                ) {
                    self.ctm = Mat::mul(Mat::of(a, b, c, d, e, f), self.ctm);
                }
            }
            _ => {}
        }
    }

    /// 路径：m/re 追加子路径、l/c/v/y 追加点，绘制终结汇总全部子路径点集后清空，W|W*|n 丢弃
    fn exec_path(&mut self, op: &str, args: &[Val]) {
        match op {
            "re" => {
                if let (Some(x), Some(y), Some(w), Some(h)) = (
                    Self::num(args, 0),
                    Self::num(args, 1),
                    Self::num(args, 2),
                    Self::num(args, 3),
                ) {
                    self.path
                        .extend([(x, y), (x + w, y), (x + w, y + h), (x, y + h)]);
                }
            }
            "m" => {
                if let (Some(x), Some(y)) = (Self::num(args, 0), Self::num(args, 1)) {
                    self.path.push((x, y));
                }
            }
            "l" => {
                if let (Some(x), Some(y)) = (Self::num(args, 0), Self::num(args, 1)) {
                    self.path.push((x, y));
                }
            }
            "c" => {
                if let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x3), Some(y3)) = (
                    Self::num(args, 0),
                    Self::num(args, 1),
                    Self::num(args, 2),
                    Self::num(args, 3),
                    Self::num(args, 4),
                    Self::num(args, 5),
                ) {
                    self.path.extend([(x1, y1), (x2, y2), (x3, y3)]);
                }
            }
            "v" | "y" => {
                if let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
                    Self::num(args, 0),
                    Self::num(args, 1),
                    Self::num(args, 2),
                    Self::num(args, 3),
                ) {
                    self.path.extend([(x1, y1), (x2, y2)]);
                }
            }
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" => {
                if !self.path.is_empty() {
                    let (min, max) = x_extents(self.ctm, &self.path);
                    self.intervals.push((min, max));
                }
                self.path.clear();
            }
            "W" | "W*" | "n" => self.path.clear(),
            _ => {}
        }
    }

    /// 文本：BT/ET 与状态操作（TL/Tw/Tc/Tz/Tf）；定位与显示分派到专用方法
    fn exec_text(&mut self, op: &str, args: &[Val], resources: Option<&'a Dictionary>) {
        match op {
            "BT" => {
                self.in_text = true;
                self.tlm = Mat::I;
                self.tm = Mat::I;
            }
            "ET" => self.in_text = false,
            "Tm" | "Td" | "TD" | "T*" => self.exec_text_move(op, args),
            "Tj" | "TJ" | "'" | "\"" => self.exec_text_show(op, args),
            "TL" => self.tl = Self::num(args, 0).unwrap_or(0.0),
            "Tw" => self.tw = Self::num(args, 0).unwrap_or(0.0),
            "Tc" => self.tc = Self::num(args, 0).unwrap_or(0.0),
            "Tz" => self.tz = Self::num(args, 0).unwrap_or(100.0),
            "Tf" => {
                if let (Some(Val::Name(n)), Some(size)) = (args.first(), Self::num(args, 1)) {
                    self.tfs = size;
                    self.resolve_font(n, resources);
                }
            }
            _ => {}
        }
    }

    /// 文本定位：Tm 绝对设置；Td/TD/T* 相对移动（偏移在文本空间，
    /// 经行矩阵线性部分缩放，与重写器同口径）。定位操作同时重置行首
    /// `tlm` 与当前 `tm`——显示前移只动 `tm`，故连续显示不影响下一次
    /// Td 的基准
    fn exec_text_move(&mut self, op: &str, args: &[Val]) {
        if !self.in_text {
            return;
        }
        match op {
            "Tm" => {
                if let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                    Self::num(args, 0),
                    Self::num(args, 1),
                    Self::num(args, 2),
                    Self::num(args, 3),
                    Self::num(args, 4),
                    Self::num(args, 5),
                ) {
                    self.tlm = Mat::of(a, b, c, d, e, f);
                    self.tm = self.tlm;
                }
            }
            "Td" | "TD" => {
                if let (Some(tx), Some(ty)) = (Self::num(args, 0), Self::num(args, 1)) {
                    if op == "TD" {
                        self.tl = -ty;
                    }
                    self.tlm = Mat::mul(Mat::translate(tx, ty), self.tlm);
                    self.tm = self.tlm;
                }
            }
            "T*" => {
                self.tlm = Mat::mul(Mat::translate(0.0, -self.tl), self.tlm);
                self.tm = self.tlm;
            }
            _ => {}
        }
    }

    /// 文本显示：Tj/TJ 直接显示；'/" 先移到下一行行首
    fn exec_text_show(&mut self, op: &str, args: &[Val]) {
        if !self.in_text {
            return;
        }
        match op {
            "Tj" => {
                if let Some(Val::Str(s)) = args.last() {
                    self.text_show(s);
                }
            }
            "TJ" => {
                if let Some(Val::Arr(items)) = args.last() {
                    let adv = self.tj_advance(items);
                    // 纯空格 TJ 无墨迹：不推区间，但文本矩阵照常前移
                    if !space_only(args) {
                        self.text_emit(adv);
                    }
                    self.advance_tm(adv);
                }
            }
            "'" => {
                if let Some(Val::Str(s)) = args.last() {
                    self.text_next_line_show(s);
                }
            }
            "\"" => {
                if let Some(Val::Str(s)) = args.last() {
                    self.tw = Self::num(args, 0).unwrap_or(0.0);
                    self.tc = Self::num(args, 1).unwrap_or(0.0);
                    self.text_next_line_show(s);
                }
            }
            _ => {}
        }
    }

    /// 当前字体信息
    fn font_info(&self) -> Option<&FontInfo> {
        self.font.as_deref()
    }

    /// TJ 数组的总 advance（口径见 tj_advance 自由函数）
    fn tj_advance(&self, items: &[Val]) -> f32 {
        tj_advance(self.font_info(), items, self.tfs, self.tw, self.tc, self.tz)
    }

    /// 移到下一行行首并显示字符串（' 与 " 共享）：行首与当前矩阵一同
    /// 换行，再由 text_show 显示并前移
    fn text_next_line_show(&mut self, s: &[u8]) {
        self.tlm = Mat::mul(Mat::translate(0.0, -self.tl), self.tlm);
        self.tm = self.tlm;
        self.text_show(s);
    }

    fn resolve_font(&mut self, name: &[u8], resources: Option<&'a Dictionary>) {
        if let Some(info) = resolve_font(
            self.doc,
            resources,
            name,
            &mut self.fonts,
            self.shared.as_deref(),
        ) {
            self.font = Some(info);
        }
    }

    /// 字符串 advance（口径见 str_advance 自由函数）
    fn string_advance(&self, s: &[u8]) -> f32 {
        str_advance(self.font_info(), s, self.tfs, self.tw, self.tc, self.tz)
    }

    fn text_show(&mut self, s: &[u8]) {
        let adv = self.string_advance(s);
        // 纯空格串无墨迹：不推区间（Tj 与 '、" 共用；口径见 space_only），
        // 但文本矩阵照常前移——否则同一行内连续显示会全部锚定在行首
        if !str_is_spaces(s) {
            self.text_emit(adv);
        }
        self.advance_tm(adv);
    }

    /// 当前文本矩阵 `tm` 经 CTM 投影后推区间（显示操作专用）
    fn text_emit(&mut self, adv: f32) {
        let ptm = Mat::mul(self.tm, self.ctm);
        let x0 = ptm.e;
        let x1 = x0 + adv * ptm.a;
        self.intervals.push((x0.min(x1), x0.max(x1)));
    }

    /// 显示后沿行方向前移当前文本矩阵（不影响行首 `tlm`）
    fn advance_tm(&mut self, adv: f32) {
        if adv != 0.0 {
            self.tm = Mat::mul(Mat::translate(adv, 0.0), self.tm);
        }
    }

    /// 矩阵条目（可为间接引用数组）→ Mat
    fn matrix_of(doc: &Document, d: &Dictionary, key: &[u8]) -> Option<Mat> {
        let a = deref_array(doc, d.get(key).ok()?)?;
        let vals: Vec<f32> = a.iter().take(6).filter_map(|o| deref_num(doc, o)).collect();
        let v: [f32; 6] = vals.try_into().ok()?;
        Some(Mat::of(v[0], v[1], v[2], v[3], v[4], v[5]))
    }

    fn draw_xobject(&mut self, name: &[u8], resources: Option<&'a Dictionary>, depth: usize) {
        let res = match resources {
            Some(r) => r,
            None => return,
        };
        let (id, obj) = match find_xobject(self.doc, res, name) {
            Some(x) => x,
            None => return,
        };
        let d = match obj_dict(obj) {
            Some(d) => d,
            None => return,
        };
        let subtype = d.get(b"Subtype").ok().and_then(|o| o.as_name().ok());
        match subtype {
            // Form 需流本体与 ID（环检测/递归）；内联字典无流可走
            Some(s) if s == b"Form" => {
                if let Some(id) = id {
                    self.walk_form(id, obj, d, resources, depth);
                }
            }
            Some(s) if s == b"Image" => self.emit_image_extent(d),
            _ => {}
        }
    }

    /// Form XObject：深度/环检查 → 保存图形状态 → 递归 walk → 恢复 → 区间按 BBox 裁剪。
    /// `caller_res` 为 Do 调用点生效的 Resources：Form 无自身 /Resources 时回退使用
    /// （PDF 规范的 Form 资源继承规则——阅读器按调用方资源解析其中嵌套 Do 与字体；
    /// 重写器 `do_form` 同口径，两侧量测必须一致）
    fn walk_form(
        &mut self,
        id: ObjectId,
        obj: &'a Object,
        d: &'a Dictionary,
        caller_res: Option<&'a Dictionary>,
        depth: usize,
    ) {
        // seen_forms 为递归栈集合：进入插入、退出移除——防环同时允许
        // 同一 Form 在不同位置重复绘制时逐次量测
        if depth >= 8 || !self.seen_forms.insert(id) {
            return;
        }
        let matrix = Self::matrix_of(self.doc, d, b"Matrix").unwrap_or(Mat::I);
        let new_ctm = Mat::mul(matrix, self.ctm);
        let bbox: Option<[f32; 4]> = d
            .get(b"BBox")
            .ok()
            .and_then(|o| deref_array(self.doc, o))
            .and_then(|a| {
                let vals: Vec<f32> = a.iter().filter_map(|o| deref_num(self.doc, o)).collect();
                vals.try_into().ok()
            });
        let form_res = sub_dict(self.doc, d, b"Resources").or(caller_res);
        let data = match obj.as_stream().ok().and_then(decompress_stream) {
            Some(data) => data,
            None => {
                self.seen_forms.remove(&id);
                return;
            }
        };
        // Form 拥有独立的图形状态，进入前保存、返回后恢复
        let saved = (
            self.ctm,
            self.ctm_stack.len(),
            self.ts_stack.len(),
            (
                self.tfs,
                self.tw,
                self.tc,
                self.tz,
                self.tl,
                self.font.clone(),
            ),
        );
        let mark = self.intervals.len();
        self.ctm = new_ctm;
        self.walk(&data, form_res, depth + 1);
        self.ctm = saved.0;
        self.ctm_stack.truncate(saved.1);
        self.ts_stack.truncate(saved.2);
        (self.tfs, self.tw, self.tc, self.tz, self.tl, self.font) = saved.3;
        self.in_text = false;
        self.tlm = Mat::I;
        self.tm = Mat::I;
        // 将本 Form 产生的区间裁剪到 BBox 范围（渲染时同样按 BBox 裁剪）
        if let Some(bb) = bbox {
            let corners = [
                (bb[0], bb[1]),
                (bb[2], bb[1]),
                (bb[0], bb[3]),
                (bb[2], bb[3]),
            ];
            let (bx0, bx1) = x_extents(new_ctm, &corners);
            clip_intervals_to_bbox(&mut self.intervals, mark, bx0, bx1);
        }
        self.seen_forms.remove(&id);
    }

    /// Image XObject：单位正方形四角经 Matrix×CTM 后推入 x 区间
    fn emit_image_extent(&mut self, d: &Dictionary) {
        let img_matrix = Self::matrix_of(self.doc, d, b"Matrix").unwrap_or(Mat::I);
        let c = Mat::mul(img_matrix, self.ctm);
        let (min, max) = x_extents(c, &[(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)]);
        self.intervals.push((min, max));
    }
}

/// 在整页墨迹区间中查找中间空白带 [左栏右缘, 右栏左缘]
pub fn detect_gap(intervals: &[(f32, f32)], x1: f32, x2: f32) -> Option<(f32, f32)> {
    let mid = (x1 + x2) / 2.0;
    let mut left_max: Option<f32> = None;
    let mut right_min: Option<f32> = None;
    for &(a, b) in intervals {
        if a < mid && b > mid {
            // 有内容横跨页面中部，不存在清晰的双栏空白
            return None;
        }
        if b <= mid {
            left_max = Some(left_max.map_or(b, |m| m.max(b)));
        }
        if a >= mid {
            right_min = Some(right_min.map_or(a, |m| m.min(a)));
        }
    }
    let (l, r) = (left_max?, right_min?);
    // 两侧各留 2pt 安全余量，防止宽度计算误差切到内容边缘
    let (l, r) = (l + 2.0, r - 2.0);
    if r - l < 10.0 {
        return None;
    }
    Some((l, r))
}

// ===================== 页面级内容重写（格式保留式裁剪） =====================
//
// 将原页面内容流重写为「左侧原样、右侧物理左移 cut」的新内容流：内容只存在
// 一份、原有 Form XObject 结构不变，避免「整页封装 Form + 裁剪绘制两次」造成
// 的文本层重复（编辑工具中段落被拆块）。
//
// 分类规则（与 clip 方案渲染严格对齐）：
//   墨迹右缘 < band_left        → 保留原位置
//   墨迹左缘 > band_left + cut  → 整体左移 cut（右侧可见区在原始坐标中从
//                                 band_left + cut 开始，与 clip 裁剪区一致）
//   跨越移除带                  → 返回 None（调用方回退 clip 方案）

/// rewrite_page 的返回值：新页面内容流 + 需就地重写的内层 Form 流清单
#[derive(Debug)]
pub struct RewriteOutcome {
    /// 新页面级内容流（左侧原样、右侧物理左移 cut）
    pub content: Content,
    /// 墨迹横跨移除带的 Form 经下探定位后需就地重写的流：(Form 对象 ID, 新流字节)。
    /// 调用方在重写成功后写回文档（替换流内容、去掉 Filter/DecodeParms、更新
    /// Length）。空清单表示未发生内层下探（常见情形）；此时 Form 结构原样保留
    pub form_updates: Vec<(ObjectId, Vec<u8>)>,
}

/// 重写页面级内容流；遇到超出支持范围的语法返回 Err（回退原因，供 CLI 总结输出）。
/// 守卫数据（`DescendGuard`）在内部构建——单页/测试入口；多页并行场景应预先
/// 构建一次并经 `rewrite_page_with_guard` 共享，避免每个下探页重复全档扫描
pub fn rewrite_page<'a>(
    doc: &'a Document,
    content: &[u8],
    res: Option<&'a Dictionary>,
    band_left: f32,
    cut: f32,
) -> Result<RewriteOutcome, String> {
    let guard = OnceLock::new();
    rewrite_page_with_guard(doc, content, res, band_left, cut, &guard)
}

/// 重写页面级内容流（传入守卫数据单元格）：下探守卫依赖全文档引用计数与
/// 逐页 Resources 可达性分析，经 `OnceLock` 跨页共享——首次真正下探时才构建，
/// 无下探的文档不付构建成本（CLI 并行阶段共享同一单元格，只构建一次）。
/// 字体缓存仅本页内复用（`rewrite_page_with_shared` 可跨页共享）
pub fn rewrite_page_with_guard<'a>(
    doc: &'a Document,
    content: &[u8],
    res: Option<&'a Dictionary>,
    band_left: f32,
    cut: f32,
    guard: &'a OnceLock<DescendGuard>,
) -> Result<RewriteOutcome, String> {
    rewrite_inner(doc, content, res, band_left, cut, guard, None)
}

/// 同 `rewrite_page_with_guard`，另带文档级共享字体缓存（CLI 并行阶段
/// 跨页复用字体解析结果；下探子重写器继承同一缓存）
pub fn rewrite_page_with_shared<'a>(
    doc: &'a Document,
    content: &[u8],
    res: Option<&'a Dictionary>,
    band_left: f32,
    cut: f32,
    guard: &'a OnceLock<DescendGuard>,
    shared: &Arc<SharedFonts>,
) -> Result<RewriteOutcome, String> {
    rewrite_inner(
        doc,
        content,
        res,
        band_left,
        cut,
        guard,
        Some(shared.clone()),
    )
}

fn rewrite_inner<'a>(
    doc: &'a Document,
    content: &[u8],
    res: Option<&'a Dictionary>,
    band_left: f32,
    cut: f32,
    guard: &'a OnceLock<DescendGuard>,
    shared: Option<Arc<SharedFonts>>,
) -> Result<RewriteOutcome, String> {
    let mut r = Rewriter::new(doc, res, band_left, cut, guard, shared);
    let mut ctx = DescentCtx::default();
    match r.run(content, &mut ctx) {
        Some(c) => Ok(RewriteOutcome {
            content: c,
            form_updates: ctx.scheduled,
        }),
        None => Err(r.reason.take().unwrap_or_else(|| "未知原因".into())),
    }
}

/// 下探重写共享上下文（穿透递归的子重写器）：当前下探链与待就地重写的 Form 流。
/// 子重写器与父重写器共用同一份，保证环检测、重复下探守卫与引用计数守卫
/// 看到的是同一条链
#[derive(Default)]
struct DescentCtx {
    /// 当前下探中的 Form 对象 ID 链（进入下探压入、退出弹出），页面级 Do 为首层
    path: Vec<ObjectId>,
    /// 待就地重写的 Form 流：(对象 ID, 新字节)
    scheduled: Vec<(ObjectId, Vec<u8>)>,
}

/// q/Q 图形状态快照：(CTM, 字号, Tw, Tc, Tz, 行距, 当前字体)
type QState = (Mat, f32, f32, f32, f32, f32, Option<Arc<FontInfo>>);

struct Rewriter<'a> {
    doc: &'a Document,
    res: Option<&'a Dictionary>,
    // 下探安全守卫数据单元格（全文档引用计数 + 逐页 Resources 可达计数），
    // 跨页共享；首次真正下探时惰性构建
    guard: &'a OnceLock<DescendGuard>,
    band_left: f32,
    cut: f32,
    out: Vec<Operation>,
    // 图形状态（q/Q 保存恢复，含字体——Walk 未存字体，此处需存以保证 Q 后字宽正确）
    ctm: Mat,
    qstack: Vec<QState>,
    tfs: f32,
    tw: f32,
    tc: f32,
    tz: f32,
    tl: f32,
    font: Option<Arc<FontInfo>>,
    fonts: HashMap<ObjectId, Arc<FontInfo>>,
    /// 文档级共享字体缓存（None 时仅本地缓存）；子重写器继承父级
    shared: Option<Arc<SharedFonts>>,
    // 文本状态：tlm = 行矩阵（行首），tm = 文本矩阵（当前字形位置，显示后前移）
    in_text: bool,
    tlm: Mat,
    tm: Mat,
    // 当前绝对位置已施加的移位（0 或 -cut），BT 时复位
    last_side: Option<f32>,
    block: Vec<Operation>,
    // 路径累积：m/re 开始新子路径；首个 m/re 之前的构造操作无法归类，进 preamble
    preamble: Vec<Operation>,
    subpaths: Vec<Subpath>,
    cur: Option<Subpath>,
    // 回退原因（首个触发的失败点写入，run 返回 None 时由 rewrite_page 取走）
    reason: Option<String>,
    // 本流是否实际发生过移位/包裹修正。内层 Form 下探时仅对此为 true 的
    // Form 登记就地重写——纯包装 Form（内容只有原样通过的 Do）不重写，
    // 其流保持原字节
    modified: bool,
}

struct Subpath {
    pts: Vec<(f32, f32)>,
    ops: Vec<Operation>,
}

impl<'a> Rewriter<'a> {
    fn new(
        doc: &'a Document,
        res: Option<&'a Dictionary>,
        band_left: f32,
        cut: f32,
        guard: &'a OnceLock<DescendGuard>,
        shared: Option<Arc<SharedFonts>>,
    ) -> Self {
        Rewriter {
            doc,
            res,
            guard,
            band_left,
            cut,
            out: Vec::new(),
            ctm: Mat::I,
            qstack: Vec::new(),
            tfs: 0.0,
            tw: 0.0,
            tc: 0.0,
            tz: 100.0,
            tl: 0.0,
            font: None,
            fonts: HashMap::new(),
            shared,
            in_text: false,
            tlm: Mat::I,
            tm: Mat::I,
            last_side: None,
            block: Vec::new(),
            preamble: Vec::new(),
            subpaths: Vec::new(),
            cur: None,
            reason: None,
            modified: false,
        }
    }

    /// 记录回退原因（若尚未记录），供 rewrite_page 在 run 返回 None 时取走
    fn note_reason(&mut self, reason: String) {
        if self.reason.is_none() {
            self.reason = Some(reason);
        }
    }

    fn run(&mut self, data: &[u8], ctx: &mut DescentCtx) -> Option<Content> {
        let mut tk = Tok::new(data);
        let mut operands: Vec<Val> = Vec::new();
        loop {
            match tk.next_item() {
                Some(Item::Val(v)) => operands.push(v),
                Some(Item::Op(op)) => {
                    if op == "BI" {
                        self.note_reason("内联图像不支持".into());
                        return None;
                    }
                    if !self.exec(&op, &operands, ctx) {
                        return None; // 原因已由 exec 及其分派记录
                    }
                    operands.clear();
                }
                None => break,
            }
        }
        // next_item 的 None 兼表 EOF 与词法错误：遇错时剩余操作已被丢弃，
        // 必须回退而非以处理前缀冒充成功
        if tk.error {
            self.note_reason(
                "内容流词法错误（未闭合字符串/畸形数值/孤立分隔符等），无法安全重写".into(),
            );
            return None;
        }
        if self.in_text {
            self.note_reason("BT 未闭合".into());
            return None;
        }
        // 无绘制操作的残留路径构造不产生墨迹，原样通过
        for o in self.preamble.drain(..) {
            self.out.push(o);
        }
        for c in self.subpaths.drain(..) {
            self.out.extend(c.ops);
        }
        if let Some(c) = self.cur.take() {
            self.out.extend(c.ops);
        }
        Some(Content {
            operations: std::mem::take(&mut self.out),
        })
    }

    fn exec(&mut self, op: &str, args: &[Val], ctx: &mut DescentCtx) -> bool {
        if self.in_text {
            // 文本块内：文本操作走定位修正；颜色/线条外观/平坦度/渲染模式/
            // 标记内容等操作不影响文本 x 定位，原样入缓冲；其余（含 cm/q/Q）→ 回退
            return match op {
                "ET" | "Tm" | "Td" | "TD" | "T*" | "TL" | "Tw" | "Tc" | "Tz" | "Tf" | "Tj"
                | "TJ" | "'" | "\"" => self.exec_text(op, args),
                "g" | "G" | "rg" | "RG" | "k" | "K" | "sc" | "SC" | "scn" | "SCN" | "cs" | "CS"
                | "gs" | "w" | "J" | "j" | "M" | "d" | "ri" | "i" | "Tr" | "Ts" | "MP" | "EMC" => {
                    // BMC 不在此列：带字典操作数，词法器无法重发（同 BDC/DP/sh → 回退）
                    self.block.push(self.op_from(op, args));
                    true
                }
                _ => {
                    self.note_reason(format!("文本块内不支持的操作 {}", op));
                    false
                }
            };
        }
        match op {
            "q" | "Q" | "cm" => self.exec_state(op, args),
            "re" | "m" | "l" | "c" | "v" | "y" | "h" | "S" | "s" | "f" | "F" | "f*" | "B"
            | "B*" | "b" | "b*" | "W" | "W*" | "n" => self.exec_path(op, args),
            "BT" => {
                self.in_text = true;
                self.tlm = Mat::I;
                self.tm = Mat::I;
                self.last_side = None;
                self.block.clear();
                self.emit("BT", args);
                true
            }
            "TL" | "Tw" | "Tc" | "Tz" | "Tf" => self.exec_text_state(op, args),
            "Tm" | "Td" | "TD" | "T*" | "Tj" | "TJ" | "'" | "\"" => {
                // 文本对象外的文本定位/显示操作不生效，原样通过
                self.emit(op, args);
                true
            }
            "Do" => self.exec_do(args, ctx),
            "w" | "J" | "j" | "M" | "d" | "ri" | "i" | "gs" | "CS" | "cs" | "SC" | "sc" | "SCN"
            | "scn" | "g" | "G" | "rg" | "RG" | "k" | "K" | "MP" | "EMC" => {
                // 颜色/线条外观等状态类与标记内容操作不产生墨迹，原样通过。
                // BMC 不在此列：带字典操作数，词法器无法重发（同 BDC/DP/sh → 回退）；
                // 裸重发 BMC 会使输出 PDF 非法（gs 报缺操作数、Acrobat 可能拒渲）
                self.emit(op, args);
                true
            }
            _ => {
                // 未知操作无法确定墨迹范围 → 回退
                self.note_reason(format!("未知操作 {}", op));
                false
            }
        }
    }

    /// 设备 x 坐标所属侧：左侧 0.0 / 右侧 -cut；落在移除带内返回 None
    fn side_of_x(&self, x: f32) -> Option<f32> {
        if x < self.band_left {
            Some(0.0)
        } else if x > self.band_left + self.cut {
            Some(-self.cut)
        } else {
            None
        }
    }

    /// 设备空间左移 cut 对应的操作空间平移（退化矩阵返回 None）
    fn shift_vec(&self) -> Option<(f32, f32)> {
        let det = self.ctm.a * self.ctm.d - self.ctm.b * self.ctm.c;
        if det.abs() < 1e-9 {
            return None;
        }
        Some((-self.cut * self.ctm.d / det, self.cut * self.ctm.b / det))
    }

    /// 图形状态：q / Q / cm（文本块内调用方已拦截）
    fn exec_state(&mut self, op: &str, args: &[Val]) -> bool {
        match op {
            "q" => {
                self.qstack.push((
                    self.ctm,
                    self.tfs,
                    self.tw,
                    self.tc,
                    self.tz,
                    self.tl,
                    self.font.clone(),
                ));
                self.emit(op, args);
                true
            }
            "Q" => {
                if let Some(s) = self.qstack.pop() {
                    (
                        self.ctm, self.tfs, self.tw, self.tc, self.tz, self.tl, self.font,
                    ) = s;
                }
                self.emit(op, args);
                true
            }
            "cm" => {
                if let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) = (
                    Walk::num(args, 0),
                    Walk::num(args, 1),
                    Walk::num(args, 2),
                    Walk::num(args, 3),
                    Walk::num(args, 4),
                    Walk::num(args, 5),
                ) {
                    self.ctm = Mat::mul(Mat::of(a, b, c, d, e, f), self.ctm);
                }
                self.emit(op, args);
                true
            }
            _ => true,
        }
    }

    /// 文本块内操作：定位（Tm/Td/TD）、状态（TL/Tw/Tc/Tz/Tf）分派到专用方法
    fn exec_text(&mut self, op: &str, args: &[Val]) -> bool {
        match op {
            "ET" => {
                self.out.append(&mut self.block);
                self.out.push(Operation::new("ET", vec![]));
                self.in_text = false;
                true
            }
            "Tm" => self.exec_tm(args),
            "Td" | "TD" => self.exec_td(op, args),
            "T*" | "Tj" | "TJ" | "'" | "\"" => self.exec_text_show(op, args),
            "TL" | "Tw" | "Tc" | "Tz" | "Tf" => self.exec_text_state(op, args),
            _ => false,
        }
    }

    /// 文本显示：Tj/TJ 校验范围并前移；T*/'/" 因缺少可携带修正的操作数，
    /// 分解为 Td + Tj（" 先补发 Tw/Tc）
    fn exec_text_show(&mut self, op: &str, args: &[Val]) -> bool {
        match op {
            "T*" => {
                // T* = Td(0, -TL)
                let w = match self.rel_move(0.0, -self.tl) {
                    Some(w) => w,
                    None => return false,
                };
                self.block.push(Operation::new(
                    "Td",
                    vec![num_to_obj(w.0), num_to_obj(-self.tl + w.1)],
                ));
                true
            }
            "Tj" | "TJ" => {
                // 纯空格显示无墨迹：跳过范围校验（不误报「文本横跨移除带」）
                // 与合成定位 Tm，但文本矩阵照常前移保持流动链（口径与 Walk 一致）
                let invisible = space_only(args);
                if !invisible && !self.ensure_block_position() {
                    return false;
                }
                let adv = match (op, args.last()) {
                    ("Tj", Some(Val::Str(s))) => Some(self.string_advance(s)),
                    ("TJ", Some(Val::Arr(items))) => Some(self.tj_advance(items)),
                    _ => None,
                };
                if let Some(a) = adv
                    && !self.check_and_advance(a, invisible)
                {
                    return false;
                }
                self.block.push(self.op_from(op, args));
                true
            }
            "'" => {
                let s = match args.last() {
                    Some(Val::Str(s)) => s,
                    _ => {
                        self.block.push(self.op_from("'", args));
                        return true;
                    }
                };
                let invisible = space_only(args);
                self.next_line_show(s, invisible)
            }
            "\"" => {
                let (tw, tc, s) = match (Walk::num(args, 0), Walk::num(args, 1), args.get(2)) {
                    (Some(tw), Some(tc), Some(Val::Str(s))) => (tw, tc, s),
                    _ => {
                        // 畸形操作数（aw/ac 缺失或第三操作数非字符串）：记录具体
                        // 原因，避免总结输出退化为「未知原因」
                        self.note_reason("\" 操作符操作数畸形（应为 aw ac string）".into());
                        return false;
                    }
                };
                self.tw = tw;
                self.tc = tc;
                self.block.push(Operation::new("Tw", vec![num_to_obj(tw)]));
                self.block.push(Operation::new("Tc", vec![num_to_obj(tc)]));
                let invisible = space_only(args);
                self.next_line_show(s, invisible)
            }
            _ => false,
        }
    }

    /// ' 与 " 的公共尾部：换行到下一行行首（分解为 Td）并显示字符串；
    /// invisible（纯空格显示）跳过范围校验、文本矩阵照常前移
    fn next_line_show(&mut self, s: &[u8], invisible: bool) -> bool {
        let w = match self.rel_move(0.0, -self.tl) {
            Some(w) => w,
            None => return false,
        };
        self.block.push(Operation::new(
            "Td",
            vec![num_to_obj(w.0), num_to_obj(-self.tl + w.1)],
        ));
        let adv = self.string_advance(s);
        if !self.check_and_advance(adv, invisible) {
            return false;
        }
        self.block.push(Operation::new("Tj", vec![str_obj(s)]));
        true
    }

    /// Tm：设置绝对位置。文本原点 (e,f) 经 CTM 映射到设备 (e,f)·C+t，不受 Tm
    /// 自身线性部分影响，故移位修正只取 CTM 逆：δ(e,f) = (s,0)·C⁻¹；
    /// 发射位置的移位必须恰为 s_t（与前一位置无关）
    fn exec_tm(&mut self, args: &[Val]) -> bool {
        let (a, b, c, d, e, f) = match (
            Walk::num(args, 0),
            Walk::num(args, 1),
            Walk::num(args, 2),
            Walk::num(args, 3),
            Walk::num(args, 4),
            Walk::num(args, 5),
        ) {
            (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) => (a, b, c, d, e, f),
            _ => {
                // 非法操作数：与 Walk 一致不更新状态，原样通过
                self.block.push(self.op_from("Tm", args));
                return true;
            }
        };
        let new_tlm = Mat::of(a, b, c, d, e, f);
        let ptm = Mat::mul(new_tlm, self.ctm);
        let s_t = match self.side_of_x(ptm.e) {
            Some(s) => s,
            None => {
                self.note_reason(format!("Tm 文本原点 x={:.1} 落在移除带内", ptm.e));
                return false;
            }
        };
        if s_t < 0.0 {
            self.modified = true;
        }
        let (de, df) = if s_t == 0.0 {
            (0.0, 0.0)
        } else {
            let det = self.ctm.a * self.ctm.d - self.ctm.b * self.ctm.c;
            if det.abs() < 1e-9 {
                self.note_reason("Tm: CTM 退化".into());
                return false;
            }
            (s_t * self.ctm.d / det, -s_t * self.ctm.b / det)
        };
        let mut op = self.op_from("Tm", args);
        add_to_real(&mut op, 4, de);
        add_to_real(&mut op, 5, df);
        self.block.push(op);
        self.tlm = new_tlm;
        self.tm = new_tlm;
        self.last_side = Some(s_t);
        true
    }

    /// Td / TD：相对行移动（规范语义：偏移在文本坐标系中，不受 Tm 缩放影响）
    fn exec_td(&mut self, op: &str, args: &[Val]) -> bool {
        let (tx, ty) = match (Walk::num(args, 0), Walk::num(args, 1)) {
            (Some(x), Some(y)) => (x, y),
            _ => {
                self.block.push(self.op_from(op, args));
                return true;
            }
        };
        if op == "TD" {
            self.tl = -ty;
        }
        let w = match self.rel_move(tx, ty) {
            Some(w) => w,
            None => return false,
        };
        let mut opn = self.op_from(op, args);
        add_to_real(&mut opn, 0, w.0);
        add_to_real(&mut opn, 1, w.1);
        self.block.push(opn);
        true
    }

    /// 相对行移动（Td/TD/T* 共享）：(tx,ty) 在文本空间、经行矩阵线性部分缩放
    /// （规范语义，与 Walk 的 mul(translate, tlm) 同口径）；判定新位置所属侧，
    /// 返回文本空间修正偏移（使发射位置较真实位置多移 s_t - s_p）
    fn rel_move(&mut self, tx: f32, ty: f32) -> Option<(f32, f32)> {
        let new_tlm = Mat::of(
            self.tlm.a,
            self.tlm.b,
            self.tlm.c,
            self.tlm.d,
            self.tlm.e + tx * self.tlm.a + ty * self.tlm.c,
            self.tlm.f + tx * self.tlm.b + ty * self.tlm.d,
        );
        let ptm = Mat::mul(new_tlm, self.ctm);
        let s_t = match self.side_of_x(ptm.e) {
            Some(s) => s,
            None => {
                self.note_reason(format!("行移动后文本原点 x={:.1} 落在移除带内", ptm.e));
                return None;
            }
        };
        if s_t < 0.0 {
            self.modified = true;
        }
        let s_p = self.last_side.unwrap_or(0.0);
        let delta = s_t - s_p;
        let r = if delta == 0.0 {
            (0.0, 0.0)
        } else {
            let det = ptm.a * ptm.d - ptm.b * ptm.c;
            if det.abs() < 1e-9 {
                self.note_reason("行移动: CTM 退化".into());
                return None;
            }
            (delta * ptm.d / det, -delta * ptm.b / det)
        };
        self.tlm = new_tlm;
        self.tm = new_tlm;
        self.last_side = Some(s_t);
        Some(r)
    }

    /// 块内尚无 Tm/Td 且当前显示位置由 CTM 决定：若位置在右侧，合成 Tm 携带移位
    fn ensure_block_position(&mut self) -> bool {
        if self.last_side.is_some() {
            return true;
        }
        let ptm = Mat::mul(self.tlm, self.ctm);
        let s_t = match self.side_of_x(ptm.e) {
            Some(s) => s,
            None => {
                self.note_reason(format!("文本块当前位置 x={:.1} 落在移除带内", ptm.e));
                return false;
            }
        };
        if s_t < 0.0 {
            self.modified = true;
            let det = ptm.a * ptm.d - ptm.b * ptm.c;
            if det.abs() < 1e-9 {
                self.note_reason("文本块定位: CTM 退化".into());
                return false;
            }
            let (de, df) = (s_t * ptm.d / det, -s_t * ptm.b / det);
            self.block.push(Operation::new(
                "Tm",
                vec![
                    num_to_obj(self.tlm.a),
                    num_to_obj(self.tlm.b),
                    num_to_obj(self.tlm.c),
                    num_to_obj(self.tlm.d),
                    num_to_obj(self.tlm.e + de),
                    num_to_obj(self.tlm.f + df),
                ],
            ));
        }
        self.last_side = Some(s_t);
        true
    }

    /// 显示操作的范围校验 + 文本矩阵前移；invisible（纯空格显示，无可见
    /// 字形）跳过范围校验但仍前移文本矩阵（口径见 space_only）
    fn check_and_advance(&mut self, adv: f32, invisible: bool) -> bool {
        let ptm = Mat::mul(self.tm, self.ctm);
        let x0 = ptm.e;
        let x1 = x0 + adv * ptm.a;
        let (lo, hi) = (x0.min(x1), x0.max(x1));
        if !invisible && !(hi < self.band_left || lo > self.band_left + self.cut) {
            self.note_reason(format!(
                "文本横跨移除带：x=[{:.1}, {:.1}]，带=[{:.1}, {:.1}]",
                lo,
                hi,
                self.band_left,
                self.band_left + self.cut
            ));
            return false;
        }
        if adv != 0.0 {
            // 沿行方向前移（不影响行首 tlm）
            self.tm = Mat::of(
                self.tm.a,
                self.tm.b,
                self.tm.c,
                self.tm.d,
                self.tm.a * adv + self.tm.e,
                self.tm.b * adv + self.tm.f,
            );
        }
        true
    }

    /// TL/Tw/Tc/Tz/Tf：更新状态；块内入缓冲，块外直接通过
    fn exec_text_state(&mut self, op: &str, args: &[Val]) -> bool {
        match op {
            "TL" => self.tl = Walk::num(args, 0).unwrap_or(0.0),
            "Tw" => self.tw = Walk::num(args, 0).unwrap_or(0.0),
            "Tc" => self.tc = Walk::num(args, 0).unwrap_or(0.0),
            "Tz" => self.tz = Walk::num(args, 0).unwrap_or(100.0),
            "Tf" => {
                if let (Some(Val::Name(n)), Some(size)) = (args.first(), Walk::num(args, 1)) {
                    self.tfs = size;
                    self.resolve_font(n);
                }
            }
            _ => return false,
        }
        if self.in_text {
            self.block.push(self.op_from(op, args));
        } else {
            self.emit(op, args);
        }
        true
    }

    /// 路径：re/m/l/c/v/y 累积子路径，绘制/裁剪/结束操作时按子路径分类发射
    fn exec_path(&mut self, op: &str, args: &[Val]) -> bool {
        match op {
            "re" => {
                let opn = self.op_from("re", args);
                if let (Some(x), Some(y), Some(w), Some(h)) = (
                    Walk::num(args, 0),
                    Walk::num(args, 1),
                    Walk::num(args, 2),
                    Walk::num(args, 3),
                ) {
                    self.start_subpath(vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)], opn);
                } else {
                    self.preamble.push(opn);
                }
                true
            }
            "m" => {
                let opn = self.op_from("m", args);
                if let (Some(x), Some(y)) = (Walk::num(args, 0), Walk::num(args, 1)) {
                    self.start_subpath(vec![(x, y)], opn);
                } else {
                    self.preamble.push(opn);
                }
                true
            }
            "l" | "c" | "v" | "y" => {
                let opn = self.op_from(op, args);
                let n = if op == "l" {
                    1
                } else {
                    if op == "c" { 3 } else { 2 }
                };
                let pts: Vec<(f32, f32)> = (0..n)
                    .map(|i| (Walk::num(args, i * 2), Walk::num(args, i * 2 + 1)))
                    .filter_map(|(a, b)| a.zip(b))
                    .collect();
                if let Some(c) = self.cur.as_mut() {
                    c.pts.extend(pts);
                    c.ops.push(opn);
                } else {
                    self.preamble.push(opn);
                }
                true
            }
            "h" => {
                // 闭合子路径：不增加新点（闭合线段 x 范围必在已有点范围内）
                let opn = self.op_from(op, args);
                if let Some(c) = self.cur.as_mut() {
                    c.ops.push(opn);
                } else {
                    self.preamble.push(opn);
                }
                true
            }
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "W" | "W*" | "n" => {
                self.end_path(op, args)
            }
            _ => true,
        }
    }

    fn start_subpath(&mut self, pts: Vec<(f32, f32)>, op: Operation) {
        if let Some(c) = self.cur.take() {
            self.subpaths.push(c);
        }
        self.cur = Some(Subpath { pts, ops: vec![op] });
    }

    fn end_path(&mut self, op: &str, args: &[Val]) -> bool {
        if let Some(c) = self.cur.take() {
            self.subpaths.push(c);
        }
        let mut shift = false;
        for sp in &self.subpaths {
            if sp.pts.is_empty() {
                continue;
            }
            let (lo, hi) = x_extents(self.ctm, &sp.pts);
            if hi < self.band_left {
                continue;
            }
            if lo > self.band_left + self.cut {
                shift = true;
                continue;
            }
            self.note_reason(format!(
                "子路径横跨移除带：x=[{:.1}, {:.1}]，带=[{:.1}, {:.1}]",
                lo,
                hi,
                self.band_left,
                self.band_left + self.cut
            ));
            return false;
        }
        let wv = match (shift, self.shift_vec()) {
            (true, Some(w)) => {
                self.modified = true;
                w
            }
            (true, None) => {
                self.note_reason("路径移位: CTM 退化".into());
                return false;
            }
            (false, _) => (0.0, 0.0),
        };
        for o in self.preamble.drain(..) {
            self.out.push(o);
        }
        for sp in self.subpaths.drain(..) {
            if shift
                && !sp.pts.is_empty()
                && x_extents(self.ctm, &sp.pts).0 > self.band_left + self.cut
            {
                for mut o in sp.ops {
                    shift_path_op(&mut o, wv);
                    self.out.push(o);
                }
            } else {
                self.out.extend(sp.ops);
            }
        }
        self.emit(op, args);
        true
    }

    /// Do：Form 用临时 Walk 量测真实墨迹范围（与空白检测同口径），Image 按单位正方形。
    /// 无法分类时一律回退（不原样发射）：名称缺失/无 Resources/条目未找到/非
    /// 字典/未知子类型时，原样发射的右侧 XObject 不会被平移、墨迹留在移除带内
    fn exec_do(&mut self, args: &[Val], ctx: &mut DescentCtx) -> bool {
        let name = match args.last() {
            Some(Val::Name(n)) => n.clone(),
            _ => {
                self.note_reason("Do 操作符缺名称操作数，无法分类".into());
                return false;
            }
        };
        let name_str = String::from_utf8_lossy(&name).into_owned();
        let res = match self.res {
            Some(r) => r,
            None => {
                self.note_reason(format!("XObject「{name_str}」无可用 Resources，无法分类"));
                return false;
            }
        };
        let (fid, obj) = match find_xobject(self.doc, res, &name) {
            Some(x) => x,
            None => {
                self.note_reason(format!(
                    "XObject「{name_str}」未在 Resources 中找到，无法分类"
                ));
                return false;
            }
        };
        let d = match obj_dict(obj) {
            Some(d) => d,
            None => {
                self.note_reason(format!("XObject「{name_str}」不是字典或流，无法分类"));
                return false;
            }
        };
        let subtype = d.get(b"Subtype").ok().and_then(|o| o.as_name().ok());
        match subtype {
            Some(s) if s == b"Form" => match fid {
                Some(fid) => self.do_form(fid, obj, d, args, ctx),
                None => {
                    // 内联字典条目无流本体可量测/下探
                    self.note_reason(format!("XObject「{name_str}」为内联 Form，无法分类"));
                    false
                }
            },
            Some(s) if s == b"Image" => {
                let matrix = Walk::matrix_of(self.doc, d, b"Matrix").unwrap_or(Mat::I);
                let c = Mat::mul(matrix, self.ctm);
                let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
                let (lo, hi) = x_extents(c, &corners);
                self.emit_shifted(args, lo, hi)
            }
            _ => {
                self.note_reason(format!("XObject「{name_str}」子类型未知，无法分类"));
                false
            }
        }
    }

    fn do_form(
        &mut self,
        fid: ObjectId,
        obj: &'a Object,
        d: &'a Dictionary,
        args: &[Val],
        ctx: &mut DescentCtx,
    ) -> bool {
        let matrix = Walk::matrix_of(self.doc, d, b"Matrix").unwrap_or(Mat::I);
        let combined = Mat::mul(matrix, self.ctm);
        let data = match obj.as_stream().ok().and_then(decompress_stream) {
            Some(data) => data,
            None => {
                self.note_reason("Form XObject 流解压失败（损坏或超限），无法分类".into());
                return false;
            }
        };
        // Form 墨迹量测与下探所用 Resources：Form 自身 /Resources 优先，缺失时
        // 回退调用方 Resources（PDF 规范的 Form 资源继承规则，Walk::walk_form
        // 同口径）。不回退时 Form 内嵌套 Do 既量测不到（欠量测可致误判「全左」）
        // 也移不了位（下探后原样发射、右栏墨迹留在带内）
        let form_res = sub_dict(self.doc, d, b"Resources").or(self.res);
        // 以 Form 自身墨迹范围分类；文本状态与第一遍一致传入，保证度量口径相同
        let mut w = Walk::with_shared(self.doc, self.shared.clone());
        w.ctm = combined;
        w.tfs = self.tfs;
        w.tw = self.tw;
        w.tc = self.tc;
        w.tz = self.tz;
        w.tl = self.tl;
        w.tlm = self.tlm;
        w.tm = self.tm;
        w.font = self.font.clone();
        w.fonts = self.fonts.clone();
        w.walk(&data, form_res, 0);
        // 子 Walk 新解析的字体回传父缓存：同一 Form 反复量测、后续页内
        // Form 共享字体时不再重复解析 /W（不回传则每次 do_form 都从
        // 父级克隆的缓存起步，Form 内字体每次重建——homlp 曾多付
        // 2 万多次字体构建）
        for (k, v) in w.fonts {
            self.fonts.entry(k).or_insert(v);
        }
        if w.intervals.is_empty() {
            // Form 无墨迹：无内容可移，原样通过
            self.emit("Do", args);
            return true;
        }
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for &(a, b) in &w.intervals {
            lo = lo.min(a);
            hi = hi.max(b);
        }
        if hi < self.band_left || lo > self.band_left + self.cut {
            return self.emit_shifted(args, lo, hi);
        }
        // 联合范围跨带：同一 Form 内混有左右两团内容（如 BabelDOC 把右栏
        // 副本混入左栏 Form），联合无法整体平移——下探 Form 内容流，在 Form
        // 局部坐标中逐操作分类，右侧内容在 Form 流内物理左移（见 descend_form）
        self.descend_form(fid, args, combined, &data, form_res, ctx)
    }

    /// 墨迹横跨移除带的 Form 下探重写：对其内容流运行子重写器（设备空间
    /// 移除带与平移量不变、文本状态继承），右侧内容在 Form 流内左移，Form
    /// 的 Do 调用点原样发射。子重写器未发生任何移位（纯包装 Form）时不登记
    /// 重写，其流保持原字节。
    /// 安全守卫（不满足时保守回退，原因记录为首个触发点）：
    /// - 循环引用（Form 经内容流引用自身）或下探嵌套超过 `MAX_FORM_DESCENT`
    /// - 同一 Form 在本页被多次下探（就地重写无法为多个 Do 提供不同平移）
    /// - 下探链上任一 Form 全文档引用计数不为 1（就地重写会波及引用同一
    ///   Form 的其他位置）
    /// - 下探链上任一 Form 可达页面数不为 1（被多页共享或经 /Pages 继承的
    ///   Resources 字典引用时引用计数仍可为 1，但就地重写会污染其他页面——
    ///   引用计数挡不住这种跨页共享，须按页可达性单独守卫）
    fn descend_form(
        &mut self,
        fid: ObjectId,
        args: &[Val],
        combined: Mat,
        data: &[u8],
        form_res: Option<&'a Dictionary>,
        ctx: &mut DescentCtx,
    ) -> bool {
        if ctx.path.contains(&fid) {
            self.note_reason("Form 循环引用，无法下探重写".into());
            return false;
        }
        if ctx.path.len() >= MAX_FORM_DESCENT {
            self.note_reason("Form 下探嵌套超过深度上限".into());
            return false;
        }
        if ctx.scheduled.iter().any(|(id, _)| *id == fid) {
            self.note_reason("同一 Form 在本页被多次下探，无法就地重写".into());
            return false;
        }
        ctx.path.push(fid);
        // 子重写器：从 Form 局部坐标出发（Form Matrix × 当前 CTM），文本状态
        // 继承，保证度量口径与第一遍及本层一致
        let mut child = Rewriter::new(
            self.doc,
            form_res,
            self.band_left,
            self.cut,
            self.guard,
            self.shared.clone(),
        );
        child.ctm = combined;
        child.tfs = self.tfs;
        child.tw = self.tw;
        child.tc = self.tc;
        child.tz = self.tz;
        child.tl = self.tl;
        child.tlm = self.tlm;
        child.tm = self.tm;
        child.font = self.font.clone();
        child.fonts = self.fonts.clone();
        let child_out = child.run(data, ctx);
        // 子重写器新解析的字体回传父缓存（口径同 do_form）
        for (k, v) in child.fonts {
            self.fonts.entry(k).or_insert(v);
        }
        ctx.path.pop();
        match child_out {
            Some(content) => {
                if child.modified {
                    // 本 Form 流需要就地重写：下探链（含本 Form）每个对象都须
                    // 「全文档引用计数 == 1」且「可达页面数 == 1」，否则重写
                    // 会波及其他页面/其他位置。守卫数据在此惰性构建（OnceLock
                    // 跨页共享，无下探的文档不付构建成本），查询 O(1)
                    let gd = self.guard.get_or_init(|| DescendGuard::build(self.doc));
                    let mut chain = ctx.path.clone();
                    chain.push(fid);
                    for &p in &chain {
                        let n = gd.ref_count(p);
                        if n != 1 {
                            self.note_reason(format!(
                                "XObject 被全文档引用 {} 次（共享 Form），无法就地重写",
                                n
                            ));
                            return false;
                        }
                        let pages = gd.page_count(p);
                        if pages != 1 {
                            self.note_reason(format!(
                                "XObject 被 {} 个页面的 Resources 可达（共享或继承），无法就地重写",
                                pages
                            ));
                            return false;
                        }
                    }
                    match content.encode() {
                        Ok(bytes) => ctx.scheduled.push((fid, bytes)),
                        Err(e) => {
                            self.note_reason(format!("编码 Form 内容流失败：{}", e));
                            return false;
                        }
                    }
                }
                // Form 流无论是否被重写，Do 调用点都原样发射
                self.emit("Do", args);
                true
            }
            None => {
                // 子重写失败：冒泡 Form 内部的首个失败点（比笼统「跨带」更具体）
                match child.reason.take() {
                    Some(r) => self.note_reason(r),
                    None => {
                        self.note_reason("Form 下探重写失败".into());
                    }
                }
                false
            }
        }
    }

    /// 按设备 x 范围发射 Do：全左原样、全右包 q/cm/Q 移位、跨带回退
    fn emit_shifted(&mut self, args: &[Val], lo: f32, hi: f32) -> bool {
        let opn = self.op_from("Do", args);
        if hi < self.band_left {
            self.out.push(opn);
            true
        } else if lo > self.band_left + self.cut {
            let wv = match self.shift_vec() {
                Some(w) => w,
                None => {
                    self.note_reason("Do 移位: CTM 退化".into());
                    return false;
                }
            };
            self.modified = true;
            self.out.push(Operation::new("q", vec![]));
            self.out.push(Operation::new(
                "cm",
                vec![
                    num_to_obj(1.0),
                    num_to_obj(0.0),
                    num_to_obj(0.0),
                    num_to_obj(1.0),
                    num_to_obj(wv.0),
                    num_to_obj(wv.1),
                ],
            ));
            self.out.push(opn);
            self.out.push(Operation::new("Q", vec![]));
            true
        } else {
            let name = args
                .iter()
                .rev()
                .find_map(|v| match v {
                    Val::Name(n) => Some(String::from_utf8_lossy(n).into_owned()),
                    _ => None,
                })
                .unwrap_or_default();
            self.note_reason(format!(
                "XObject「{}」墨迹横跨移除带：x=[{:.1}, {:.1}]，带=[{:.1}, {:.1}]",
                name,
                lo,
                hi,
                self.band_left,
                self.band_left + self.cut
            ));
            false
        }
    }

    /// 字体解析（Resources 用页面级 self.res；口径见 resolve_font）
    fn resolve_font(&mut self, name: &[u8]) {
        if let Some(info) = resolve_font(
            self.doc,
            self.res,
            name,
            &mut self.fonts,
            self.shared.as_deref(),
        ) {
            self.font = Some(info);
        }
    }

    /// 当前字体信息
    fn font_info(&self) -> Option<&FontInfo> {
        self.font.as_deref()
    }

    /// TJ 数组的总 advance（口径见 tj_advance 自由函数）
    fn tj_advance(&self, items: &[Val]) -> f32 {
        tj_advance(self.font_info(), items, self.tfs, self.tw, self.tc, self.tz)
    }

    /// 字符串 advance（口径见 str_advance 自由函数）
    fn string_advance(&self, s: &[u8]) -> f32 {
        str_advance(self.font_info(), s, self.tfs, self.tw, self.tc, self.tz)
    }

    fn op_from(&self, name: &str, args: &[Val]) -> Operation {
        let operands: Vec<Object> = args.iter().map(val_to_obj).collect();
        Operation::new(name, operands)
    }

    fn emit(&mut self, name: &str, args: &[Val]) {
        self.out.push(self.op_from(name, args));
    }
}

/// Val → lopdf Object（字符串用字面量形式，write_string 会自动转义）；
/// 数值经 [num_to_obj] 规范化（整数值写整数形式）
pub fn val_to_obj(v: &Val) -> Object {
    match v {
        Val::Num(n) => num_to_obj(*n),
        Val::Name(n) => Object::Name(n.clone()),
        Val::Str(s) => Object::String(s.clone(), StringFormat::Literal),
        Val::Arr(items) => Object::Array(items.iter().map(val_to_obj).collect()),
    }
}

/// f32 数值操作数 → lopdf Object：**整数值写整数形式**。
/// PDF 规范要求 `J`/`j`（线帽/线连接）的操作数为整数，gs 对 `1.0 J` 会报
/// 「found real number when expecting int」并自行修复；整数形式也是最紧凑、
/// 最常见生产者的写法。非整数经 `From<f32>` 加宽为 Real：取最短可回读十进制，
/// 避免 `0.1f32 as f64` 写出 `0.10000000149011612` 这类脏数字
pub fn num_to_obj(n: f32) -> Object {
    if n.is_finite() && n.fract() == 0.0 && n.abs() < 9.0e18 {
        Object::Integer(n as i64)
    } else {
        n.into()
    }
}

/// f64 数值（移位计算结果）→ lopdf Object，规范化规则同 [num_to_obj]；
/// 非整数直接写 Real（值已是加宽后的 f64，保留其现有精度）
fn f64_to_obj(v: f64) -> Object {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.0e18 {
        Object::Integer(v as i64)
    } else {
        Object::Real(v)
    }
}

/// 读取数值操作数（Real/Integer 皆可）
fn read_num_obj(o: &Object) -> Option<f64> {
    match o {
        Object::Real(v) => Some(*v),
        Object::Integer(v) => Some(*v as f64),
        _ => None,
    }
}

/// Val::Str 便捷构造
fn str_obj(s: &[u8]) -> Object {
    Object::String(s.to_vec(), StringFormat::Literal)
}

/// 将操作符第 idx 个数字操作数加上 delta（Real/Integer 皆可移位，
/// 结果经 [f64_to_obj] 规范化重写——整数值仍写整数形式）
pub fn add_to_real(op: &mut Operation, idx: usize, delta: f32) {
    if delta == 0.0 {
        return;
    }
    if let Some(v) = op.operands.get(idx).and_then(read_num_obj) {
        op.operands[idx] = f64_to_obj(v + delta as f64);
    }
}

/// 路径构造操作符的坐标按操作空间平移 (dx, dy)
pub fn shift_path_op(op: &mut Operation, w: (f32, f32)) {
    let idx: &[(usize, usize)] = match op.operator.as_str() {
        "m" | "l" | "re" => &[(0, 1)],
        "c" => &[(0, 1), (2, 3), (4, 5)],
        "v" | "y" => &[(0, 1), (2, 3)],
        _ => return,
    };
    for &(xi, yi) in idx {
        for (i, d) in [(xi, w.0), (yi, w.1)] {
            // 零分量不动操作数（与 add_to_real 的 delta==0 跳过口径一致）
            if d == 0.0 {
                continue;
            }
            if let Some(v) = op.operands.get(i).and_then(read_num_obj) {
                op.operands[i] = f64_to_obj(v + d as f64);
            }
        }
    }
}

// ===================== 页面重建辅助函数（自 main.rs 迁入，行为不变） =====================

/// 解析命令行宽度参数：须为大于 0 的有限数值（`NaN`/`inf`/负值一律拒绝，
/// 否则会经 `f32::min` 退化为最窄空白或绕过收敛检查）
pub fn parse_gap_width(s: &str) -> Result<f32, String> {
    let w: f32 = s
        .parse()
        .map_err(|_| format!("空白宽度必须是数字（收到「{}」）", s))?;
    if !w.is_finite() || w <= 0.0 {
        return Err(format!("空白宽度必须是大于 0 的有限数值（收到「{}」）", s));
    }
    Ok(w)
}

/// 收敛实际移除宽度：不超过所有页最小空白宽度；cut<=1 时 Err
/// 返回 (实际 cut, 最小检测到的空白宽；无任何 gap 页时为 f32::INFINITY)
pub fn compute_cut(gaps: &[Option<(f32, f32)>], gap_width: f32) -> Result<(f32, f32), String> {
    if !gap_width.is_finite() || gap_width <= 0.0 {
        return Err(format!(
            "空白宽度必须是大于 0 的有限数值（收到 {}）",
            gap_width
        ));
    }
    let min_detected = gaps
        .iter()
        .copied()
        .flatten()
        .map(|(l, r)| r - l)
        .fold(f32::INFINITY, f32::min);
    let cut = gap_width.min(min_detected);
    if cut <= 1.0 {
        return Err("空白宽度必须大于 1 pt，且页面需存在足够的中间空白".into());
    }
    Ok((cut, min_detected))
}

// ===================== 处理结果总结（供 CLI 输出） =====================

/// 单页处理结果类别
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageOutcomeKind {
    /// 路径 A：格式保留式重写成功（内容一份）
    Rewritten,
    /// 路径 B：传统 clip 方案（重写失败回退，或未检测到空白按对称处理）
    Fallback,
    /// 跳过未处理（页面过窄、Resources 不可用等）
    Skipped,
}

/// 单页处理结果（第二遍产物，供总结输出）
#[derive(Debug, Clone, PartialEq)]
pub struct PageOutcome {
    pub page_num: u32,
    pub kind: PageOutcomeKind,
    /// Fallback：回退原因；Skipped：跳过原因；Rewritten：None
    pub detail: Option<String>,
}

/// 汇总处理结果，生成总结文本（纯函数，便于测试）
/// 着重说明：实际裁剪宽度（及是否相对指定值收敛）、回退页面及原因、跳过页面
pub fn build_summary(
    requested: f32,
    cut: f32,
    total_pages: usize,
    outcomes: &[PageOutcome],
) -> String {
    let rewritten = outcomes
        .iter()
        .filter(|o| o.kind == PageOutcomeKind::Rewritten)
        .count();
    let fallback = outcomes
        .iter()
        .filter(|o| o.kind == PageOutcomeKind::Fallback)
        .count();
    let skipped = outcomes
        .iter()
        .filter(|o| o.kind == PageOutcomeKind::Skipped)
        .count();

    let mut lines: Vec<String> = Vec::new();
    lines.push("========== 处理总结 ==========".into());
    lines.push(format!(
        "总页数: {} | 重写成功: {} | 回退传统方案: {} | 跳过: {}",
        total_pages, rewritten, fallback, skipped
    ));
    if cut < requested - 0.005 {
        lines.push(format!(
            "实际裁剪宽度: {:.1} pt（指定 {:.1} pt，因超过实际最窄空白而收敛）",
            cut, requested
        ));
    } else {
        lines.push(format!("实际裁剪宽度: {:.1} pt（指定值全部应用）", cut));
    }

    if fallback > 0 {
        lines.push(
            "以下页面回退传统方案（内容存在两份，文本层 ×2，编辑工具中段落可能被拆块）:".into(),
        );
        for o in outcomes
            .iter()
            .filter(|o| o.kind == PageOutcomeKind::Fallback)
        {
            lines.push(format!(
                "  - 第 {} 页: {}",
                o.page_num,
                o.detail.as_deref().unwrap_or("未知原因")
            ));
        }
    }
    if skipped > 0 {
        lines.push("以下页面被跳过:".into());
        for o in outcomes
            .iter()
            .filter(|o| o.kind == PageOutcomeKind::Skipped)
        {
            lines.push(format!(
                "  - 第 {} 页: {}",
                o.page_num,
                o.detail.as_deref().unwrap_or("未知原因")
            ));
        }
    }
    lines.join("\n")
}

/// 构建封装原页面内容的 Form XObject 流（BBox = 原页面框，Resources 从页复制）
pub fn build_form_stream(
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    resources: &Object,
    content: Vec<u8>,
) -> Stream {
    let mut form_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Form",
        "FormType" => 1,
        "BBox" => vec![num_to_obj(x1), num_to_obj(y1), num_to_obj(x2), num_to_obj(y2)],
    };
    // 将 Resources 复制到 Form XObject，确保字体等资源可用
    if let Ok(res_dict) = resources.as_dict() {
        form_dict.set("Resources", Object::Dictionary(res_dict.clone()));
    }
    Stream::new(form_dict, content)
}

/// 将 Form XObject 注册进页面 /Resources /XObject（内联字典提取为独立对象）
pub fn register_form_xobject(
    doc: &mut Document,
    page_dict: &Dictionary,
    page_id: ObjectId,
    form_name: &[u8],
    form_id: ObjectId,
) {
    // 确保页面有 Resources 对象
    let resources_id = match page_dict.get(b"Resources") {
        Ok(Object::Reference(id)) => *id,
        Ok(Object::Dictionary(d)) => {
            // 内联字典 → 提取为独立对象
            doc.add_object(Object::Dictionary(d.clone()))
        }
        _ => doc.add_object(Dictionary::new()),
    };

    // 更新页面对 Resources 的引用
    if let Ok(Object::Dictionary(d)) = doc.get_object_mut(page_id) {
        d.set("Resources", Object::Reference(resources_id));
    }

    // 在 Resources 中添加 XObject 条目（先不可变读取既有 /XObject 再写回，
    // 避免可变借用冲突）
    let existing_xobjects = match doc.get_object(resources_id) {
        Ok(Object::Dictionary(res_dict)) => match res_dict.get(b"XObject") {
            Ok(Object::Dictionary(xo)) => xo.clone(),
            // 既有 /XObject 可能为间接引用：解引用克隆既有条目再并入新条目
            // （直接以 Dictionary::new() 兜底会丢弃全部既有 XObject 条目）
            Ok(Object::Reference(id)) => match doc.get_object(*id) {
                Ok(Object::Dictionary(xo)) => xo.clone(),
                Ok(Object::Stream(s)) => s.dict.clone(),
                _ => Dictionary::new(),
            },
            _ => Dictionary::new(),
        },
        _ => Dictionary::new(),
    };
    if let Ok(Object::Dictionary(res_dict)) = doc.get_object_mut(resources_id) {
        let mut xobjects = existing_xobjects;
        xobjects.set(form_name.to_vec(), Object::Reference(form_id));
        res_dict.set("XObject", Object::Dictionary(xobjects));
    }
}

/// 构建新页面内容流：左半保留 [x1, band_left]，右半保留并整体左移 cut。
/// 注意裁剪矩形必须在 cm 之前定义（新页面坐标系），否则会随平移一起偏移
pub fn build_crop_content(
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    band_left: f32,
    cut: f32,
    form_name: &[u8],
) -> Content {
    let height = y2 - y1;
    Content {
        operations: vec![
            // ===== 左半边：保留 [x1, band_left] =====
            Operation::new("q", vec![]),
            Operation::new(
                "re",
                vec![
                    num_to_obj(x1),
                    num_to_obj(y1),
                    num_to_obj(band_left - x1),
                    num_to_obj(height),
                ],
            ),
            Operation::new("W", vec![]),
            Operation::new("n", vec![]),
            Operation::new("Do", vec![Object::Name(form_name.to_vec())]),
            Operation::new("Q", vec![]),
            // ===== 右半边：保留 [band_right, x2]，整体左移 cut =====
            Operation::new("q", vec![]),
            Operation::new(
                "re",
                vec![
                    num_to_obj(band_left),
                    num_to_obj(y1),
                    num_to_obj(x2 - cut - band_left),
                    num_to_obj(height),
                ],
            ),
            Operation::new("W", vec![]),
            Operation::new("n", vec![]),
            Operation::new(
                "cm",
                vec![
                    num_to_obj(1.0),
                    num_to_obj(0.0),
                    num_to_obj(0.0),
                    num_to_obj(1.0),
                    num_to_obj(-cut),
                    num_to_obj(0.0),
                ],
            ),
            Operation::new("Do", vec![Object::Name(form_name.to_vec())]),
            Operation::new("Q", vec![]),
        ],
    }
}

/// 替换页面 Contents/MediaBox，并处理 CropBox/TrimBox/BleedBox/ArtBox 的
/// 继承与收窄：MediaBox 收窄后，继承的 CropBox 若不处理，阅读器仍按旧框
/// 显示、右部出现空白——故先读取页本地与祖先框（不可变阶段），再写回
/// （可变阶段）：
/// - CropBox：页本地或继承任一存在 → 写页本地收窄版（x_max 钳制到新
///   MediaBox 右缘，其余三边保留原值；原实现会把窄 CropBox 撑回整幅）
/// - TrimBox/BleedBox/ArtBox：页本地存在 → 删除；仅继承存在且 x_max 超出
///   新右缘 → 写页本地收窄版（防继承框超出新页框）；已在新页框内则不动
#[allow(clippy::too_many_arguments)]
pub fn update_page_boxes(
    doc: &mut Document,
    page_id: ObjectId,
    new_content_id: ObjectId,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    cut: f32,
) {
    let new_right = x2 - cut;
    // 不可变阶段：收集页本地框与继承框
    let page_dict = match doc.get_object(page_id) {
        Ok(Object::Dictionary(d)) => d.clone(),
        _ => return,
    };
    let crop_box = get_page_box(doc, &page_dict, page_id, b"CropBox");
    let mut inherited_other: Vec<(&[u8], [f32; 4])> = Vec::new();
    for key in [b"TrimBox".as_slice(), b"BleedBox", b"ArtBox"] {
        let Some(o) = ancestor_inherit(doc, &page_dict, key) else {
            continue;
        };
        let Some(arr) = deref_array(doc, o) else {
            continue;
        };
        let vals: Vec<f32> = arr.iter().filter_map(|e| deref_num(doc, e)).collect();
        if let Ok(v) = vals.try_into() {
            inherited_other.push((key, v));
        }
    }
    let clamp = |b: [f32; 4]| -> Object {
        Object::Array(vec![
            num_to_obj(b[0]),
            num_to_obj(b[1]),
            num_to_obj(b[2].min(new_right)),
            num_to_obj(b[3]),
        ])
    };
    if let Ok(Object::Dictionary(d)) = doc.get_object_mut(page_id) {
        d.set("Contents", Object::Reference(new_content_id));
        d.set(
            "MediaBox",
            Object::Array(vec![
                num_to_obj(x1),
                num_to_obj(y1),
                num_to_obj(new_right),
                num_to_obj(y2),
            ]),
        );
        if let Some(cb) = crop_box {
            d.set("CropBox", clamp(cb));
        }
        for key in [b"TrimBox".as_slice(), b"BleedBox", b"ArtBox"] {
            d.remove(key);
        }
        for (key, b) in inherited_other {
            if b[2] > new_right {
                d.set(key, clamp(b));
            }
        }
    }
}
