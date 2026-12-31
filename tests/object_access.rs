//! get_mediabox / get_resources / page_resources_dict 单元测试

mod common;

use common::page_tree;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use pdf_crop_dual::{
    get_mediabox, get_page_box, get_resources, page_content_decoded, page_resources_dict,
};

fn real_vec(xs: &[f32]) -> Object {
    Object::Array(xs.iter().map(|x| Object::Real(*x as f64)).collect())
}

fn int_vec(xs: &[i32]) -> Object {
    Object::Array(xs.iter().map(|x| Object::Integer(*x as i64)).collect())
}

#[test]
fn mediabox_inline_real() {
    let mut doc = Document::new();
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page", "MediaBox" => real_vec(&[0.0, 0.0, 1008.0, 661.5]) },
        Dictionary::new(),
    );
    let d = doc.get_object(page_id).unwrap().as_dict().unwrap();
    assert_eq!(
        get_mediabox(&doc, d, page_id).unwrap(),
        vec![0.0, 0.0, 1008.0, 661.5]
    );
}

#[test]
fn mediabox_inline_integer_compatible() {
    let mut doc = Document::new();
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page", "MediaBox" => int_vec(&[0, 0, 1008, 661]) },
        Dictionary::new(),
    );
    let d = doc.get_object(page_id).unwrap().as_dict().unwrap();
    assert_eq!(
        get_mediabox(&doc, d, page_id).unwrap(),
        vec![0.0, 0.0, 1008.0, 661.0]
    );
}

#[test]
fn mediabox_inherited_from_parent() {
    let mut doc = Document::new();
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page" },
        dictionary! { "MediaBox" => real_vec(&[10.0, 20.0, 300.0, 400.0]) },
    );
    let d = doc.get_object(page_id).unwrap().as_dict().unwrap();
    assert_eq!(
        get_mediabox(&doc, d, page_id).unwrap(),
        vec![10.0, 20.0, 300.0, 400.0]
    );
}

#[test]
fn mediabox_missing_errors() {
    let mut doc = Document::new();
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page" },
        Dictionary::new(),
    );
    let d = doc.get_object(page_id).unwrap().as_dict().unwrap();
    assert!(get_mediabox(&doc, d, page_id).is_err());
}

#[test]
fn mediabox_non_numeric_errors() {
    let mut doc = Document::new();
    let arr = Object::Array(vec![
        Object::Integer(0),
        Object::Integer(0),
        Object::Integer(100),
        Object::Name(b"Bad".to_vec()),
    ]);
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page", "MediaBox" => arr },
        Dictionary::new(),
    );
    let d = doc.get_object(page_id).unwrap().as_dict().unwrap();
    let e = get_mediabox(&doc, d, page_id).unwrap_err();
    assert!(e.to_string().contains("非数字值"), "实际: {e}");
}

#[test]
fn resources_inline() {
    let mut doc = Document::new();
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page", "Resources" => dictionary! { "Font" => dictionary! {} } },
        Dictionary::new(),
    );
    let d = doc.get_object(page_id).unwrap().as_dict().unwrap();
    assert!(
        get_resources(&doc, d, page_id)
            .unwrap()
            .as_dict()
            .unwrap()
            .has(b"Font")
    );
}

#[test]
fn resources_via_reference() {
    let mut doc = Document::new();
    let res_id = doc.add_object(Object::Dictionary(dictionary! { "Font" => dictionary! {} }));
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page", "Resources" => Object::Reference(res_id) },
        Dictionary::new(),
    );
    let d = doc.get_object(page_id).unwrap().as_dict().unwrap();
    assert!(
        get_resources(&doc, d, page_id)
            .unwrap()
            .as_dict()
            .unwrap()
            .has(b"Font")
    );
}

