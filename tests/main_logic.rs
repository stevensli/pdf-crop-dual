//! 自 main.rs 迁入 lib 的纯逻辑函数与重写工具函数单元测试
#![allow(non_snake_case)]

mod common;

use common::{assert_ops, eo, page_tree};
use lopdf::content::Operation;
use lopdf::{Dictionary, Document, Object, StringFormat, dictionary};
use pdf_crop_dual::{
    PageOutcome, PageOutcomeKind, Val, add_to_real, build_crop_content, build_form_stream,
    build_summary, compute_cut, parse_gap_width, register_form_xobject, shift_path_op,
    update_page_boxes, val_to_obj,
};

// ===================== parse_gap_width / compute_cut 校验 =====================

#[test]
fn parse_gap_width正常与拒绝() {
    assert_eq!(parse_gap_width("80").unwrap(), 80.0);
    assert_eq!(parse_gap_width("12.5").unwrap(), 12.5);
    // 回归：NaN/inf/负值/零/非数字须拒绝（NaN 经 f32::min 会退化为
    // 最窄空白、inf 会静默收敛，负值只在 compute_cut 才报错）
    for bad in ["NaN", "inf", "-inf", "-5", "0", "abc", ""] {
        assert!(parse_gap_width(bad).is_err(), "输入 {bad:?} 应拒绝");
    }
}

#[test]
fn compute_cut拒绝非有限与非正宽度() {
    let gaps = vec![Some((400.0, 550.0))];
    assert!(compute_cut(&gaps, f32::NAN).is_err());
    assert!(compute_cut(&gaps, f32::INFINITY).is_err());
    assert!(compute_cut(&gaps, -10.0).is_err());
    assert!(compute_cut(&gaps, 0.0).is_err());
}

// ===================== compute_cut =====================

#[test]
fn compute_cut_spec小于最小空白() {
    let gaps = vec![Some((400.0, 550.0)), Some((441.3, 564.2))]; // 150, 122.9
    let (cut, min) = compute_cut(&gaps, 80.0).unwrap();
    assert_eq!(cut, 80.0);
    assert!((min - 122.9).abs() < 1e-3);
}

#[test]
fn compute_cut_spec大于最小空白时收敛() {
    let gaps = vec![Some((400.0, 550.0)), Some((441.3, 564.2))];
    let (cut, min) = compute_cut(&gaps, 200.0).unwrap();
    assert!((cut - 122.9).abs() < 1e-3);
    assert!((min - 122.9).abs() < 1e-3);
}

#[test]
fn compute_cut混入无空白页() {
    // gap=None 的页不参与收敛
    let gaps = vec![None, Some((400.0, 490.0))]; // 90
    let (cut, min) = compute_cut(&gaps, 100.0).unwrap();
    assert!((cut - 90.0).abs() < 1e-3);
    assert!((min - 90.0).abs() < 1e-3);
}

#[test]
fn compute_cut全为无空白页() {
    // 全部 gap=None：min = +inf，不收敛
    let gaps: Vec<Option<(f32, f32)>> = vec![None, None];
    let (cut, min) = compute_cut(&gaps, 100.0).unwrap();
    assert_eq!(cut, 100.0);
    assert!(min.is_infinite());
}

#[test]
fn compute_cut_spec过小报错() {
    let gaps: Vec<Option<(f32, f32)>> = vec![None, None];
    let e = compute_cut(&gaps, 0.5).unwrap_err();
    assert!(e.contains("空白宽度必须大于 1 pt"), "{e}");
    // 边界：cut == 1.0 仍须 Err（钉住 <= 而非 <）
    assert!(compute_cut(&gaps, 1.0).is_err());
}

#[test]
fn compute_cut最小空白过窄报错() {
    // 检测到空白 (100, 100.5) → min=0.5 → cut=min(spec,0.5) <= 1 → Err
    let gaps = vec![Some((100.0, 100.5))];
    let e = compute_cut(&gaps, 5.0).unwrap_err();
    assert!(e.contains("空白宽度必须大于 1 pt"), "{e}");
}

// ===================== build_summary =====================

fn outcome(page: u32, kind: PageOutcomeKind, detail: &str) -> PageOutcome {
    PageOutcome {
        page_num: page,
        kind,
        detail: if detail.is_empty() {
            None
        } else {
            Some(detail.to_string())
        },
    }
}

