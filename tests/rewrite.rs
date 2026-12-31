//! rewrite_page 格式保留式重写单元测试（分类、文本移位修正、Form/Image、回退、与 Walk 一致性）

mod common;

use common::{
    assert_ops, attach_single_page, eo, form_xobject, image_xobject, page_resources, type1_font,
};
use lopdf::{Dictionary, Document, Object, ObjectId, dictionary};
use pdf_crop_dual::{Walk, detect_gap, rewrite_page};

/// 含 F1 字体：FirstChar=32，Widths 覆盖码字 32..=66
/// （空格=500、'A'=500、'B'=1000、其余 0）→ @10pt 'A'=5pt, 'B'=10pt
fn doc_with_font() -> (Document, ObjectId) {
    let mut doc = Document::new();
    let mut widths = vec![0.0f32; 35];
    widths[0] = 500.0; // 空格（码字 32）
    widths[33] = 500.0; // 'A'（码字 65）
    widths[34] = 1000.0; // 'B'（码字 66）
    let f = type1_font(&mut doc, 32, &widths);
    let res = page_resources(&[(b"F1", f)], &[]);
    let res_id = doc.add_object(Object::Dictionary(res));
    (doc, res_id)
}

fn res_of(doc: &Document, id: ObjectId) -> &Dictionary {
    doc.get_object(id).unwrap().as_dict().unwrap()
}

// 以下多数用例使用 band [500, 600)（band_left=500, cut=100）

#[test]
fn left_unchanged_right_shifted_left() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"BT /F1 10 Tf 100 500 Td (AB) Tj ET 610 0 10 10 re f",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("Td", vec![100.0, 500.0]),
            ("Tj", vec![], vec![b"AB".to_vec()], vec![]),
            eo("ET", vec![]),
            eo("re", vec![510.0, 0.0, 10.0, 10.0]),
            eo("f", vec![]),
        ],
        "左原样右左移",
    );
    // TJ 数组：范围 [650, 663]（'A'5 + (-200/1000)·10 + 'B'10 = 13pt）全右 →
    // Tm 左移 100、数组原样重发（元素集 -200/A/B 被钉住）
    let out = rewrite_page(
        &doc,
        b"BT /F1 10 Tf 1 0 0 1 650 500 Tm [(A) -200 (B)] TJ ET",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("Tm", vec![1.0, 0.0, 0.0, 1.0, 550.0, 500.0]),
            (
                "TJ",
                vec![-200.0],
                vec![b"A".to_vec(), b"B".to_vec()],
                vec![],
            ),
            eo("ET", vec![]),
        ],
        "TJ 右侧左移",
    );
}

#[test]
fn right_tm_origin_uses_only_ctm_inverse_correction() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"BT /F1 10 Tf 1 0 0 1 650 500 Tm (AB) Tj ET",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    // 发射 Tm 的 e = 650 - 100 = 550；内部状态仍按原位置校验
    assert_ops(
        &out,
        &[
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("Tm", vec![1.0, 0.0, 0.0, 1.0, 550.0, 500.0]),
            ("Tj", vec![], vec![b"AB".to_vec()], vec![]),
            eo("ET", vec![]),
        ],
        "右侧 Tm",
    );
    // 非单位 Tm 线性部分（2× 缩放）：修正仍只走 CTM 逆（ctm 单位 → de=-100）；
    // 若误用 ptm 逆（det=4）得 de=-50 → 发射 600，打挂
    let out = rewrite_page(
        &doc,
        b"BT /F1 10 Tf 2 0 0 2 650 500 Tm (A) Tj ET",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("Tm", vec![2.0, 0.0, 0.0, 2.0, 550.0, 500.0]),
            ("Tj", vec![], vec![b"A".to_vec()], vec![]),
            eo("ET", vec![]),
        ],
        "2x 缩放 Tm",
    );
}

#[test]
fn td_from_left_to_right() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"BT /F1 10 Tf 1 0 0 1 100 500 Tm 520 0 Td (A) Tj ET",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    // 新位置 620（右）、前位置 100（左）：δ = -cut → 发射 520 - 100 = 420
    assert_ops(
        &out,
        &[
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("Tm", vec![1.0, 0.0, 0.0, 1.0, 100.0, 500.0]),
            eo("Td", vec![420.0, 0.0]),
            ("Tj", vec![], vec![b"A".to_vec()], vec![]),
            eo("ET", vec![]),
        ],
        "Td 左→右",
    );
    // 2× 缩放行矩阵：Td 偏移经线性部分（e' = 100 + 450·2 = 1000，右）；
    // 修正走 ptm 逆：(-100·2/4, 0) = (-50, 0) → 发射 450 - 50 = 400；
    // 若丢缩放当设备空间，e' = 550 落带内 → None，expect 打挂
    let out = rewrite_page(
        &doc,
        b"BT /F1 10 Tf 2 0 0 2 100 500 Tm 450 0 Td (A) Tj ET",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("Tm", vec![2.0, 0.0, 0.0, 2.0, 100.0, 500.0]),
            eo("Td", vec![400.0, 0.0]),
            ("Tj", vec![], vec![b"A".to_vec()], vec![]),
            eo("ET", vec![]),
        ],
        "2x 缩放 Td 跨带",
    );
}

#[test]
fn td_from_right_to_left() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"BT /F1 10 Tf 1 0 0 1 650 500 Tm -520 0 Td (A) Tj ET",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    // Tm 发射 e=550；新位置 130（左）、前位置 650（右）：δ = +cut → 发射 -520 + 100 = -420
    assert_ops(
        &out,
        &[
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("Tm", vec![1.0, 0.0, 0.0, 1.0, 550.0, 500.0]),
            eo("Td", vec![-420.0, 0.0]),
            ("Tj", vec![], vec![b"A".to_vec()], vec![]),
            eo("ET", vec![]),
        ],
        "Td 右→左",
    );
}