#[test]
fn resources_inherited_from_parent() {
    let mut doc = Document::new();
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page" },
        dictionary! { "Resources" => dictionary! { "Font" => dictionary! {} } },
    );
    let d = doc.get_object(page_id).unwrap().as_dict().unwrap();
    assert!(
        get_resources(&doc, d, page_id)
            .unwrap()
            .as_dict()
            .unwrap()
            .has(b"Font")
    );
}

#[test]
fn page_resources_dict_three_cases() {
    let mut doc = Document::new();
    // 内联字典
    let (p1, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page", "Resources" => dictionary! { "Font" => dictionary! {} } },
        Dictionary::new(),
    );
    let d1 = doc.get_object(p1).unwrap().as_dict().unwrap();
    assert!(page_resources_dict(&doc, d1, p1).unwrap().has(b"Font"));
    // 间接引用
    let res_id = doc.add_object(Object::Dictionary(dictionary! { "Font" => dictionary! {} }));
    let (p2, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page", "Resources" => Object::Reference(res_id) },
        Dictionary::new(),
    );
    let d2 = doc.get_object(p2).unwrap().as_dict().unwrap();
    assert!(page_resources_dict(&doc, d2, p2).unwrap().has(b"Font"));
    // 缺失
    let (p3, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page" },
        Dictionary::new(),
    );
    let d3 = doc.get_object(p3).unwrap().as_dict().unwrap();
    assert!(page_resources_dict(&doc, d3, p3).is_none());
}

#[test]
fn mediabox_length_not_4_errors() {
    // 回归：长度未校验时 main.rs 直接索引 mediabox[0..3]，畸形页在
    // 并行线程内 panic、整进程终止
    let mut doc = Document::new();
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page", "MediaBox" => int_vec(&[0, 0, 100]) },
        Dictionary::new(),
    );
    let d = doc.get_object(page_id).unwrap().as_dict().unwrap();
    let e = get_mediabox(&doc, d, page_id).unwrap_err();
    assert!(e.to_string().contains("长度"), "实际: {e}");
}

#[test]
fn mediabox_indirect_elements_deref() {
    // 回归：元素为间接引用时旧实现 as_float 失败误报「非数字值」
    let mut doc = Document::new();
    let w_id = doc.add_object(Object::Integer(1008));
    let arr = Object::Array(vec![
        Object::Integer(0),
        Object::Integer(0),
        Object::Reference(w_id),
        Object::Real(661.5),
    ]);
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page", "MediaBox" => arr },
        Dictionary::new(),
    );
    let d = doc.get_object(page_id).unwrap().as_dict().unwrap();
    assert_eq!(
        get_mediabox(&doc, d, page_id).unwrap(),
        vec![0.0, 0.0, 1008.0, 661.5]
    );
}

#[test]
fn mediabox_multilevel_parent_inheritance() {
    // 回归：页树继承只爬一跳时，MediaBox 定义在祖父 Pages 节点的页面
    // 被误判缺失；现沿 Parent 链递归
    let mut doc = Document::new();
    let page_id = doc.add_object(Object::Dictionary(dictionary! { "Type" => "Page" }));
    let p1_id = doc.add_object(Object::Dictionary(dictionary! {
        "Type" => "Pages",
        "Kids" => vec![Object::Reference(page_id)],
        "Count" => 1,
    }));
    let p2_id = doc.add_object(Object::Dictionary(dictionary! {
        "Type" => "Pages",
        "Kids" => vec![Object::Reference(p1_id)],
        "Count" => 1,
        "MediaBox" => real_vec(&[10.0, 20.0, 300.0, 400.0]),
    }));
    if let Ok(Object::Dictionary(d)) = doc.get_object_mut(page_id) {
        d.set("Parent", Object::Reference(p1_id));
    }
    if let Ok(Object::Dictionary(d)) = doc.get_object_mut(p1_id) {
        d.set("Parent", Object::Reference(p2_id));
    }
    let d = doc.get_object(page_id).unwrap().as_dict().unwrap();
    assert_eq!(
        get_mediabox(&doc, d, page_id).unwrap(),
        vec![10.0, 20.0, 300.0, 400.0]
    );
}