#[test]
fn build_summary全成功无收敛() {
    let outcomes = vec![
        outcome(1, PageOutcomeKind::Rewritten, ""),
        outcome(2, PageOutcomeKind::Rewritten, ""),
    ];
    let s = build_summary(80.0, 80.0, 2, &outcomes);
    assert!(
        s.contains("总页数: 2 | 重写成功: 2 | 回退传统方案: 0 | 跳过: 0"),
        "{}",
        s
    );
    assert!(
        s.contains("实际裁剪宽度: 80.0 pt（指定值全部应用）"),
        "{}",
        s
    );
    // 无回退/跳过时不列明细小节
    assert!(!s.contains("以下页面回退传统方案"), "{}", s);
    assert!(!s.contains("以下页面被跳过"), "{}", s);
}

#[test]
fn build_summary收敛提示() {
    let outcomes = vec![outcome(1, PageOutcomeKind::Rewritten, "")];
    let s = build_summary(300.0, 116.3, 1, &outcomes);
    assert!(
        s.contains("实际裁剪宽度: 116.3 pt（指定 300.0 pt，因超过实际最窄空白而收敛）"),
        "{}",
        s
    );
}

#[test]
fn build_summary列出回退与跳过及原因() {
    let outcomes = vec![
        outcome(1, PageOutcomeKind::Rewritten, ""),
        outcome(
            12,
            PageOutcomeKind::Fallback,
            "XObject「Fm0」墨迹横跨移除带",
        ),
        outcome(
            30,
            PageOutcomeKind::Fallback,
            "未检测到中间空白，按页面对称处理",
        ),
        outcome(
            99,
            PageOutcomeKind::Skipped,
            "页面宽度 (100.0) 小于等于移除宽度 (116.3)",
        ),
    ];
    let s = build_summary(116.3, 116.3, 100, &outcomes);
    assert!(
        s.contains("总页数: 100 | 重写成功: 1 | 回退传统方案: 2 | 跳过: 1"),
        "{}",
        s
    );
    assert!(
        s.contains("以下页面回退传统方案（内容存在两份，文本层 ×2，编辑工具中段落可能被拆块）:"),
        "{}",
        s
    );
    assert!(
        s.contains("- 第 12 页: XObject「Fm0」墨迹横跨移除带"),
        "{}",
        s
    );
    assert!(
        s.contains("- 第 30 页: 未检测到中间空白，按页面对称处理"),
        "{}",
        s
    );
    assert!(s.contains("以下页面被跳过:"), "{}", s);
    assert!(
        s.contains("- 第 99 页: 页面宽度 (100.0) 小于等于移除宽度 (116.3)"),
        "{}",
        s
    );
    // 回退明细按页码顺序出现
    let i12 = s.find("第 12 页").unwrap();
    let i30 = s.find("第 30 页").unwrap();
    assert!(i12 < i30);
}

// ===================== build_form_stream =====================

#[test]
fn build_form_stream字典与流内容() {
    let res = Object::Dictionary(dictionary! { "Font" => dictionary! {} });
    let s = build_form_stream(0.0, 10.0, 1008.0, 661.5, &res, b"BT ET".to_vec());
    assert_eq!(
        s.dict.get(b"Type").unwrap(),
        &Object::Name(b"XObject".to_vec())
    );
    assert_eq!(
        s.dict.get(b"Subtype").unwrap(),
        &Object::Name(b"Form".to_vec())
    );
    assert_eq!(s.dict.get(b"FormType").unwrap(), &Object::Integer(1));
    let bbox = s.dict.get(b"BBox").unwrap().as_array().unwrap();
    // 整数值经 num_to_obj 写为 Integer，读取须用兼容两者的 as_float
    let xs: Vec<f32> = bbox.iter().filter_map(|o| o.as_float().ok()).collect();
    assert_eq!(xs, vec![0.0, 10.0, 1008.0, 661.5]);
    let r = s.dict.get(b"Resources").unwrap().as_dict().unwrap();
    assert!(r.has(b"Font"));
    assert_eq!(&s.content, &b"BT ET"[..]);
}

// ===================== build_crop_content =====================