#[test]
fn text_crossing_band_falls_back() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    // 无字体信息：'A'+'B' = 20 → [490, 510] 跨移除带
    assert!(
        rewrite_page(
            &doc,
            b"BT /F9 10 Tf 1 0 0 1 490 500 Tm (AB) Tj ET",
            Some(res),
            500.0,
            100.0
        )
        .is_err()
    );
}

#[test]
fn path_boundary_and_cross_band() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    // 左缘恰在 band_left+cut → 保守判跨带
    assert!(rewrite_page(&doc, b"600 0 10 10 re f", Some(res), 500.0, 100.0).is_err());
    // 横跨移除带
    assert!(rewrite_page(&doc, b"500 0 100 10 re f", Some(res), 500.0, 100.0).is_err());
    // 右侧可见区内 1pt
    let out = rewrite_page(&doc, b"601 0 10 10 re f", Some(res), 500.0, 100.0)
        .expect("右 1pt")
        .content;
    assert_ops(
        &out,
        &[eo("re", vec![501.0, 0.0, 10.0, 10.0]), eo("f", vec![])],
        "右 1pt",
    );
    // 左侧区内 1pt
    let out = rewrite_page(&doc, b"489 0 10 10 re f", Some(res), 500.0, 100.0)
        .expect("左 1pt")
        .content;
    assert_ops(
        &out,
        &[eo("re", vec![489.0, 0.0, 10.0, 10.0]), eo("f", vec![])],
        "左 1pt",
    );
}

#[test]
fn subpaths_classified_independently() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"100 0 10 10 re 610 0 10 10 re f",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("re", vec![100.0, 0.0, 10.0, 10.0]),
            eo("re", vec![510.0, 0.0, 10.0, 10.0]),
            eo("f", vec![]),
        ],
        "混合子路径",
    );
    // 任一子路径跨带 → 整页回退
    assert!(
        rewrite_page(
            &doc,
            b"100 0 10 10 re 550 0 10 10 re f",
            Some(res),
            500.0,
            100.0
        )
        .is_err()
    );
}

#[test]
fn path_in_cm_shifted_in_op_space() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"q 1 0 0 1 620 0 cm 0 0 10 10 re f Q",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    // 设备空间 (620,630) 在右；shift 反解到操作空间：0 - 100 = -100
    assert_ops(
        &out,
        &[
            eo("q", vec![]),
            eo("cm", vec![1.0, 0.0, 0.0, 1.0, 620.0, 0.0]),
            eo("re", vec![-100.0, 0.0, 10.0, 10.0]),
            eo("f", vec![]),
            eo("Q", vec![]),
        ],
        "cm 包裹路径",
    );
    // 曲线 c：三对坐标（两控制点 + 端点）各 -100，钉住索引表 (0,1),(2,3),(4,5)
    let out = rewrite_page(
        &doc,
        b"610 0 m 630 20 650 0 640 30 c 620 20 610 10 610 0 c f",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("m", vec![510.0, 0.0]),
            eo("c", vec![530.0, 20.0, 550.0, 0.0, 540.0, 30.0]),
            eo("c", vec![520.0, 20.0, 510.0, 10.0, 510.0, 0.0]),
            eo("f", vec![]),
        ],
        "c 曲线移位",
    );
    // 剪切 cm（b=1）：shift_vec = (-cut·d/det, cut·b/det) = (-100, 100)，
    // 钉住 y 分量（此前所有路径用例 ctm.b=0，y 分量恒 0 无法行使）
    let out = rewrite_page(
        &doc,
        b"q 1 1 0 1 0 0 cm 610 0 10 10 re f Q",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("q", vec![]),
            eo("cm", vec![1.0, 1.0, 0.0, 1.0, 0.0, 0.0]),
            eo("re", vec![510.0, 100.0, 10.0, 10.0]),
            eo("f", vec![]),
            eo("Q", vec![]),
        ],
        "剪切 cm 路径",
    );
}

#[test]
fn form_do_classification() {
    let mut doc = Document::new();
    let fl = form_xobject(&mut doc, b"72 0 300 10 re f", None, None, None); // 墨迹 [72,372]
    let fr = form_xobject(
        &mut doc,
        b"72 0 300 10 re f",
        Some([1.0, 0.0, 0.0, 1.0, 504.0, 0.0]),
        None,
        None,
    ); // 墨迹 [576,876]
    let res = page_resources(&[], &[(b"FL", fl), (b"FR", fr)]);
    let res_id = doc.add_object(Object::Dictionary(res));
    let res = res_of(&doc, res_id);
    // band [424, 524)：FL 右缘 372 < 424 原样；FR 左缘 576 > 524 → q/cm 包裹左移
    let out = rewrite_page(&doc, b"/FL Do /FR Do", Some(res), 424.0, 100.0)
        .expect("可重写")
        .content;
    assert_ops(
        &out,
        &[
            ("Do", vec![], vec![], vec![b"FL".to_vec()]),
            eo("q", vec![]),
            eo("cm", vec![1.0, 0.0, 0.0, 1.0, -100.0, 0.0]),
            ("Do", vec![], vec![], vec![b"FR".to_vec()]),
            eo("Q", vec![]),
        ],
        "Form 分类",
    );
}

#[test]
fn form_cross_band_falls_back() {
    let mut doc = Document::new();
    let f = form_xobject(&mut doc, b"450 0 100 10 re f", None, None, None);
    let res = page_resources(&[], &[(b"FL", f)]);
    let res_id = doc.add_object(Object::Dictionary(res));
    let res = res_of(&doc, res_id);
    // 墨迹 [450,550] 跨 band [424,524)
    assert!(rewrite_page(&doc, b"/FL Do", Some(res), 424.0, 100.0).is_err());
}

