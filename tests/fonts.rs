//! 字体宽度解析与文本 advance 单元测试

mod common;

use common::{cid_font, page_resources, type0_font, type1_font};
use lopdf::{Document, Object, dictionary};
use pdf_crop_dual::{
    FontInfo, Val, build_font_info, glyph_width, parse_w_array, resolve_font, str_advance,
    tj_advance,
};
use std::collections::HashMap;
use std::sync::Arc;

/// 扁平 /W 片段：`c [w1 w2 ...]` 形式（数字 + 宽度数组，ahdual.pdf 等生成器的规范形式）
fn w_arr_flat(first: f32, ws: &[f32]) -> Vec<Object> {
    let mut v = vec![Object::Real(first as f64)];
    v.push(Object::Array(
        ws.iter().map(|w| Object::Real(*w as f64)).collect(),
    ));
    v
}

/// 扁平 /W 片段：`c1 c2 w` 区间形式（3 个连续数字）
fn w_range_flat(first: f32, last: f32, w: f32) -> Vec<Object> {
    vec![
        Object::Real(first as f64),
        Object::Real(last as f64),
        Object::Real(w as f64),
    ]
}

#[test]
fn str_advance_no_font_1em() {
    assert_eq!(str_advance(None, b"AB", 12.0, 0.0, 0.0, 100.0), 24.0);
}

#[test]
fn str_advance_simple_font() {
    let f = FontInfo::Simple {
        first: 32,
        widths: vec![500.0, 1000.0],
    };
    // 空格(32)→500, '!'(33)→1000；@tfs=10 → 5 + 10
    assert_eq!(str_advance(Some(&f), b" !", 10.0, 0.0, 0.0, 100.0), 15.0);
    // 码字超出 Widths 范围 → 1em 回退
    assert_eq!(str_advance(Some(&f), b"C", 10.0, 0.0, 0.0, 100.0), 10.0);
}

#[test]
fn glyph_width_simple_out_of_range_falls_back_1em() {
    let f = FontInfo::Simple {
        first: 32,
        widths: vec![500.0],
    };
    assert_eq!(glyph_width(&f, 32), 500.0);
    assert_eq!(glyph_width(&f, 33), 1000.0);
    assert_eq!(glyph_width(&f, 31), 1000.0);
}

#[test]
fn glyph_width_cid_defaults_to_dw() {
    let f = FontInfo::Cid {
        ranges: vec![(0x0041, 0x0041, 600.0)],
        dw: 800.0,
    };
    assert_eq!(glyph_width(&f, 0x0041), 600.0);
    assert_eq!(glyph_width(&f, 0x0042), 800.0);
}

#[test]
fn str_advance_cid_decodes_2_byte() {
    let f = FontInfo::Cid {
        ranges: vec![(0x0041, 0x0041, 600.0)],
        dw: 800.0,
    };
    assert_eq!(
        str_advance(Some(&f), b"\x00\x41\x00\x42", 10.0, 0.0, 0.0, 100.0),
        14.0
    );
    // 尾部奇数字节被忽略
    assert_eq!(
        str_advance(Some(&f), b"\x00\x41\x00\x42\x00", 10.0, 0.0, 0.0, 100.0),
        14.0
    );
}

#[test]
fn str_advance_tc_per_glyph() {
    assert_eq!(str_advance(None, b"AB", 10.0, 0.0, 0.5, 100.0), 21.0);
}

#[test]
fn str_advance_tz_spaces_only() {
    // 空格码 32：附加 tz/100 * tw
    assert_eq!(str_advance(None, b"A B", 10.0, 2.0, 0.0, 100.0), 32.0);
    assert_eq!(str_advance(None, b"A B", 10.0, 2.0, 0.0, 50.0), 31.0);
}

#[test]
fn tj_advance_includes_indent_items() {
    let items = vec![
        Val::Str(b"AB".to_vec()),
        Val::Num(-200.0),
        Val::Str(b"C".to_vec()),
    ];
    // 20 - 2 + 10
    assert_eq!(tj_advance(None, &items, 10.0, 0.0, 0.0, 100.0), 28.0);
}

#[test]
fn parse_w_array_mixed_flat_forms() {
    // ahdual.pdf DTVEUG 的真实形态：1 [300] 3 [711] 13 [631 696] ...（数字与数组顶层交替）
    let doc = Document::new();
    let mut arr = w_arr_flat(1.0, &[300.0]);
    arr.extend(w_arr_flat(13.0, &[631.0, 696.0]));
    arr.extend(w_range_flat(5.0, 8.0, 500.0));
    // 原始条目保持文件顺序：数组形式逐元素单 CID 区间，区间形式一条 [lo, hi]
    assert_eq!(
        parse_w_array(&doc, &arr),
        vec![
            (1, 1, 300.0),
            (13, 13, 631.0),
            (14, 14, 696.0),
            (5, 8, 500.0),
        ]
    );
}