#[test]
fn build_crop_content操作序列与顺序不变量() {
    let c = build_crop_content(0.0, 0.0, 1008.0, 661.5, 452.8, 100.0, b"FormX1");
    assert_ops(
        &c,
        &[
            eo("q", vec![]),
            eo("re", vec![0.0, 0.0, 452.8, 661.5]),
            eo("W", vec![]),
            eo("n", vec![]),
            ("Do", vec![], vec![], vec![b"FormX1".to_vec()]),
            eo("Q", vec![]),
            eo("q", vec![]),
            // 右裁剪区从 band_left 起，宽 x2-cut-band_left = 1008-100-452.8
            eo("re", vec![452.8, 0.0, 455.2, 661.5]),
            eo("W", vec![]),
            eo("n", vec![]),
            eo("cm", vec![1.0, 0.0, 0.0, 1.0, -100.0, 0.0]),
            ("Do", vec![], vec![], vec![b"FormX1".to_vec()]),
            eo("Q", vec![]),
        ],
        "传统方案内容流",
    );
    // 顺序不变量：右半裁剪（W）必须在 cm 之前定义（历史 bug 回归）
    let ops: Vec<&str> = c.operations.iter().map(|o| o.operator.as_str()).collect();
    let w_idx = ops.iter().rposition(|o| *o == "W").unwrap();
    let cm_idx = ops.iter().position(|o| *o == "cm").unwrap();
    assert!(w_idx < cm_idx, "clip 必须在 cm 之前定义");
}

// ===================== register_form_xobject =====================

#[test]
fn register_form_xobject引用情形合并() {
    let mut doc = Document::new();
    let existing_xo_id = doc.add_object(Object::Dictionary(dictionary! { "Type" => "XObject" }));
    let mut xo = dictionary! {};
    xo.set("Im1", Object::Reference(existing_xo_id));
    let res_id = doc.add_object(Object::Dictionary(dictionary! { "XObject" => xo }));
    let form_id = doc.add_object(Object::Dictionary(dictionary! { "Type" => "XObject" }));
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page", "Resources" => Object::Reference(res_id) },
        Dictionary::new(),
    );
    let page_dict = doc.get_object(page_id).unwrap().as_dict().unwrap().clone();
    register_form_xobject(&mut doc, &page_dict, page_id, b"FormX1", form_id);
    // 页面 Resources 仍指向原对象
    let page = doc.get_object(page_id).unwrap().as_dict().unwrap();
    assert_eq!(page.get(b"Resources").unwrap(), &Object::Reference(res_id));
    // 原条目不丢、新条目并入
    let res = doc.get_object(res_id).unwrap().as_dict().unwrap();
    let xo = res.get(b"XObject").unwrap().as_dict().unwrap();
    assert_eq!(xo.get(b"Im1").unwrap(), &Object::Reference(existing_xo_id));
    assert_eq!(xo.get(b"FormX1").unwrap(), &Object::Reference(form_id));
}

#[test]
fn register_form_xobject内联字典提取() {
    let mut doc = Document::new();
    let form_id = doc.add_object(Object::Dictionary(dictionary! { "Type" => "XObject" }));
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page", "Resources" => dictionary! { "Font" => dictionary! {} } },
        Dictionary::new(),
    );
    let page_dict = doc.get_object(page_id).unwrap().as_dict().unwrap().clone();
    register_form_xobject(&mut doc, &page_dict, page_id, b"FormX1", form_id);
    // 页面 Resources 变为独立对象引用
    let page = doc.get_object(page_id).unwrap().as_dict().unwrap();
    let res_id = match page.get(b"Resources").unwrap() {
        Object::Reference(id) => *id,
        other => panic!("期望 Resources 为引用，实际: {other:?}"),
    };
    let res = doc.get_object(res_id).unwrap().as_dict().unwrap();
    assert!(res.has(b"Font"), "原内联字典内容应保留");
    let xo = res.get(b"XObject").unwrap().as_dict().unwrap();
    assert_eq!(xo.get(b"FormX1").unwrap(), &Object::Reference(form_id));
}

#[test]
fn register_form_xobject间接XObject保留既有条目() {
    // 回归：/XObject 为间接引用时旧实现以 Dictionary::new() 兜底，
    // 全部既有 XObject 条目丢失
    let mut doc = Document::new();
    let existing_xo_id = doc.add_object(Object::Dictionary(dictionary! { "Type" => "XObject" }));
    let mut xo = dictionary! {};
    xo.set("Im1", Object::Reference(existing_xo_id));
    let xo_id = doc.add_object(Object::Dictionary(xo));
    let res_id = doc.add_object(Object::Dictionary(dictionary! {
        "XObject" => Object::Reference(xo_id),
    }));
    let form_id = doc.add_object(Object::Dictionary(dictionary! { "Type" => "XObject" }));
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page", "Resources" => Object::Reference(res_id) },
        Dictionary::new(),
    );
    let page_dict = doc.get_object(page_id).unwrap().as_dict().unwrap().clone();
    register_form_xobject(&mut doc, &page_dict, page_id, b"FormX1", form_id);
    let res = doc.get_object(res_id).unwrap().as_dict().unwrap();
    let xo = res.get(b"XObject").unwrap().as_dict().unwrap();
    assert_eq!(xo.get(b"Im1").unwrap(), &Object::Reference(existing_xo_id));
    assert_eq!(xo.get(b"FormX1").unwrap(), &Object::Reference(form_id));
    // Resources 内 /XObject 归一为页本地字典（既有对象内容不受影响）
    assert!(
        doc.get_object(xo_id)
            .unwrap()
            .as_dict()
            .unwrap()
            .has(b"Im1")
    );
}