#[test]
fn form_without_ink_passes_through() {
    let mut doc = Document::new();
    let f = form_xobject(&mut doc, b"q Q", None, None, None);
    let res = page_resources(&[], &[(b"FE", f)]);
    let res_id = doc.add_object(Object::Dictionary(res));
    let res = res_of(&doc, res_id);
    let out = rewrite_page(&doc, b"/FE Do", Some(res), 424.0, 100.0)
        .expect("可重写")
        .content;
    assert_ops(
        &out,
        &[("Do", vec![], vec![], vec![b"FE".to_vec()])],
        "空墨迹 Form",
    );
}

// ===================== Form 跨带下探就地重写 =====================

#[test]
fn form_cross_band_descent_shifts_inner_in_place() {
    let mut doc = Document::new();
    let mut widths = vec![0.0f32; 35];
    widths[33] = 500.0; // 'A'
    let f = type1_font(&mut doc, 32, &widths);
    // 内层 FI：左栏文本 [72,77] + 右侧路径 [700,710]，联合墨迹跨带 [500,600)
    let res_fi = page_resources(&[(b"F1", f)], &[]);
    let fi_id = form_xobject(
        &mut doc,
        b"BT /F1 10 Tf 72 500 Td (A) Tj ET 700 0 10 10 re f",
        None,
        None,
        Some(&res_fi),
    );
    // 外层 FO：纯包装（q /FI Do Q），自身无墨迹变化 → 不登记就地重写
    let res_fo = page_resources(&[], &[(b"FI", fi_id)]);
    let fo_id = form_xobject(&mut doc, b"q /FI Do Q", None, None, Some(&res_fo));
    let res_page = page_resources(&[], &[(b"FO", fo_id)]);
    let res_id = doc.add_object(Object::Dictionary(res_page));
    attach_single_page(&mut doc, res_id);
    let res = res_of(&doc, res_id);

    let outcome = rewrite_page(&doc, b"/FO Do", Some(res), 500.0, 100.0).expect("可重写");
    // 页面级 Do 原样通过
    assert_ops(
        &outcome.content,
        &[("Do", vec![], vec![], vec![b"FO".to_vec()])],
        "页面级 Do",
    );
    // 仅内层 FI 登记就地重写（包装层 FO 流保持原字节）
    assert_eq!(
        outcome.form_updates.len(),
        1,
        "form_updates: {:?}",
        outcome.form_updates
    );
    let (updated_id, bytes) = &outcome.form_updates[0];
    assert_eq!(*updated_id, fi_id);
    // 右侧路径在 Form 流内左移 cut：700→600；左侧文本原样保留
    let s = String::from_utf8_lossy(bytes);
    assert!(s.contains("600 0 10 10 re"), "右移字节: {s}");
    assert!(!s.contains("700 0 10 10 re"), "原坐标残留: {s}");
    assert!(s.contains("(A) Tj"), "左栏文本丢失: {s}");
}

#[test]
fn shared_form_descent_guard() {
    let mut doc = Document::new();
    // FI 被两个外层 Form 引用（全文档引用计数 2）：就地重写会波及其他页面 → 回退
    let fi_id = form_xobject(
        &mut doc,
        b"72 0 10 10 re f 700 0 10 10 re f",
        None,
        None,
        None,
    );
    let res_fi = page_resources(&[], &[(b"FI", fi_id)]);
    let fa = form_xobject(&mut doc, b"q /FI Do Q", None, None, Some(&res_fi));
    let fb = form_xobject(&mut doc, b"q /FI Do Q", None, None, Some(&res_fi));
    let res_page = page_resources(&[], &[(b"FA", fa), (b"FB", fb)]);
    let res_id = doc.add_object(Object::Dictionary(res_page));
    attach_single_page(&mut doc, res_id);
    let res = res_of(&doc, res_id);
    let err = rewrite_page(&doc, b"/FA Do", Some(res), 500.0, 100.0).expect_err("应回退");
    assert!(err.contains("引用"), "回退原因应提及共享引用: {err}");
}

#[test]
fn descent_failure_bubbles_inner_reason() {
    let mut doc = Document::new();
    // FI 墨迹 [450,550] 跨带 → 下探；Form 内子路径同样跨带 → 首个失败点冒泡
    let fi_id = form_xobject(&mut doc, b"450 0 100 10 re f", None, None, None);
    let res = page_resources(&[], &[(b"FI", fi_id)]);
    let res_id = doc.add_object(Object::Dictionary(res));
    attach_single_page(&mut doc, res_id);
    let res = res_of(&doc, res_id);
    let err = rewrite_page(&doc, b"/FI Do", Some(res), 500.0, 100.0).expect_err("应回退");
    assert!(
        err.contains("子路径横跨移除带"),
        "应冒泡 Form 内部原因: {err}"
    );
}

#[test]
fn form_cycle_descent_guard() {
    let mut doc = Document::new();
    // FA 内容引用自身：Walk 的 seen_forms 防环可量测，下探守卫拒绝循环重写
    let fa_id = form_xobject(
        &mut doc,
        b"72 0 10 10 re f 700 0 10 10 re f q /FA Do Q",
        None,
        None,
        None,
    );
    // 自引用 Resources（创建后补设）：否则 Do FA 查不到资源、走「未知 XObject」直通
    let res_fa = page_resources(&[], &[(b"FA", fa_id)]);
    if let Ok(Object::Stream(st)) = doc.get_object_mut(fa_id) {
        st.dict.set("Resources", Object::Dictionary(res_fa));
    }
    let res = page_resources(&[], &[(b"FA", fa_id)]);
    let res_id = doc.add_object(Object::Dictionary(res));
    attach_single_page(&mut doc, res_id);
    let res = res_of(&doc, res_id);
    let err = rewrite_page(&doc, b"/FA Do", Some(res), 500.0, 100.0).expect_err("应回退");
    assert!(err.contains("循环引用"), "回退原因应提及循环: {err}");
}