#[test]
fn parse_w_array_reversed_range_swapped() {
    // c1 > c2（9 5）：交换后为 [5, 9]，而非静默丢弃
    let doc = Document::new();
    assert_eq!(
        parse_w_array(&doc, &w_range_flat(9.0, 5.0, 500.0)),
        vec![(5, 9, 500.0)]
    );
}

#[test]
fn parse_w_array_malformed_stops() {
    let doc = Document::new();
    // 首元素非数字 → 立即停止
    assert!(parse_w_array(&doc, &[Object::Name(b"x".to_vec()), Object::Real(1.0)]).is_empty());
    // 只有孤立 c1（后续元素缺失）→ 停止
    assert!(parse_w_array(&doc, &[Object::Real(7.0)]).is_empty());
    // c1 c2 缺 w → 停止
    assert!(parse_w_array(&doc, &[Object::Real(7.0), Object::Real(9.0)]).is_empty());
}

#[test]
fn parse_w_array_u16_wraparound() {
    let doc = Document::new();
    let arr = w_arr_flat(65535.0, &[100.0, 200.0]);
    assert_eq!(
        parse_w_array(&doc, &arr),
        vec![(65535, 65535, 100.0), (0, 0, 200.0)]
    );
}

#[test]
fn parse_w_array_indirect_element_deref() {
    // /W 元素、宽度子数组与 CID 数字均为间接引用时逐元素解引用后解析
    let mut doc = Document::new();
    let sub_id = doc.add_object(Object::Array(vec![
        Object::Real(300.0),
        Object::Real(400.0),
    ]));
    let c_id = doc.add_object(Object::Integer(1));
    let arr = vec![
        Object::Reference(c_id),
        Object::Reference(sub_id),
        Object::Integer(5),
        Object::Integer(8),
        Object::Real(500.0),
    ];
    assert_eq!(
        parse_w_array(&doc, &arr),
        vec![(1, 1, 300.0), (2, 2, 400.0), (5, 8, 500.0)]
    );
}

#[test]
fn build_font_info_overlap_later_wins() {
    // /W：0 100 500 后接 50 60 900：重叠段 50..=60 取后者 900，
    // 其余仍 500；规范化后 3 段且互不重叠
    let mut doc = Document::new();
    let mut w = w_range_flat(0.0, 100.0, 500.0);
    w.extend(w_range_flat(50.0, 60.0, 900.0));
    let cid = cid_font(&mut doc, 1000.0, w);
    let id = type0_font(&mut doc, cid);
    let d = doc.get_object(id).unwrap().as_dict().unwrap().clone();
    let info = build_font_info(&doc, &d);
    let FontInfo::Cid { ranges, .. } = &info else {
        panic!("期望 Cid，实际 {info:?}")
    };
    assert_eq!(ranges.len(), 3);
    assert_eq!(glyph_width(&info, 49), 500.0);
    assert_eq!(glyph_width(&info, 50), 900.0);
    assert_eq!(glyph_width(&info, 60), 900.0);
    assert_eq!(glyph_width(&info, 61), 500.0);
}

#[test]
fn build_font_info_type1() {
    let mut doc = Document::new();
    let id = type1_font(&mut doc, 32, &[500.0, 1000.0]);
    let d = doc.get_object(id).unwrap().as_dict().unwrap().clone();
    match build_font_info(&doc, &d) {
        FontInfo::Simple { first, widths } => {
            assert_eq!(first, 32);
            assert_eq!(widths, vec![500.0, 1000.0]);
        }
        FontInfo::Cid { .. } => panic!("期望 Simple"),
        FontInfo::Unknown => panic!("期望 Simple"),
    }
}

#[test]
fn build_font_info_missing_widths_unknown() {
    let mut doc = Document::new();
    let dict = dictionary! { "Subtype" => "Type1" };
    let id = doc.add_object(Object::Dictionary(dict));
    let d = doc.get_object(id).unwrap().as_dict().unwrap().clone();
    match build_font_info(&doc, &d) {
        FontInfo::Unknown => {}
        _ => panic!("期望 Unknown"),
    }
}

#[test]
fn build_font_info_type0_cid() {
    let mut doc = Document::new();
    // 扁平 /W：5 8 500 10 [100 200]（区间形式 + 数组形式混排）
    let mut w = w_range_flat(5.0, 8.0, 500.0);
    w.extend(w_arr_flat(10.0, &[100.0, 200.0]));
    let cid = cid_font(&mut doc, 700.0, w);
    let id = type0_font(&mut doc, cid);
    let d = doc.get_object(id).unwrap().as_dict().unwrap().clone();
    let info = build_font_info(&doc, &d);
    match &info {
        FontInfo::Cid { ranges, dw } => {
            assert_eq!(*dw, 700.0);
            // 区间形式与数组形式规范化后为 3 段（5..=8 一段、10/11 各一段，
            // 宽度不同不合并；不按 CID 展开）
            assert_eq!(ranges.len(), 3);
        }
        _ => panic!("期望 Cid"),
    }
    for c in 5..=8 {
        assert_eq!(glyph_width(&info, c), 500.0);
    }
    assert_eq!(glyph_width(&info, 10), 100.0);
    assert_eq!(glyph_width(&info, 11), 200.0);
    assert_eq!(glyph_width(&info, 9), 700.0, "未覆盖 CID 回退 DW");
}