#[test]
fn register_form_xobject缺失时新建() {
    let mut doc = Document::new();
    let form_id = doc.add_object(Object::Dictionary(dictionary! { "Type" => "XObject" }));
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page" },
        Dictionary::new(),
    );
    let page_dict = doc.get_object(page_id).unwrap().as_dict().unwrap().clone();
    register_form_xobject(&mut doc, &page_dict, page_id, b"FormX1", form_id);
    let page = doc.get_object(page_id).unwrap().as_dict().unwrap();
    let res_id = match page.get(b"Resources").unwrap() {
        Object::Reference(id) => *id,
        other => panic!("期望 Resources 为引用，实际: {other:?}"),
    };
    let res = doc.get_object(res_id).unwrap().as_dict().unwrap();
    let xo = res.get(b"XObject").unwrap().as_dict().unwrap();
    assert_eq!(xo.get(b"FormX1").unwrap(), &Object::Reference(form_id));
}

// ===================== update_page_boxes =====================

#[test]
fn update_page_boxes替换并删除多余框() {
    let mut doc = Document::new();
    let content_id = doc.add_object(Object::Dictionary(Dictionary::new()));
    let mb: Vec<Object> = vec![0.0.into(), 0.0.into(), 1008.0.into(), 661.5.into()];
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! {
            "Type" => "Page",
            "MediaBox" => mb.clone(),
            "CropBox" => mb.clone(),
            "TrimBox" => mb.clone(),
            "BleedBox" => mb.clone(),
            "ArtBox" => mb,
        },
        Dictionary::new(),
    );
    update_page_boxes(
        &mut doc, page_id, content_id, 0.0, 0.0, 1008.0, 661.5, 100.0,
    );
    let page = doc.get_object(page_id).unwrap().as_dict().unwrap();
    assert_eq!(
        page.get(b"Contents").unwrap(),
        &Object::Reference(content_id)
    );
    let xs = |key: &[u8]| -> Vec<f32> {
        page.get(key)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o.as_float().ok())
            .collect()
    };
    assert_eq!(xs(b"MediaBox"), vec![0.0, 0.0, 908.0, 661.5]);
    assert_eq!(xs(b"CropBox"), vec![0.0, 0.0, 908.0, 661.5]);
    assert!(!page.has(b"TrimBox"));
    assert!(!page.has(b"BleedBox"));
    assert!(!page.has(b"ArtBox"));
}

#[test]
fn update_page_boxes继承CropBox收窄物化() {
    // 回归：CropBox 从 Parent 继承时旧实现不处理，MediaBox 收窄后
    // 继承框仍宽、阅读器按旧 CropBox 显示右部空白
    let mut doc = Document::new();
    let content_id = doc.add_object(Object::Dictionary(Dictionary::new()));
    let mb: Vec<Object> = vec![0.0.into(), 0.0.into(), 1008.0.into(), 661.5.into()];
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page", "MediaBox" => mb },
        dictionary! {
            "CropBox" => vec![
                Object::Integer(36), Object::Integer(36),
                Object::Integer(972), Object::Integer(625),
            ],
            "TrimBox" => vec![
                Object::Integer(0), Object::Integer(0),
                Object::Integer(1008), Object::Integer(661),
            ],
        },
    );
    update_page_boxes(
        &mut doc, page_id, content_id, 0.0, 0.0, 1008.0, 661.5, 100.0,
    );
    let page = doc.get_object(page_id).unwrap().as_dict().unwrap();
    let xs = |key: &[u8]| -> Vec<f32> {
        page.get(key)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o.as_float().ok())
            .collect()
    };
    // CropBox 物化为页本地：x_max 钳制到新右缘 908，其余三边保留
    assert_eq!(xs(b"CropBox"), vec![36.0, 36.0, 908.0, 625.0]);
    // 继承 TrimBox 超出新右缘：物化收窄副本
    assert_eq!(xs(b"TrimBox"), vec![0.0, 0.0, 908.0, 661.0]);
    assert_eq!(xs(b"MediaBox"), vec![0.0, 0.0, 908.0, 661.5]);
}