// ===================== 审查修复：守卫/资源回退/操作数 =====================

#[test]
fn shared_resources_cross_page_descent_guard() {
    let mut doc = Document::new();
    // F1 墨迹跨带 [72,82]∪[700,710]，仅被一个「两页共享」的 Resources 字典引用：
    // 引用计数 = 1 通过旧守卫，但就地重写会同时污染另一页的渲染
    // → 必须按跨页可达性回退
    let f_id = form_xobject(
        &mut doc,
        b"72 0 10 10 re f 700 0 10 10 re f",
        None,
        None,
        None,
    );
    let res = page_resources(&[], &[(b"F1", f_id)]);
    let res_id = doc.add_object(Object::Dictionary(res));
    // 两页共享同一 Resources 对象（引用计数挡不住的共享形态）
    let mut kids = Vec::new();
    for _ in 0..2 {
        let pid = doc.add_object(Object::Dictionary(dictionary! {
            "Type" => "Page",
            "MediaBox" => vec![
                Object::Integer(0),
                Object::Integer(0),
                Object::Integer(1008),
                Object::Integer(661),
            ],
            "Resources" => Object::Reference(res_id),
        }));
        kids.push(Object::Reference(pid));
    }
    let pages_id = doc.add_object(Object::Dictionary(dictionary! {
        "Type" => "Pages",
        "Kids" => kids,
        "Count" => 2,
    }));
    let catalog_id = doc.add_object(Object::Dictionary(dictionary! {
        "Type" => "Catalog",
        "Pages" => Object::Reference(pages_id),
    }));
    doc.trailer.set("Root", Object::Reference(catalog_id));

    let res = res_of(&doc, res_id);
    let err = rewrite_page(&doc, b"/F1 Do", Some(res), 500.0, 100.0).expect_err("应回退");
    assert!(err.contains("2 个页面"), "回退原因应提及跨页可达: {err}");
}

#[test]
fn descent_child_rewriter_inherits_caller_resources() {
    let mut doc = Document::new();
    // F2：右栏路径 [660,670]
    let f2_id = form_xobject(&mut doc, b"660 0 10 10 re f", None, None, None);
    // F1：无自身 /Resources——直接左栏路径 [72,82] + 嵌套 Do /F2。按 PDF 规范，
    // F1 内嵌套 Do 用调用方（页面）Resources 解析。不回退时：量测漏掉 F2 墨迹
    // （F1 被误判「全左」、不下探），下探后子重写器也解析不到 /F2（右栏墨迹
    // 留在移除带内）——两种形态都静默产出坏页
    let f1_id = form_xobject(&mut doc, b"72 0 10 10 re f q /F2 Do Q", None, None, None);
    let res = page_resources(&[], &[(b"F1", f1_id), (b"F2", f2_id)]);
    let res_id = doc.add_object(Object::Dictionary(res));
    attach_single_page(&mut doc, res_id);
    let res = res_of(&doc, res_id);

    // band [500,600)：F1 联合墨迹 [72,82]∪[660,670] 跨带 → 下探；F1 流内
    // /F2 经调用方 Resources 解析、量测全右 → 包 cm 左移（F2 本体不重写）
    let outcome = rewrite_page(&doc, b"/F1 Do", Some(res), 500.0, 100.0).expect("可重写");
    assert_ops(
        &outcome.content,
        &[("Do", vec![], vec![], vec![b"F1".to_vec()])],
        "页面级 Do 原样通过",
    );
    assert_eq!(
        outcome.form_updates.len(),
        1,
        "应仅登记 F1 就地重写（嵌套 F2 为包裹移位）"
    );
    let (updated_id, bytes) = &outcome.form_updates[0];
    assert_eq!(*updated_id, f1_id);
    let s = String::from_utf8_lossy(bytes);
    assert!(s.contains("72 0 10 10 re"), "左栏路径应原样保留: {s}");
    assert!(
        s.contains("1 0 0 1 -100 0 cm"),
        "嵌套 /F2 Do 应包 cm 左移 cut: {s}"
    );
    assert!(
        s.contains("/F2 Do") || s.contains("Do"),
        "嵌套 Do 应保留: {s}"
    );
}

#[test]
fn bmc_with_dict_operand_falls_back() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    // BMC 带字典操作数：词法器整体吞弃字典、无法重发——裸 BMC 输出为非法 PDF
    // （gs 报缺操作数、Acrobat 可能拒渲），须与 BDC/DP/sh 同回退而非放行
    let err = rewrite_page(
        &doc,
        b"100 0 10 10 re f BMC << /MCID 0 >> EMC",
        Some(res),
        500.0,
        100.0,
    )
    .expect_err("应回退");
    assert!(
        err.contains("未知操作") && err.contains("BMC"),
        "回退原因应指明 BMC: {err}"
    );
    // 文本块内的 BMC 同样回退（块内放行清单亦不含 BMC）
    let err = rewrite_page(
        &doc,
        b"BT /F1 10 Tf (AB) Tj BMC << /MCID 0 >> EMC ET",
        Some(res),
        500.0,
        100.0,
    )
    .expect_err("应回退");
    assert!(err.contains("BMC"), "回退原因应指明 BMC: {err}");
}

#[test]
fn double_quote_malformed_operands_record_reason() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    // `"` 缺字符串操作数（仅 aw ac）：回退原因应具体，不得退化为「未知原因」
    let err = rewrite_page(&doc, b"BT 10 20 \" ET", Some(res), 500.0, 100.0).expect_err("应回退");
    assert!(err.contains("畸形"), "回退原因应指明畸形操作数: {err}");
}