#[test]
fn build_font_info_missing_descendant_fonts() {
    let mut doc = Document::new();
    let dict = dictionary! { "Subtype" => "Type0" };
    let id = doc.add_object(Object::Dictionary(dict));
    let d = doc.get_object(id).unwrap().as_dict().unwrap().clone();
    match build_font_info(&doc, &d) {
        FontInfo::Cid { ranges, dw } => {
            assert!(ranges.is_empty());
            assert_eq!(dw, 1000.0);
        }
        _ => panic!("期望 Cid"),
    }
}

#[test]
fn build_font_info_indirect_widths_and_firstchar() {
    // 回归：/Widths、/FirstChar 为间接引用时旧实现直接判 Unknown
    let mut doc = Document::new();
    let widths_id = doc.add_object(Object::Array(vec![
        Object::Real(500.0),
        Object::Real(1000.0),
    ]));
    let first_id = doc.add_object(Object::Integer(32));
    let d = dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "FirstChar" => Object::Reference(first_id),
        "Widths" => Object::Reference(widths_id),
    };
    assert!(matches!(
        build_font_info(&doc, &d),
        FontInfo::Simple { first: 32, widths } if widths == vec![500.0, 1000.0]
    ));
}

#[test]
fn build_cid_font_info_indirect_w_and_dw() {
    // 回归：/W、/DW 为间接引用时旧实现 DW 默认 1000、widths 为空
    let mut doc = Document::new();
    let w_id = doc.add_object(Object::Array(vec![
        Object::Real(1.0),
        Object::Array(vec![Object::Real(300.0)]),
        Object::Real(5.0),
        Object::Real(8.0),
        Object::Real(500.0),
    ]));
    let dw_id = doc.add_object(Object::Integer(900));
    let cid = dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "DW" => Object::Reference(dw_id),
        "W" => Object::Reference(w_id),
    };
    let cid_id = doc.add_object(Object::Dictionary(cid));
    let d = dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "DescendantFonts" => vec![Object::Reference(cid_id)],
    };
    let info = build_font_info(&doc, &d);
    let FontInfo::Cid { ranges, dw } = &info else {
        panic!("期望 Cid，实际 {info:?}")
    };
    assert_eq!(*dw, 900.0);
    assert_eq!(glyph_width(&info, 1), 300.0);
    assert_eq!(glyph_width(&info, 6), 500.0);
    assert_eq!(ranges.len(), 2, "1 [300] 与 5 8 500 两条原始区间");
}

#[test]
fn resolve_font_cache_and_failure_paths() {
    let mut doc = Document::new();
    let f = type1_font(&mut doc, 32, &[500.0]);
    let res = page_resources(&[(b"F1", f)], &[]);
    let mut fonts = HashMap::new();
    assert!(matches!(
        resolve_font(&doc, Some(&res), b"F1", &mut fonts, None).as_deref(),
        Some(FontInfo::Simple { .. })
    ));
    assert_eq!(fonts.len(), 1);
    // 二次调用命中缓存，不重复解析：预置哨兵，调用后应被保留
    *fonts.get_mut(&f).unwrap() = Arc::new(FontInfo::Unknown);
    assert!(matches!(
        resolve_font(&doc, Some(&res), b"F1", &mut fonts, None).as_deref(),
        Some(FontInfo::Unknown)
    ));
    assert!(matches!(
        fonts.get(&f).map(|v| &**v),
        Some(FontInfo::Unknown)
    ));
    // 名称不存在
    assert_eq!(
        resolve_font(&doc, Some(&res), b"Nope", &mut fonts, None),
        None
    );
    // res 为 None
    assert_eq!(resolve_font(&doc, None, b"F1", &mut fonts, None), None);
    // 内联字典条目：直接构建（无对象 ID 可缓存）
    let f = dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "FirstChar" => 32,
        "Widths" => vec![Object::Real(500.0)],
    };
    let mut fonts_sub = dictionary! {};
    fonts_sub.set(b"F1", Object::Dictionary(f));
    let mut res2 = dictionary! {};
    res2.set(b"Font", Object::Dictionary(fonts_sub));
    assert!(matches!(
        resolve_font(&doc, Some(&res2), b"F1", &mut fonts, None).as_deref(),
        Some(FontInfo::Simple { first, widths })
            if *first == 32 && widths == &vec![500.0]
    ));
    assert_eq!(fonts.len(), 1, "内联字体不进缓存");
}