#[test]
fn update_page_boxes窄CropBox不撑宽() {
    // 回归：页本地窄 CropBox 旧实现被撑回整幅 MediaBox
    let mut doc = Document::new();
    let content_id = doc.add_object(Object::Dictionary(Dictionary::new()));
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! {
            "Type" => "Page",
            "MediaBox" => vec![0.0.into(), 0.0.into(), 1008.0.into(), 661.5.into()],
            "CropBox" => vec![36.0.into(), 36.0.into(), 500.0.into(), 625.0.into()],
        },
        Dictionary::new(),
    );
    update_page_boxes(
        &mut doc, page_id, content_id, 0.0, 0.0, 1008.0, 661.5, 100.0,
    );
    let page = doc.get_object(page_id).unwrap().as_dict().unwrap();
    let xs: Vec<f32> = page
        .get(b"CropBox")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o.as_float().ok())
        .collect();
    assert_eq!(xs, vec![36.0, 36.0, 500.0, 625.0]);
}

#[test]
fn update_page_boxes无CropBox不新增() {
    let mut doc = Document::new();
    let content_id = doc.add_object(Object::Dictionary(Dictionary::new()));
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page", "MediaBox" => vec![0.0.into(), 0.0.into(), 1008.0.into(), 661.5.into()] },
        Dictionary::new(),
    );
    update_page_boxes(
        &mut doc, page_id, content_id, 0.0, 0.0, 1008.0, 661.5, 100.0,
    );
    let page = doc.get_object(page_id).unwrap().as_dict().unwrap();
    assert!(!page.has(b"CropBox"));
    let xs: Vec<f32> = page
        .get(b"MediaBox")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o.as_float().ok())
        .collect();
    assert_eq!(xs, vec![0.0, 0.0, 908.0, 661.5]);
}

// ===================== 重写工具函数 =====================

#[test]
fn val_to_obj转换() {
    // 非整数 → Real（From<f32> 最短可回读十进制）
    assert_eq!(val_to_obj(&Val::Num(1.5)), Object::Real(1.5));
    // 整数值 → Integer（规范：J/j 操作数须为整数，gs 对 `1.0 J` 报警告）
    assert_eq!(val_to_obj(&Val::Num(2.0)), Object::Integer(2));
    assert_eq!(val_to_obj(&Val::Num(-3.0)), Object::Integer(-3));
    assert_eq!(val_to_obj(&Val::Num(0.0)), Object::Integer(0));
    assert_eq!(
        val_to_obj(&Val::Name(b"F1".to_vec())),
        Object::Name(b"F1".to_vec())
    );
    match val_to_obj(&Val::Str(b"AB".to_vec())) {
        Object::String(s, f) => {
            assert_eq!(s, b"AB");
            assert!(matches!(f, StringFormat::Literal));
        }
        other => panic!("期望 String，实际: {other:?}"),
    }
    match val_to_obj(&Val::Arr(vec![
        Val::Num(1.0),
        Val::Num(1.5),
        Val::Str(b"x".to_vec()),
    ])) {
        Object::Array(items) => {
            assert_eq!(items.len(), 3);
            assert_eq!(items[0], Object::Integer(1));
            assert_eq!(items[1], Object::Real(1.5));
            assert_eq!(
                items[2],
                Object::String(b"x".to_vec(), StringFormat::Literal)
            );
        }
        other => panic!("期望 Array，实际: {other:?}"),
    }
}