#[test]
fn image_do_classification() {
    let mut doc = Document::new();
    let il = image_xobject(&mut doc, [100.0, 0.0, 0.0, 50.0, 100.0, 10.0]); // [100,200]
    let ir = image_xobject(&mut doc, [100.0, 0.0, 0.0, 50.0, 620.0, 10.0]); // [620,720]
    let res = page_resources(&[], &[(b"IL", il), (b"IR", ir)]);
    let res_id = doc.add_object(Object::Dictionary(res));
    let res = res_of(&doc, res_id);
    let out = rewrite_page(&doc, b"/IL Do /IR Do", Some(res), 424.0, 100.0)
        .expect("可重写")
        .content;
    assert_ops(
        &out,
        &[
            ("Do", vec![], vec![], vec![b"IL".to_vec()]),
            eo("q", vec![]),
            eo("cm", vec![1.0, 0.0, 0.0, 1.0, -100.0, 0.0]),
            ("Do", vec![], vec![], vec![b"IR".to_vec()]),
            eo("Q", vec![]),
        ],
        "Image 分类",
    );
}

#[test]
fn cm_positioned_right_text_block_synthesizes_tm() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"q 1 0 0 1 650 0 cm BT /F1 10 Tf (AB) Tj ET Q",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    // 块内无 Tm/Td：合成 Tm 携带移位（e = 0 + (-cut) = -100，cm 坐标系）
    assert_ops(
        &out,
        &[
            eo("q", vec![]),
            eo("cm", vec![1.0, 0.0, 0.0, 1.0, 650.0, 0.0]),
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("Tm", vec![1.0, 0.0, 0.0, 1.0, -100.0, 0.0]),
            ("Tj", vec![], vec![b"AB".to_vec()], vec![]),
            eo("ET", vec![]),
            eo("Q", vec![]),
        ],
        "cm 右侧文本块",
    );
}

#[test]
fn cm_positioned_left_text_block_no_synthetic_tm() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"q 1 0 0 1 100 0 cm BT /F1 10 Tf (AB) Tj ET Q",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("q", vec![]),
            eo("cm", vec![1.0, 0.0, 0.0, 1.0, 100.0, 0.0]),
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            ("Tj", vec![], vec![b"AB".to_vec()], vec![]),
            eo("ET", vec![]),
            eo("Q", vec![]),
        ],
        "cm 左侧文本块",
    );
}

#[test]
fn t_star_decomposed_to_td() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"q 1 0 0 1 650 0 cm BT /F1 10 Tf 14 TL (A) Tj T* (B) Tj ET Q",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("q", vec![]),
            eo("cm", vec![1.0, 0.0, 0.0, 1.0, 650.0, 0.0]),
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("TL", vec![14.0]),
            eo("Tm", vec![1.0, 0.0, 0.0, 1.0, -100.0, 0.0]),
            ("Tj", vec![], vec![b"A".to_vec()], vec![]),
            eo("Td", vec![0.0, -14.0]),
            ("Tj", vec![], vec![b"B".to_vec()], vec![]),
            eo("ET", vec![]),
            eo("Q", vec![]),
        ],
        "T* 分解",
    );
}

#[test]
fn single_quote_decomposed_to_td_and_tj() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"q 1 0 0 1 650 0 cm BT /F1 10 Tf (A) Tj (B) ' ET Q",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("q", vec![]),
            eo("cm", vec![1.0, 0.0, 0.0, 1.0, 650.0, 0.0]),
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("Tm", vec![1.0, 0.0, 0.0, 1.0, -100.0, 0.0]),
            ("Tj", vec![], vec![b"A".to_vec()], vec![]),
            eo("Td", vec![0.0, 0.0]),
            ("Tj", vec![], vec![b"B".to_vec()], vec![]),
            eo("ET", vec![]),
            eo("Q", vec![]),
        ],
        "' 分解",
    );
}

#[test]
fn double_quote_reemits_tw_tc_and_first_line_carries_shift() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"q 1 0 0 1 650 0 cm BT /F1 10 Tf 2 3 (AB) \" ET Q",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    // 块首行移无前序 Tm：δ = -cut - 0 → Td(-100, 0) 承载移位
    assert_ops(
        &out,
        &[
            eo("q", vec![]),
            eo("cm", vec![1.0, 0.0, 0.0, 1.0, 650.0, 0.0]),
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("Tw", vec![2.0]),
            eo("Tc", vec![3.0]),
            eo("Td", vec![-100.0, 0.0]),
            ("Tj", vec![], vec![b"AB".to_vec()], vec![]),
            eo("ET", vec![]),
            eo("Q", vec![]),
        ],
        "\" 分解",
    );
}

#[test]
fn appearance_ops_in_block_preserved() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"BT /F1 10 Tf 0.5 0.5 1 rg 100 500 Td (A) Tj ET",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("rg", vec![0.5, 0.5, 1.0]),
            eo("Td", vec![100.0, 500.0]),
            ("Tj", vec![], vec![b"A".to_vec()], vec![]),
            eo("ET", vec![]),
        ],
        "块内状态操作",
    );
}

#[test]
fn appearance_ops_outside_block_pass_through() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    // 文本块外的 6 类颜色操作不产生墨迹，原样通过且不触发回退，不影响后续路径分类
    let out = rewrite_page(
        &doc,
        b"0 0 1 rg 0.5 G 0 1 0 0 k 1 0 0 0 RG 0.3 g 610 0 10 10 re f",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("rg", vec![0.0, 0.0, 1.0]),
            eo("G", vec![0.5]),
            eo("k", vec![0.0, 1.0, 0.0, 0.0]),
            eo("RG", vec![1.0, 0.0, 0.0, 0.0]),
            eo("g", vec![0.3]),
            eo("re", vec![510.0, 0.0, 10.0, 10.0]),
            eo("f", vec![]),
        ],
        "块外颜色操作",
    );
}

