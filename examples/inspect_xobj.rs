//! 调试用：打印指定页各 Form XObject 的 BBox/Matrix，并用 Walk 量测其墨迹
use lopdf::{Dictionary, Document, Object};
use pdf_crop_dual::{clip_intervals_to_bbox, detect_gap, get_mediabox, page_resources_dict, Walk};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let page_num: u32 = args[2].parse().unwrap();
    let mut doc = Document::load(&args[1]).expect("load");
    let pages = doc.get_pages();
    let page_id = pages[&page_num];
    let page_dict = match doc.get_object(page_id).unwrap() {
        Object::Dictionary(d) => d.clone(),
        _ => panic!(),
    };
    let mb = get_mediabox(&doc, &page_dict, page_id).unwrap();
    println!("MediaBox: {:?}", mb);

    // 第一遍口径：整页 Walk（含 BBox 裁剪）
    let res_dict = page_resources_dict(&doc, &page_dict, page_id).unwrap();
    let content = doc.get_page_content(page_id);
    let mut w = Walk::new(&doc);
    w.walk(&content, Some(res_dict), 0);
    println!(
        "第一遍整页区间: {:?} → gap={:?}",
        w.intervals,
        detect_gap(&w.intervals, mb[0], mb[2])
    );

    // 逐个 Form XObject：打印 BBox/Matrix
    if let Ok(Object::Dictionary(xo)) = res_dict.get(b"XObject") {
        for (name, obj) in xo.iter() {
            let n = String::from_utf8_lossy(name);
            let obj = match obj {
                Object::Reference(id) => doc.get_object(*id).unwrap(),
                o => o,
            };
            if let Some(d) = obj_dict(obj) {
                let bbox = d
                    .get(b"BBox")
                    .ok()
                    .and_then(|o| o.as_array().ok())
                    .map(|a| a.len());
                let matrix = d.get(b"Matrix").ok();
                println!(
                    "/{} BBox={:?}({} 元素) Matrix={:?}",
                    n,
                    d.get(b"BBox").ok(),
                    bbox.unwrap_or(0),
                    matrix
                );
            }
        }
    }
}

fn obj_dict(o: &Object) -> Option<&Dictionary> {
    match o {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    }
}
