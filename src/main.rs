use anyhow::{Context, Result};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use rayon::prelude::*;
use std::env;
use std::sync::{Arc, OnceLock};

use pdf_crop_dual::{
    DescendGuard, PageOutcome, PageOutcomeKind, SharedFonts, Walk, blocked_rotate_angle,
    build_crop_content, build_form_stream, build_summary, compute_cut, detect_gap, get_mediabox,
    get_page_box, get_resources, page_content_decoded, page_resources_dict, parse_gap_width,
    prune_unreferenced, register_form_xobject, rewrite_page_with_shared, update_page_boxes,
};

fn main() {
    // 顶层统一错误处理：anyhow 上下文链以单行形式呈现，避免裸 expect/panic
    if let Err(e) = run() {
        eprintln!("错误：{e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let (input_path, output_path, gap_width) = parse_args()?;

    let mut doc =
        Document::load(&input_path).with_context(|| format!("无法加载 PDF: {input_path}"))?;
    let pages = doc.get_pages();

    println!(
        "共 {} 页，准备裁剪中间空白（指定宽度 = {} pt）",
        pages.len(),
        gap_width
    );

    // ---------- 第一遍：扫描每页内容，检测真实中间空白（rayon 并行，只读） ----------
    // 各页扫描相互独立且只读共享 &Document（lopdf 的 Document 为纯数据容器，自动
    // Sync）；每页的日志行先收集，全部完成后按页序输出，保证与串行运行输出一致
    // 文档级共享字体缓存：两遍并行阶段共享，避免每页重复解析字体 /W 表
    let shared_fonts: Arc<SharedFonts> = Arc::new(SharedFonts::new());
    let page_list: Vec<(u32, ObjectId)> = pages.iter().map(|(&n, &id)| (n, id)).collect();
    let scans: Vec<ScanResult> = page_list
        .par_iter()
        .map(|&(page_num, page_id)| scan_page(&doc, page_num, page_id, &shared_fonts))
        .collect();
    for s in &scans {
        emit_logs(&s.logs);
    }
    let plans: Vec<PagePlan> = scans.iter().filter_map(|s| s.plan).collect();

    // 实际移除宽度不超过所有页的最小空白宽度，保证每页输出宽度一致
    let gaps: Vec<Option<(f32, f32)>> = plans.iter().map(|p| p.gap).collect();
    let (cut, min_detected) =
        compute_cut(&gaps, gap_width).map_err(|msg| anyhow::anyhow!("{}", msg))?;
    if min_detected.is_finite() && (cut - gap_width).abs() > 0.005 {
        println!(
            "提示：最窄页面的空白仅 {:.1} pt，移除宽度由 {:.1} 调整为 {:.1} pt",
            min_detected, gap_width, cut
        );
    }

    // ---------- 第二遍阶段一：逐页规划（rayon 并行，只读） ----------
    // 计算移除带、尝试格式保留式重写、编码内容流、构建回退用 Form——全部只读，
    // 产物（PageWork）收集后交串行阶段写回。下探守卫数据（全文档引用计数 +
    // 逐页 Resources 可达性）在首次下探时经 OnceLock 构建一次、跨页共享：
    // 无下探的文档不付构建成本，系统性下探的文档也只付一次全档扫描
    let guard = OnceLock::new();
    let plan_results: Vec<Option<PlanResult>> = scans
        .par_iter()
        .map(|s| {
            s.plan
                .map(|p| plan_page(&doc, &p, cut, &guard, &shared_fonts))
        })
        .collect();

    // ---------- 第二遍阶段二：按页序串行写回文档 ----------
    // 写回必须串行且按页序：form_updates 就地改写 Form 流、add_object 按页序分配
    // 对象 ID、update_page_boxes 更新页框，均需 &mut Document；按页序串行保证
    // 输出与串行运行逐字节一致。致命错误（如获取页面对象失败）也在此按页序上抛。
    // 扫描阶段被剔除的页（plan=None）在此合成 Skipped 条目，保证总结的「总页数」
    // 等于「重写+回退+跳过」之和、被剔除页在总结中可查
    let mut outcomes: Vec<PageOutcome> = Vec::with_capacity(scans.len());
    // 被新内容流替换的旧页面内容流 ID：写回全部页面后统一清理引用计数为 0
    // 的孤儿（见 prune_unreferenced），避免输出比输入多出整套旧内容流
    let mut replaced_contents: Vec<ObjectId> = Vec::new();
    for (scan, pr) in scans.into_iter().zip(plan_results) {
        let Some(pr) = pr else {
            outcomes.push(PageOutcome {
                page_num: scan.page_num,
                kind: PageOutcomeKind::Skipped,
                detail: scan.skip_reason,
            });
            continue;
        };
        emit_logs(&pr.logs);
        let work = pr.work?;
        let (outcome, old_ids) = apply_page(&mut doc, &pr.plan, work, cut);
        outcomes.push(outcome);
        replaced_contents.extend(old_ids);
    }
    prune_unreferenced(&mut doc, &replaced_contents);

    // 压缩并经临时文件原子保存：直接覆盖输出路径时中途失败会丢失原文件
    // （输入=输出时尤甚）；先写同目录临时文件再 rename，失败时清理临时文件
    doc.compress();
    let tmp_path = format!("{}.tmp-{}", output_path, std::process::id());
    if let Err(e) = doc.save(&tmp_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e).with_context(|| format!("保存 PDF 失败: {output_path}"));
    }
    std::fs::rename(&tmp_path, &output_path)
        .with_context(|| format!("保存 PDF 失败: {output_path}"))?;

    println!("完成！输出文件: {}", output_path);
    println!();
    println!("{}", build_summary(gap_width, cut, pages.len(), &outcomes));
    Ok(())
}

/// 解析命令行参数；数量错误时打印用法并退出，宽度非数字时返回带上下文的错误
fn parse_args() -> Result<(String, String, f32)> {
    let args: Vec<String> = env::args().collect();
    if args.len() != 4 {
        eprintln!(
            "用法: {} <输入.pdf> <输出.pdf> <要裁剪掉的空白宽度>",
            args[0]
        );
        eprintln!("  要裁剪掉的空白宽度: 要移除的空白带宽度（PDF 点单位，如 80）");
        eprintln!("  程序会自动检测每页真实空白的位置；指定宽度超过实际空白时自动收敛为实际值");
        eprintln!("  示例: {} input-dual.pdf output.pdf 80", args[0]);
        std::process::exit(1);
    }
    let gap_width = parse_gap_width(&args[3]).map_err(anyhow::Error::msg)?;
    Ok((args[1].clone(), args[2].clone(), gap_width))
}

/// 并行阶段收集的日志行（区分 stdout/stderr）：并行结束后按页序经 emit_logs
/// 输出，保证与串行运行的输出顺序一致
enum LogLine {
    Out(String),
    Err(String),
}

fn emit_logs(logs: &[LogLine]) {
    for l in logs {
        match l {
            LogLine::Out(s) => println!("{s}"),
            LogLine::Err(s) => eprintln!("{s}"),
        }
    }
}

/// 单页裁剪计划（第一遍扫描产物）；全字段 Copy，并行阶段间按值传递
#[derive(Clone, Copy)]
struct PagePlan {
    page_num: u32,
    page_id: ObjectId,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    gap: Option<(f32, f32)>,
    /// 空白页：Walk 无任何墨迹区间（内容不可解析的页也会落入此处，
    /// 但只影响日志/总结措辞——回退机制与普通页完全相同）
    blank: bool,
}

/// 移除带 [band_left, band_right]：检测到空白时在其内居中，否则退回页面对称；
/// 端点钳制在页面框内（第一遍规划与回退构建共用同一口径）
fn removal_band(plan: &PagePlan, cut: f32) -> (f32, f32) {
    let total_width = plan.x2 - plan.x1;
    let (band_left, band_right) = match plan.gap {
        Some((l, r)) => {
            let c = (l + r) / 2.0;
            (c - cut / 2.0, c + cut / 2.0)
        }
        None => {
            let s = plan.x1 + (total_width - cut) / 2.0;
            (s, s + cut)
        }
    };
    (
        band_left.max(plan.x1).min(plan.x2),
        band_right.max(plan.x1).min(plan.x2),
    )
}

/// 单页扫描结果（第一遍）：plan 为 None 表示该页被剔除（skip_reason 为原因，
/// 供总结合成 Skipped 条目；日志行同步打出）
struct ScanResult {
    page_num: u32,
    plan: Option<PagePlan>,
    skip_reason: Option<String>,
    logs: Vec<LogLine>,
}

/// 第一遍扫描单页（只读，可跨页并行）；页对象/MediaBox 失败时 plan 为 None，
/// 缺 Resources 时返回 gap=None 的正常计划（不打错误消息）
fn scan_page(
    doc: &Document,
    page_num: u32,
    page_id: ObjectId,
    shared_fonts: &Arc<SharedFonts>,
) -> ScanResult {
    let mut logs = Vec::new();
    let page_obj = match doc.get_object(page_id) {
        Ok(o) => o,
        Err(e) => {
            let reason = format!("获取页面对象失败: {}", e);
            logs.push(LogLine::Err(format!("跳过第 {} 页：{}", page_num, reason)));
            return ScanResult {
                page_num,
                plan: None,
                skip_reason: Some(reason),
                logs,
            };
        }
    };
    let page_dict = match page_obj {
        Object::Dictionary(d) => d,
        _ => {
            let reason = "页面对象不是字典".to_string();
            logs.push(LogLine::Err(format!("跳过第 {} 页：{}", page_num, reason)));
            return ScanResult {
                page_num,
                plan: None,
                skip_reason: Some(reason),
                logs,
            };
        }
    };
    let mediabox = match get_mediabox(doc, page_dict, page_id) {
        Ok(m) => m,
        Err(e) => {
            let reason = format!("无法获取 MediaBox: {}", e);
            logs.push(LogLine::Err(format!("跳过第 {} 页：{}", page_num, reason)));
            return ScanResult {
                page_num,
                plan: None,
                skip_reason: Some(reason),
                logs,
            };
        }
    };
    let (x1, y1, x2, y2) = (mediabox[0], mediabox[1], mediabox[2], mediabox[3]);

    // 旋转页禁止水平裁剪：90/270 度时用户空间的水平平移会变成视觉上的
    // 竖直平移，裁剪会破坏版面（0/180 度几何上安全，照常处理）
    if let Some(angle) = blocked_rotate_angle(doc, page_dict, page_id) {
        let reason = if angle.is_finite() {
            format!("页面带 /Rotate {angle:.0} 度旋转（水平平移会变成视觉竖直平移），跳过处理")
        } else {
            "/Rotate 条目非数字（无法证明页面未旋转），跳过处理".to_string()
        };
        logs.push(LogLine::Err(format!("跳过第 {} 页：{}", page_num, reason)));
        return ScanResult {
            page_num,
            plan: None,
            skip_reason: Some(reason),
            logs,
        };
    }

    let (gap, blank) = match page_resources_dict(doc, page_dict, page_id) {
        Some(res) => {
            // 严格解码：解压失败的页剔除（lopdf 的 get_page_content 会静默
            // 回退为原始压缩字节，Walk 量测不到墨迹、回退路径还会封装
            // 不可渲染的压缩流）
            let content = match page_content_decoded(doc, page_id) {
                Ok(c) => c,
                Err(e) => {
                    let reason = format!("页面内容流解码失败: {}", e);
                    logs.push(LogLine::Err(format!("跳过第 {} 页：{}", page_num, reason)));
                    return ScanResult {
                        page_num,
                        plan: None,
                        skip_reason: Some(reason),
                        logs,
                    };
                }
            };
            let mut walker = Walk::with_shared(doc, Some(shared_fonts.clone()));
            walker.walk(&content, Some(res), 0);
            // 空白页（无任何墨迹）单独措辞，不与「有内容但未检测到清晰空白」混淆
            let blank = walker.intervals.is_empty();
            // 检测基准用可见页框：CropBox（页本地或继承）优先于 MediaBox，
            // CropBox 比 MediaBox 窄时以 MediaBox 中线判定会错位
            let (dx1, dx2) = get_page_box(doc, page_dict, page_id, b"CropBox")
                .map(|b| (b[0], b[2]))
                .unwrap_or((x1, x2));
            let g = detect_gap(&walker.intervals, dx1, dx2);
            match g {
                Some((l, r)) => logs.push(LogLine::Out(format!(
                    "第 {} 页：检测到中间空白 [{:.1}, {:.1}]（宽 {:.1} pt）",
                    page_num,
                    l,
                    r,
                    r - l
                ))),
                None => logs.push(LogLine::Out(format!(
                    "第 {} 页：{}",
                    page_num,
                    if blank {
                        "空白页（无墨迹），页宽随全书对齐"
                    } else {
                        "未检测到明显空白，按页面对称处理"
                    }
                ))),
            }
            (g, blank)
        }
        None => (None, false),
    };

    ScanResult {
        page_num,
        plan: Some(PagePlan {
            page_num,
            page_id,
            x1,
            y1,
            x2,
            y2,
            gap,
            blank,
        }),
        skip_reason: None,
        logs,
    }
}

/// 单页处理方式（第二遍阶段一的产物，由串行阶段 apply_page 写回文档）
enum PageWork {
    /// 页面跳过：detail 为原因（供总结输出）
    Skipped { detail: String },
    /// 重写成功：encoded 为已编码的新内容流字节，form_updates 为需就地重写的
    /// Form 流清单（写回时替换流内容、去压缩声明、更新 Length）
    Rewritten {
        encoded: Vec<u8>,
        form_updates: Vec<(ObjectId, Vec<u8>)>,
    },
    /// 回退传统 clip 方案：reason 供总结输出；form_stream 为封装原页内容的
    /// Form XObject，encoded_crop 为已编码的裁剪内容流，page_dict 为注册
    /// Form 所需的页资源字典（克隆）
    Fallback {
        reason: String,
        page_dict: Dictionary,
        form_stream: Stream,
        encoded_crop: Vec<u8>,
    },
}

/// 第二遍阶段一的单页结果：plan 与日志行 + 处理方式。
/// work 为 Err 表示致命错误（并行阶段无法上抛），由串行阶段按页序传播
struct PlanResult {
    plan: PagePlan,
    logs: Vec<LogLine>,
    work: Result<PageWork>,
}

/// 第二遍阶段一：单页处理规划（只读，可跨页并行）。
/// 计算移除带、检测到空白时尝试格式保留式重写（左侧原样、右侧物理左移 cut，
/// 内容只存在一份且保留原有 Form 结构）；重写失败或未检测到空白时并行构建
/// 回退用 Form 与裁剪内容流。致命错误（获取页面对象失败）存入 work 的 Err。
/// `guard` 为跨页共享的下探守卫数据（首次下探时经 OnceLock 惰性构建）
fn plan_page(
    doc: &Document,
    plan: &PagePlan,
    cut: f32,
    guard: &OnceLock<DescendGuard>,
    shared_fonts: &Arc<SharedFonts>,
) -> PlanResult {
    let mut logs = Vec::new();
    let PagePlan {
        page_num,
        page_id,
        x1,
        x2,
        gap,
        ..
    } = *plan;
    let total_width = x2 - x1;

    if total_width <= cut {
        let detail = format!(
            "页面宽度 ({:.1}) 小于等于移除宽度 ({:.1})",
            total_width, cut
        );
        logs.push(LogLine::Err(format!("  跳过：{}", detail)));
        return PlanResult {
            plan: *plan,
            logs,
            work: Ok(PageWork::Skipped { detail }),
        };
    }

    let (band_left, band_right) = removal_band(plan, cut);
    let new_width = total_width - cut;
    logs.push(LogLine::Out(format!(
        "  原宽: {:.1}, 新宽: {:.1}, 移除区域: [{:.1}, {:.1}]",
        total_width, new_width, band_left, band_right
    )));

    let page_obj = match doc.get_object(page_id) {
        Ok(o) => o,
        Err(e) => {
            let err =
                anyhow::Error::new(e).context(format!("获取页面对象失败（第 {page_num} 页）"));
            return PlanResult {
                plan: *plan,
                logs,
                work: Err(err),
            };
        }
    };
    let page_dict = match page_obj {
        Object::Dictionary(d) => d.clone(),
        _ => {
            let detail = "页面对象不是字典".to_string();
            logs.push(LogLine::Err(format!("  跳过：{}", detail)));
            return PlanResult {
                plan: *plan,
                logs,
                work: Ok(PageWork::Skipped { detail }),
            };
        }
    };

    // 获取原始页面内容流（已解码合并）与 Resources（字体、图片等）；
    // 扫描阶段已严格解码通过，此处失败仅为防御——按跳过处理而非封装坏流
    let original_content = match page_content_decoded(doc, page_id) {
        Ok(c) => c,
        Err(e) => {
            let detail = format!("页面内容流解码失败: {}", e);
            logs.push(LogLine::Err(format!("  跳过：{}", detail)));
            return PlanResult {
                plan: *plan,
                logs,
                work: Ok(PageWork::Skipped { detail }),
            };
        }
    };
    let resources = match get_resources(doc, &page_dict, page_id) {
        Ok(r) => r,
        Err(e) => {
            let detail = format!("无法获取 Resources: {}", e);
            logs.push(LogLine::Err(format!("  跳过：{}", detail)));
            return PlanResult {
                plan: *plan,
                logs,
                work: Ok(PageWork::Skipped { detail }),
            };
        }
    };

    if gap.is_some() {
        let res_dict = page_resources_dict(doc, &page_dict, page_id);
        match rewrite_page_with_shared(
            doc,
            &original_content,
            res_dict,
            band_left,
            cut,
            guard,
            shared_fonts,
        ) {
            Ok(outcome) => {
                if !outcome.form_updates.is_empty() {
                    logs.push(LogLine::Out(format!(
                        "  第 {} 页：内层 Form 下探重写（{} 个 Form 流就地平移）",
                        page_num,
                        outcome.form_updates.len()
                    )));
                }
                let work = outcome
                    .content
                    .encode()
                    .context("编码新内容流失败")
                    .map(|encoded| PageWork::Rewritten {
                        encoded,
                        form_updates: outcome.form_updates,
                    });
                PlanResult {
                    plan: *plan,
                    logs,
                    work,
                }
            }
            Err(reason) => {
                logs.push(LogLine::Err(format!(
                    "  第 {} 页重写失败，回退传统方案：{}",
                    page_num, reason
                )));
                PlanResult {
                    plan: *plan,
                    logs,
                    work: build_fallback_work(
                        plan,
                        band_left,
                        cut,
                        &resources,
                        original_content,
                        page_dict,
                        reason,
                    ),
                }
            }
        }
    } else {
        // 无空白回退：空白页（Walk 无墨迹）单独措辞，机制仍是页面对称移除带
        let reason = if plan.blank {
            "空白页（无墨迹），页宽随全书对齐"
        } else {
            "未检测到中间空白，按页面对称处理"
        };
        PlanResult {
            plan: *plan,
            logs,
            work: build_fallback_work(
                plan,
                band_left,
                cut,
                &resources,
                original_content,
                page_dict,
                reason.to_string(),
            ),
        }
    }
}

/// 回退路径产物的构建（并行阶段调用）：封装原页内容为 Form XObject、
/// 构建并编码裁剪内容流；编码错误经 anyhow 上抛（串行阶段按页序传播）
fn build_fallback_work(
    plan: &PagePlan,
    band_left: f32,
    cut: f32,
    resources: &Object,
    content: Vec<u8>,
    page_dict: Dictionary,
    reason: String,
) -> Result<PageWork> {
    let form_name_bytes = format!("FormX{}", plan.page_num).into_bytes();
    let form_stream = build_form_stream(plan.x1, plan.y1, plan.x2, plan.y2, resources, content);
    let encoded_crop = build_crop_content(
        plan.x1,
        plan.y1,
        plan.x2,
        plan.y2,
        band_left,
        cut,
        &form_name_bytes,
    )
    .encode()
    .context("编码新内容流失败")?;
    Ok(PageWork::Fallback {
        reason,
        page_dict,
        form_stream,
        encoded_crop,
    })
}

/// 第二遍阶段二：单页写回（必须按页序串行执行，见 run() 中注释）。
/// 内容流字节与回退 Form 已在并行阶段构建/编码完毕，此处只做文档变更：
/// form_updates 就地重写、add_object 登记新流、update_page_boxes 更新页框。
/// 返回 `(结果, 被替换的旧内容流 ID)`：旧流待全部页面写回后统一清理孤儿
fn apply_page(
    doc: &mut Document,
    plan: &PagePlan,
    work: PageWork,
    cut: f32,
) -> (PageOutcome, Vec<ObjectId>) {
    let PagePlan {
        page_num,
        page_id,
        x1,
        y1,
        x2,
        y2,
        ..
    } = *plan;
    match work {
        PageWork::Skipped { detail } => (
            PageOutcome {
                page_num,
                kind: PageOutcomeKind::Skipped,
                detail: Some(detail),
            },
            Vec::new(),
        ),
        PageWork::Rewritten {
            encoded,
            form_updates,
        } => {
            // 内层 Form 下探：把需就地重写的 Form 流写回文档（替换流内容、
            // 去掉压缩声明、更新 Length）。内容仍只存在一份，格式保留不破坏；
            // 引用计数与跨页可达守卫已在重写器内校验（下探链均为独占 Form）。
            // 写回失败（对象缺失或非流）实际不可达——规划阶段刚在同一文档上
            // 验证过；一旦触发则页面内容与 Form 本体不一致（移除带残墨），
            // 必须显式告警而非静默跳过
            for (fid, bytes) in &form_updates {
                match doc.get_object_mut(*fid) {
                    Ok(Object::Stream(st)) => {
                        st.content = bytes.clone();
                        st.dict.remove(b"Filter");
                        st.dict.remove(b"DecodeParms");
                        st.dict.set(b"Length", Object::Integer(bytes.len() as i64));
                    }
                    _ => eprintln!(
                        "  警告：第 {} 页 Form {:?} 写回失败（对象缺失或非流），就地重写未生效——输出在移除带内可能有残墨",
                        page_num, fid
                    ),
                }
            }
            let old_ids = doc.get_page_contents(page_id);
            let new_content_id = doc.add_object(Stream::new(dictionary! {}, encoded));
            update_page_boxes(doc, page_id, new_content_id, x1, y1, x2, y2, cut);
            (
                PageOutcome {
                    page_num,
                    kind: PageOutcomeKind::Rewritten,
                    detail: None,
                },
                old_ids,
            )
        }
        PageWork::Fallback {
            reason,
            page_dict,
            form_stream,
            encoded_crop,
        } => {
            // 传统 clip 方案：注册封装 Form 进页面 Resources，再以裁剪内容流替换页 Contents
            let form_name_bytes = format!("FormX{}", page_num).into_bytes();
            let form_id = doc.add_object(form_stream);
            register_form_xobject(doc, &page_dict, page_id, &form_name_bytes, form_id);
            let old_ids = doc.get_page_contents(page_id);
            let new_content_id = doc.add_object(Stream::new(dictionary! {}, encoded_crop));
            update_page_boxes(doc, page_id, new_content_id, x1, y1, x2, y2, cut);
            (
                PageOutcome {
                    page_num,
                    kind: PageOutcomeKind::Fallback,
                    detail: Some(reason),
                },
                old_ids,
            )
        }
    }
}