#[test]
fn integer_operands_stay_integer_form() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    // PDF 规范要求 J/j（线帽/线连接）操作数为整数，gs 对 `1.0 J` 报
    // 「found real number when expecting int」并自行修复；重写后整数值必须
    // 以整数形式（Object::Integer）写出（val_to_obj/num_to_obj 规范化）
    let out = rewrite_page(
        &doc,
        b"1 J 0 j 0.25 w 610 0 10 10 re f",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    // J/j 直通：整数操作数
    assert_eq!(out.operations[0].operator, "J");
    assert_eq!(out.operations[0].operands, vec![Object::Integer(1)]);
    assert_eq!(out.operations[1].operator, "j");
    assert_eq!(out.operations[1].operands, vec![Object::Integer(0)]);
    // w 的非整数操作数保持 Real
    assert_eq!(out.operations[2].operator, "w");
    assert_eq!(out.operations[2].operands, vec![Object::Real(0.25)]);
    // 右侧 re 左移 100：移位结果整数值仍为 Integer（y 分量零移位不动）
    assert_eq!(out.operations[3].operator, "re");
    assert_eq!(
        out.operations[3].operands,
        vec![
            Object::Integer(510),
            Object::Integer(0),
            Object::Integer(10),
            Object::Integer(10)
        ]
    );

    // 右侧 Form 包裹的合成 cm 矩阵（1 0 0 1 -cut 0）同为整数形式
    let mut doc2 = Document::new();
    let fr = form_xobject(
        &mut doc2,
        b"72 0 300 10 re f",
        Some([1.0, 0.0, 0.0, 1.0, 504.0, 0.0]),
        None,
        None,
    );
    let res2 = page_resources(&[], &[(b"FR", fr)]);
    let res2_id = doc2.add_object(Object::Dictionary(res2));
    let res2 = res_of(&doc2, res2_id);
    let out2 = rewrite_page(&doc2, b"/FR Do", Some(res2), 424.0, 100.0)
        .expect("可重写")
        .content;
    assert_eq!(out2.operations[1].operator, "cm");
    assert_eq!(
        out2.operations[1].operands,
        vec![
            Object::Integer(1),
            Object::Integer(0),
            Object::Integer(0),
            Object::Integer(1),
            Object::Integer(-100),
            Object::Integer(0)
        ]
    );
}

#[test]
fn unsupported_syntax_falls_back() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    // 未知操作
    assert!(rewrite_page(&doc, b"foo 1", Some(res), 500.0, 100.0).is_err());
    // 内联图像
    assert!(rewrite_page(&doc, b"BI /Length 2 ID\nxx EI", Some(res), 500.0, 100.0).is_err());
    // BT 未闭合
    assert!(
        rewrite_page(
            &doc,
            b"BT /F1 10 Tf 100 500 Td (A) Tj",
            Some(res),
            500.0,
            100.0
        )
        .is_err()
    );
    // 文本块内 q/Q
    assert!(
        rewrite_page(
            &doc,
            b"BT /F1 10 Tf 100 500 Td (A) Tj q Q ET",
            Some(res),
            500.0,
            100.0
        )
        .is_err()
    );
    // 文本块内路径操作
    assert!(
        rewrite_page(
            &doc,
            b"BT /F1 10 Tf 100 500 Td (A) Tj 0 0 1 1 re ET",
            Some(res),
            500.0,
            100.0
        )
        .is_err()
    );
    // 退化矩阵（det=0）下的右侧内容
    assert!(
        rewrite_page(
            &doc,
            b"q 0 0 0 0 610 0 cm 0 0 10 10 re f Q",
            Some(res),
            500.0,
            100.0
        )
        .is_err()
    );
}

#[test]
fn do_unknown_xobject_falls_back() {
    // 回归：未知 XObject 原样发射时右侧墨迹不平移、留在移除带内；
    // 无法分类的 Do 一律回退
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let err = rewrite_page(&doc, b"/FMiss Do", Some(res), 500.0, 100.0).expect_err("应回退");
    assert!(
        err.contains("未在 Resources 中找到"),
        "回退原因应指明未找到: {err}"
    );
}

#[test]
fn do_without_resources_falls_back() {
    let (doc, _) = doc_with_font();
    let err = rewrite_page(&doc, b"/F1 Do", None, 500.0, 100.0).expect_err("应回退");
    assert!(
        err.contains("无可用 Resources"),
        "回退原因应指明无 Resources: {err}"
    );
}

#[test]
fn do_unknown_subtype_falls_back() {
    let mut doc = Document::new();
    let id = doc.add_object(Object::Dictionary(dictionary! { "Type" => "XObject" }));
    let res = page_resources(&[], &[(b"FX", id)]);
    let res_id = doc.add_object(Object::Dictionary(res));
    let res = res_of(&doc, res_id);
    let err = rewrite_page(&doc, b"/FX Do", Some(res), 500.0, 100.0).expect_err("应回退");
    assert!(err.contains("子类型未知"), "回退原因应指明子类型: {err}");
}

#[test]
fn form_stream_decompress_failure_falls_back() {
    let mut doc = Document::new();
    let f = form_xobject(&mut doc, b"600 0 10 10 re f", None, None, None);
    // 声明 FlateDecode 但内容未压缩：解压失败，不可原样通过
    if let Ok(Object::Stream(st)) = doc.get_object_mut(f) {
        st.dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
    }
    let res = page_resources(&[], &[(b"FR", f)]);
    let res_id = doc.add_object(Object::Dictionary(res));
    let res = res_of(&doc, res_id);
    let err = rewrite_page(&doc, b"/FR Do", Some(res), 500.0, 100.0).expect_err("应回退");
    assert!(err.contains("解压失败"), "回退原因应指明解压失败: {err}");
}