#[test]
fn add_to_real行为() {
    let mut op = Operation::new(
        "Tm",
        vec![
            1.0.into(),
            0.0.into(),
            0.0.into(),
            1.0.into(),
            100.0.into(),
            500.0.into(),
        ],
    );
    // 整数值结果规范化为 Integer（100 - 100 = 0）
    add_to_real(&mut op, 4, -100.0);
    assert_eq!(op.operands[4], Object::Integer(0));
    add_to_real(&mut op, 4, 0.0); // delta=0 不动
    assert_eq!(op.operands[4], Object::Integer(0));
    // 非整数结果保持 Real
    add_to_real(&mut op, 5, -0.5);
    assert_eq!(op.operands[5], Object::Real(499.5));
    // Integer 操作数同样可移位（val_to_obj 规范化后整数 token 为 Integer）
    let mut op3 = Operation::new("Td", vec![Object::Integer(72), Object::Integer(0)]);
    add_to_real(&mut op3, 0, -100.0);
    assert_eq!(op3.operands[0], Object::Integer(-28));
    add_to_real(&mut op3, 1, -100.5); // 整数 + 非整数 → Real
    assert_eq!(op3.operands[1], Object::Real(-100.5));
    let mut op2 = Operation::new("Do", vec![Object::Name(b"F1".to_vec())]);
    add_to_real(&mut op2, 0, 5.0); // 非数值操作数被忽略
    assert_eq!(op2.operands[0], Object::Name(b"F1".to_vec()));
}

#[test]
fn shift_path_op坐标平移() {
    // 整数值移位结果规范化为 Integer；零分量（w.1=0）不重写操作数
    let w = (-100.0, 0.0);
    let mut m = Operation::new("m", vec![10.0.into(), 20.0.into()]);
    shift_path_op(&mut m, w);
    assert_eq!(m.operands[0], Object::Integer(-90));
    assert_eq!(m.operands[1], Object::Real(20.0)); // y 分量为 0，保持原样

    let mut re = Operation::new(
        "re",
        vec![10.0.into(), 20.0.into(), 30.0.into(), 40.0.into()],
    );
    shift_path_op(&mut re, w);
    assert_eq!(re.operands[0], Object::Integer(-90)); // x 平移
    assert_eq!(re.operands[1], Object::Real(20.0)); // y 分量 0 不动
    assert_eq!(re.operands[2], Object::Real(30.0)); // w 不平移
    assert_eq!(re.operands[3], Object::Real(40.0));

    let mut c = Operation::new(
        "c",
        vec![
            0.0.into(),
            0.0.into(),
            1.0.into(),
            1.0.into(),
            2.0.into(),
            2.0.into(),
        ],
    );
    shift_path_op(&mut c, w);
    assert_eq!(c.operands[0], Object::Integer(-100));
    assert_eq!(c.operands[1], Object::Real(0.0)); // y 分量 0 不动
    assert_eq!(c.operands[2], Object::Integer(-99));
    assert_eq!(c.operands[4], Object::Integer(-98));

    // y 分量非零行使：l 的 (0,1) 对 + c 的 y 索引 (1,3,5)
    let mut l = Operation::new("l", vec![5.0.into(), 5.0.into()]);
    shift_path_op(&mut l, (-3.0, 7.0));
    assert_eq!(l.operands[0], Object::Integer(2));
    assert_eq!(l.operands[1], Object::Integer(12)); // 钉住 y 分量参与平移
    let mut c2 = Operation::new(
        "c",
        vec![
            0.0.into(),
            0.0.into(),
            1.0.into(),
            1.0.into(),
            2.0.into(),
            2.0.into(),
        ],
    );
    shift_path_op(&mut c2, (-3.0, 7.0));
    assert_eq!(c2.operands[1], Object::Integer(7));
    assert_eq!(c2.operands[3], Object::Integer(8));
    assert_eq!(c2.operands[5], Object::Integer(9));

    // v/y 坐标位：仅 (0,1)(2,3) 两对平移
    let mut v = Operation::new(
        "v",
        vec![10.0.into(), 20.0.into(), 30.0.into(), 40.0.into()],
    );
    shift_path_op(&mut v, (-100.0, 5.0));
    assert_eq!(v.operands[0], Object::Integer(-90));
    assert_eq!(v.operands[1], Object::Integer(25));
    assert_eq!(v.operands[2], Object::Integer(-70));
    assert_eq!(v.operands[3], Object::Integer(45));
    let mut y = Operation::new("y", vec![1.0.into(), 2.0.into(), 3.0.into(), 4.0.into()]);
    shift_path_op(&mut y, (-10.0, 3.0));
    assert_eq!(y.operands[0], Object::Integer(-9));
    assert_eq!(y.operands[1], Object::Integer(5));
    assert_eq!(y.operands[2], Object::Integer(-7));
    assert_eq!(y.operands[3], Object::Integer(7));

    let mut d = Operation::new("Do", vec![10.0.into()]);
    shift_path_op(&mut d, w); // 未知操作符不变
    assert_eq!(d.operands[0], Object::Real(10.0));
}
