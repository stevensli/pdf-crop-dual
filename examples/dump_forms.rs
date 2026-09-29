//! 调试用：dump 指定页各 Form XObject 的 BBox/Matrix/内容流（解码后，截断），
//! 并递归一层显示其内部引用的 XObject
use lopdf::{Document, Object};
use pdf_crop_dual::page_resources_dict;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let page_num: u32 = args[2].parse().unwrap();
    let maxb: usize = args.get(3).map(|s| s.parse().unwrap()).unwrap_or(800);
    let doc = Document::load(&args[1]).expect("load");
    let pages = doc.get_pages();
    let page_id = pages[&page_num];
    let page_dict = match doc.get_object(page_id).unwrap() {
        Object::Dictionary(d) => d,
        _ => panic!(),
    };
    let res = page_resources_dict(&doc, page_dict, page_id).unwrap();
    let xo = res.get(b"XObject").unwrap().as_dict().unwrap();
    for (name, obj) in xo.iter() {
        show_form(&doc, &String::from_utf8_lossy(name), obj, maxb, 0);
    }
}

fn show_form(doc: &Document, name: &str, obj: &Object, maxb: usize, depth: usize) {
    let indent = "  ".repeat(depth);
    let obj = match obj {
        Object::Reference(id) => doc.get_object(*id).unwrap(),
        o => o,
    };
    let (d, data) = match obj {
        Object::Stream(s) => (&s.dict, s.decompressed_content().unwrap()),
        Object::Dictionary(d) => (d, vec![]),
        _ => return,
    };
    let bbox = d.get(b"BBox").ok();
    let matrix = d.get(b"Matrix").ok();
    println!("{}== /{} BBox={:?} Matrix={:?}", indent, name, bbox, matrix);
    if data.is_empty() {
        return;
    }
    let s = String::from_utf8_lossy(&data);
    println!("{}  content ({} bytes):", indent, data.len());
    for line in s.chars().take(maxb).collect::<String>().split('\n') {
        println!("{}    {}", indent, line);
    }
    // 内层 XObject
    if let Ok(Object::Dictionary(d2)) = d.get(b"Resources") {
        if let Ok(Object::Dictionary(xo2)) = d2.get(b"XObject") {
            for (n2, o2) in xo2.iter() {
                let n2s = String::from_utf8_lossy(n2);
                let o2 = match o2 {
                    Object::Reference(id) => doc.get_object(*id).unwrap(),
                    o => o,
                };
                if depth < 1 {
                    show_form(doc, &n2s, o2, maxb / 2, depth + 1);
                } else if let Some(d3) = match o2 {
                    Object::Stream(s) => Some(&s.dict),
                    Object::Dictionary(d3) => Some(d3),
                    _ => None,
                } {
                    println!(
                        "{}  == /{} BBox={:?} Matrix={:?}",
                        indent,
                        n2s,
                        d3.get(b"BBox").ok(),
                        d3.get(b"Matrix").ok()
                    );
                }
            }
        }
    }
}