#[test]
fn lexer_error_truncation_falls_back() {
    // 回归：next_item 对 EOF 与词法错误都返回 None，旧实现把处理前缀
    // 当作成功输出、静默丢弃剩余操作
    let (doc, _) = doc_with_font();
    // 未闭合字符串
    assert!(
        rewrite_page(&doc, b"0 0 10 10 re f (abc", None, 500.0, 100.0).is_err(),
        "未闭合字符串应回退"
    );
    // 畸形数值 1.2.3：parse_num 消费后 parse 失败
    let err = rewrite_page(&doc, b"0 0 10 10 re f 1.2.3 2 2 re f", None, 500.0, 100.0)
        .expect_err("应回退");
    assert!(err.contains("词法错误"), "回退原因应指明词法错误: {err}");
    // 孤立分隔符
    assert!(
        rewrite_page(&doc, b"{ 0 0 10 10 re f", None, 500.0, 100.0).is_err(),
        "孤立分隔符应回退而非崩溃"
    );
}

#[test]
fn v_y_right_both_points_shifted() {
    // v/y 各取 4 个操作数（两个点）：右侧子路径须两点都左移 cut
    let (doc, _) = doc_with_font();
    for op in ["v", "y"] {
        let content = format!("610 0 m 620 0 630 0 {op} f");
        let out = rewrite_page(&doc, content.as_bytes(), None, 500.0, 100.0)
            .unwrap_or_else(|e| panic!("{op} 可重写: {e}"))
            .content;
        assert_ops(
            &out,
            &[
                eo("m", vec![510.0, 0.0]),
                eo(op, vec![520.0, 0.0, 530.0, 0.0]),
                eo("f", vec![]),
            ],
            &format!("{op} 两点平移"),
        );
    }
}

#[test]
fn td_same_side_unchanged() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"BT /F1 10 Tf 1 0 0 1 650 500 Tm 10 0 Td (A) Tj ET",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    // 新位置 660（右）、前位置 650（右）→ delta=0，Td 操作数不变
    assert_ops(
        &out,
        &[
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("Tm", vec![1.0, 0.0, 0.0, 1.0, 550.0, 500.0]),
            eo("Td", vec![10.0, 0.0]),
            ("Tj", vec![], vec![b"A".to_vec()], vec![]),
            eo("ET", vec![]),
        ],
        "Td 同侧",
    );
    // LL 格：左→左（100→120）delta=0，Td 原样，闭合 2×2 侧转移矩阵
    let out = rewrite_page(
        &doc,
        b"BT /F1 10 Tf 1 0 0 1 100 500 Tm 20 0 Td (A) Tj ET",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("Tm", vec![1.0, 0.0, 0.0, 1.0, 100.0, 500.0]),
            eo("Td", vec![20.0, 0.0]),
            ("Tj", vec![], vec![b"A".to_vec()], vec![]),
            eo("ET", vec![]),
        ],
        "Td 左→左",
    );
}

#[test]
fn td_landing_in_band_falls_back() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    // 新位置 100+400=500 == band_left，不满足严格不等式 → None
    assert!(
        rewrite_page(
            &doc,
            b"BT /F1 10 Tf 1 0 0 1 100 500 Tm 400 0 Td (A) Tj ET",
            Some(res),
            500.0,
            100.0
        )
        .is_err()
    );
}

#[test]
fn text_left_edge_hi_strictly_below_band_left() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    // 'A'=5pt → [490,495]，hi < 500 → 左侧原样
    let out = rewrite_page(
        &doc,
        b"BT /F1 10 Tf 1 0 0 1 490 500 Tm (A) Tj ET",
        Some(res),
        500.0,
        100.0,
    )
    .expect("左临界通过")
    .content;
    assert_ops(
        &out,
        &[
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("Tm", vec![1.0, 0.0, 0.0, 1.0, 490.0, 500.0]),
            ("Tj", vec![], vec![b"A".to_vec()], vec![]),
            eo("ET", vec![]),
        ],
        "左临界",
    );
    // 无字体信息：'AB' = 2em = 20pt → [480,500]，hi == band_left → 严格不等式不满足 → None
    assert!(
        rewrite_page(
            &doc,
            b"BT /F9 10 Tf 1 0 0 1 480 500 Tm (AB) Tj ET",
            Some(res),
            500.0,
            100.0
        )
        .is_err()
    );
}

#[test]
fn h_close_adds_no_point() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"610 300 m 620 300 l 620 310 l h f",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("m", vec![510.0, 300.0]),
            eo("l", vec![520.0, 300.0]),
            eo("l", vec![520.0, 310.0]),
            eo("h", vec![]),
            eo("f", vec![]),
        ],
        "h 不增点",
    );
}

#[test]
fn wn_clipped_subpaths_classified_same() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"100 0 10 10 re W n 610 0 10 10 re W n",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("re", vec![100.0, 0.0, 10.0, 10.0]),
            eo("W", vec![]),
            eo("n", vec![]),
            eo("re", vec![510.0, 0.0, 10.0, 10.0]),
            eo("W", vec![]),
            eo("n", vec![]),
        ],
        "W/n 分类",
    );
}

#[test]
fn et_always_emitted_and_path_after_block_intact() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"BT /F1 10 Tf 1 0 0 1 650 500 Tm (A) Tj ET 610 300 m 620 300 l S",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("Tm", vec![1.0, 0.0, 0.0, 1.0, 550.0, 500.0]),
            ("Tj", vec![], vec![b"A".to_vec()], vec![]),
            eo("ET", vec![]),
            eo("m", vec![510.0, 300.0]),
            eo("l", vec![520.0, 300.0]),
            eo("S", vec![]),
        ],
        "ET 必发 + 块后路径",
    );
}