#[test]
fn get_page_box_inherited_cropbox() {
    let mut doc = Document::new();
    let (page_id, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page" },
        dictionary! { "CropBox" => real_vec(&[36.0, 36.0, 972.0, 625.0]) },
    );
    let d = doc.get_object(page_id).unwrap().as_dict().unwrap().clone();
    assert_eq!(
        get_page_box(&doc, &d, page_id, b"CropBox"),
        Some([36.0, 36.0, 972.0, 625.0])
    );
    // 页本地优先于继承
    let (page_id2, _) = page_tree(
        &mut doc,
        dictionary! { "Type" => "Page", "CropBox" => real_vec(&[0.0, 0.0, 500.0, 400.0]) },
        dictionary! { "CropBox" => real_vec(&[36.0, 36.0, 972.0, 625.0]) },
    );
    let d2 = doc.get_object(page_id2).unwrap().as_dict().unwrap();
    assert_eq!(
        get_page_box(&doc, d2, page_id2, b"CropBox"),
        Some([0.0, 0.0, 500.0, 400.0])
    );
    // 缺失返回 None
    assert_eq!(get_page_box(&doc, &d, page_id, b"TrimBox"), None);
}

fn page_with_contents(doc: &mut Document, contents: Object) -> (ObjectId, Dictionary) {
    let page_id = doc.add_object(Object::Dictionary(dictionary! {
        "Type" => "Page",
        "Contents" => contents,
        "MediaBox" => int_vec(&[0, 0, 1008, 661]),
    }));
    let d = doc.get_object(page_id).unwrap().as_dict().unwrap().clone();
    (page_id, d)
}

#[test]
fn page_content_decoded_plain_stream_and_array() {
    let mut doc = Document::new();
    let s1 = doc.add_object(Object::Stream(Stream::new(
        dictionary! {},
        b"0 0 10 10 re f".to_vec(),
    )));
    let (page_id, _) = page_with_contents(&mut doc, Object::Reference(s1));
    let got = page_content_decoded(&doc, page_id).unwrap();
    assert!(got.starts_with(b"0 0 10 10 re f"), "实际: {got:?}");

    let s2 = doc.add_object(Object::Stream(Stream::new(
        dictionary! {},
        b"1 0 0 1 100 0 cm".to_vec(),
    )));
    let (page_id2, _) = page_with_contents(
        &mut doc,
        Object::Array(vec![Object::Reference(s1), Object::Reference(s2)]),
    );
    let got = page_content_decoded(&doc, page_id2).unwrap();
    assert!(
        got.windows(14).any(|w| w == b"0 0 10 10 re f")
            && got.windows(16).any(|w| w == b"1 0 0 1 100 0 cm")
    );
}

#[test]
fn page_content_decoded_corrupt_filter_errors() {
    // 回归：声明 FlateDecode 但内容未压缩——lopdf 容错返回 Ok(空)，
    // 严格解码须识别为失败而非返回空字节（旧 get_page_content 还会
    // 回退为压缩字节）
    let mut doc = Document::new();
    let mut d = dictionary! {};
    d.set("Filter", Object::Name(b"FlateDecode".to_vec()));
    let s = doc.add_object(Object::Stream(Stream::new(d, b"0 0 10 10 re f".to_vec())));
    let (page_id, _) = page_with_contents(&mut doc, Object::Reference(s));
    assert!(page_content_decoded(&doc, page_id).is_err());
}

#[test]
fn page_content_decoded_no_contents_empty() {
    let mut doc = Document::new();
    let page_id = doc.add_object(Object::Dictionary(dictionary! {
        "Type" => "Page",
        "MediaBox" => int_vec(&[0, 0, 1008, 661]),
    }));
    assert_eq!(
        page_content_decoded(&doc, page_id).unwrap(),
        Vec::<u8>::new()
    );
}
