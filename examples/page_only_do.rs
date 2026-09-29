//! 调试用：把指定页的 Contents 替换为「只绘制某个 XObject」，保存为新 PDF
//! 用法: page_only_do <in.pdf> <page> <xobj-name> <out.pdf>
use lopdf::{dictionary, Document, Object, Stream};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let page_num: u32 = args[2].parse().unwrap();
    let name = &args[3];
    let mut doc = Document::load(&args[1]).expect("load");
    let pages = doc.get_pages();
    let page_id = pages[&page_num];
    let content = format!("q\n/{} Do\nQ\n", name).into_bytes();
    let cid = doc.add_object(Stream::new(dictionary! {}, content));
    if let Ok(Object::Dictionary(d)) = doc.get_object_mut(page_id) {
        d.set("Contents", Object::Reference(cid));
    }
    doc.save(&args[4]).expect("save");
    println!("saved {}", args[4]);
}