#[test]
fn text_ops_outside_block_pass_through() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"BT /F1 10 Tf 1 0 0 1 100 500 Tm (A) Tj ET (B) Tj 610 300 m 620 300 l S",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    assert_ops(
        &out,
        &[
            eo("BT", vec![]),
            ("Tf", vec![10.0], vec![], vec![b"F1".to_vec()]),
            eo("Tm", vec![1.0, 0.0, 0.0, 1.0, 100.0, 500.0]),
            ("Tj", vec![], vec![b"A".to_vec()], vec![]),
            eo("ET", vec![]),
            ("Tj", vec![], vec![b"B".to_vec()], vec![]),
            eo("m", vec![510.0, 300.0]),
            eo("l", vec![520.0, 300.0]),
            eo("S", vec![]),
        ],
        "块外原样",
    );
}

#[test]
fn sh_and_bdc_fall_back() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    // sh（着色填充，未知操作）
    assert!(rewrite_page(&doc, b"/P0 sh", Some(res), 500.0, 100.0).is_err());
    // BDC 带名称操作数（不在允许列表）
    assert!(rewrite_page(&doc, b"/MC BDC", Some(res), 500.0, 100.0).is_err());
}

#[test]
fn right_path_op_space_offset_under_ctm_scale() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"q 2 0 0 2 0 0 cm 310 150 10 10 re f Q",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    // 设备空间 (620,640) 在右；shift_vec = (-cut·d/det, cut·b/det) = (-100·2/4, 0) = (-50, 0)
    assert_ops(
        &out,
        &[
            eo("q", vec![]),
            eo("cm", vec![2.0, 0.0, 0.0, 2.0, 0.0, 0.0]),
            eo("re", vec![260.0, 150.0, 10.0, 10.0]),
            eo("f", vec![]),
            eo("Q", vec![]),
        ],
        "ctm 缩放",
    );
}

#[test]
fn ops_before_m_go_to_preamble_reemitted() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    let out = rewrite_page(
        &doc,
        b"610 300 l 610 300 m 620 300 l f",
        Some(res),
        500.0,
        100.0,
    )
    .expect("可重写")
    .content;
    // 首个 m 之前的 l（无活动子路径）进 preamble，终结操作前原样补发；m 后子路径分类移位
    assert_ops(
        &out,
        &[
            eo("l", vec![610.0, 300.0]),
            eo("m", vec![510.0, 300.0]),
            eo("l", vec![520.0, 300.0]),
            eo("f", vec![]),
        ],
        "preamble",
    );
}

#[test]
fn rewrite_output_matches_walk_measurement() {
    let mut doc = Document::new();
    let fl = form_xobject(&mut doc, b"72 0 300 10 re f", None, None, None);
    let fr = form_xobject(
        &mut doc,
        b"72 0 300 10 re f",
        Some([1.0, 0.0, 0.0, 1.0, 504.0, 0.0]),
        None,
        None,
    );
    let mut widths = vec![0.0f32; 35];
    widths[0] = 500.0;
    widths[33] = 500.0;
    widths[34] = 1000.0;
    let f = type1_font(&mut doc, 32, &widths);
    let res = page_resources(&[(b"F1", f)], &[(b"FL", fl), (b"FR", fr)]);
    let res_id = doc.add_object(Object::Dictionary(res));
    let res = res_of(&doc, res_id);
    let content = b"/FL Do /FR Do BT /F1 10 Tf 1 0 0 1 650 500 Tm (AB) Tj ET";

    // 第一遍：Walk 量测墨迹，detect_gap 定位空白带
    let mut w = Walk::new(&doc);
    w.walk(content, Some(res), 0);
    let (l, r) = detect_gap(&w.intervals, 0.0, 1008.0).expect("检测到空白带");
    let cut = 100.0;
    let band_left = (l + r) / 2.0 - cut / 2.0;

    let out = rewrite_page(&doc, content, Some(res), band_left, cut)
        .expect("可重写")
        .content;

    // 第二遍：输出内容的区间集合 == 左区间 ∪ (右区间 - cut)
    let bytes = out.encode().expect("编码");
    let mut w2 = Walk::new(&doc);
    w2.walk(&bytes, Some(res), 0);
    // 左 Form (72,372) 不动；右 Form (576,876) → (476,776)；文本 (650,665) → (550,565)
    let expected: Vec<(f32, f32)> = vec![(72.0, 372.0), (476.0, 776.0), (550.0, 565.0)];
    let mut got = w2.intervals;
    got.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    assert_eq!(got, expected);
}

#[test]
fn fallback_returns_reason() {
    let (doc, res_id) = doc_with_font();
    let res = res_of(&doc, res_id);
    // 未知操作：原因含操作名
    let e = rewrite_page(&doc, b"foo 1", Some(res), 500.0, 100.0).unwrap_err();
    assert!(e.contains("foo"), "原因应含操作名: {}", e);
    // 子路径跨带
    let e = rewrite_page(&doc, b"600 0 10 10 re f", Some(res), 500.0, 100.0).unwrap_err();
    assert!(e.contains("子路径横跨移除带"), "{}", e);
    // 内联图像
    let e = rewrite_page(&doc, b"BI /Length 2 ID\nxx EI", Some(res), 500.0, 100.0).unwrap_err();
    assert!(e.contains("内联图像"), "{}", e);
    // BT 未闭合
    let e = rewrite_page(
        &doc,
        b"BT /F1 10 Tf 100 500 Td (A) Tj",
        Some(res),
        500.0,
        100.0,
    )
    .unwrap_err();
    assert!(e.contains("BT 未闭合"), "{}", e);
    // 文本块内不支持的操作
    let e = rewrite_page(
        &doc,
        b"BT /F1 10 Tf 100 500 Td (A) Tj q Q ET",
        Some(res),
        500.0,
        100.0,
    )
    .unwrap_err();
    assert!(e.contains("文本块内不支持"), "{}", e);
}
