//! 调试用：打印指定页的内容流（开头若干字节）与 Resources/XObject 键名
use lopdf::{Document, Object};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (path, page_num, max_bytes) = (
        &args[1],
        args[2].parse::<u32>().unwrap(),
        args.get(3)
            .map(|s| s.parse::<usize>().unwrap())
            .unwrap_or(3000),
    );
    let doc = Document::load(path).expect("load");
    let pages = doc.get_pages();
    let page_id = pages[&page_num];
    let obj = doc.get_object(page_id).unwrap();
    let page_dict = match obj {
        Object::Dictionary(d) => d.clone(),
        _ => panic!("not dict"),
    };
    // XObject 键名
    if let Ok(res_obj) = page_dict.get(b"Resources") {
        let res_dict = match res_obj {
            Object::Dictionary(d) => d.clone(),
            Object::Reference(id) => match doc.get_object(*id) {
                Ok(Object::Dictionary(d)) => d.clone(),
                _ => panic!("res ref not dict"),
            },
            _ => panic!("res not dict/ref"),
        };
        match res_dict.get(b"XObject") {
            Ok(Object::Dictionary(xo)) => {
                println!("=== /Resources /XObject keys ===");
                for (k, _) in xo.iter() {
                    println!("  /{}", String::from_utf8_lossy(k));
                }
            }
            _ => println!("=== no /XObject ==="),
        }
    }
    let content = doc.get_page_content(page_id);
    let s = String::from_utf8_lossy(&content);
    println!("=== content: {} bytes ===", content.len());
    println!("{}", s.chars().take(max_bytes).collect::<String>());
}
