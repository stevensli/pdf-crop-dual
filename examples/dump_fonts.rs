//! 一次性调试：dump 指定页 Resources / Font 字典与本项目 build_font_info 的解析结果。
//! 用法：cargo run --example dump_fonts -- <in.pdf> <页码>

use lopdf::{Document, Object};
use pdf_crop_dual::{FontInfo, build_font_info, glyph_width};

fn obj_dict(o: &Object) -> Option<&lopdf::Dictionary> {
    match o {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    }
}

fn deref<'a>(doc: &'a Document, o: &'a Object) -> Option<&'a Object> {
    match o {
        Object::Reference(id) => doc.get_object(*id).ok(),
        _ => Some(o),
    }
}

fn describe_fi(fi: &FontInfo) -> String {
    match fi {
        FontInfo::Simple { first, widths } => {
            format!("Simple{{first={first}, widths={}项}}", widths.len())
        }
        FontInfo::Cid { widths, dw } => {
            format!("Cid{{widths={}项, dw={dw}}}", widths.len())
        }
        FontInfo::Unknown => "Unknown(1em 回退)".to_string(),
    }
}

fn dump_font(doc: &Document, name: &str, fo: &Object, indent: &str) {
    let kind = match fo {
        Object::Reference(_) => "间接引用",
        Object::Dictionary(_) => "直接字典",
        _ => "其他",
    };
    let Some(d) = deref(doc, fo).and_then(obj_dict) else {
        println!("{indent}/{name}: <非字典对象，resolve 失败>");
        return;
    };
    let subtype = d
        .get(b"Subtype")
        .ok()
        .and_then(|o| o.as_name().ok())
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default();
    let basefont = d
        .get(b"BaseFont")
        .ok()
        .and_then(|o| o.as_name().ok())
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default();
    println!("{indent}/{name} [{kind}] Subtype={subtype} BaseFont={basefont}");
    let fi = build_font_info(doc, d);
    println!("{indent}  build_font_info → {}", describe_fi(&fi));
    // 样例码字宽度（十六进制 CID 串的前几个码字）
    for code in [0x0003u32, 0x0028, 0x0001, 0x00CA] {
        println!(
            "{indent}  glyph_width({code:#06x}) = {}",
            glyph_width(&fi, code)
        );
    }
    if subtype == "Type0" || subtype == "Type0C" {
        match d.get(b"DescendantFonts") {
            Ok(df) => match df.as_array() {
                Ok(arr) => {
                    let Some(first) = arr.first() else {
                        println!("{indent}  DescendantFonts 为空");
                        return;
                    };
                    let Some(cd) = deref(doc, first).and_then(obj_dict) else {
                        println!("{indent}  DescendantFonts[0] 解析失败");
                        return;
                    };
                    let dw = cd.get(b"DW").ok().and_then(|o| o.as_float().ok());
                    let w = cd.get(b"W").ok().and_then(|o| o.as_array().ok());
                    println!(
                        "{indent}  CIDFont: DW={dw:?} W={} 项",
                        w.map(|a| a.len()).unwrap_or(0)
                    );
                    if let Some(arr) = w {
                        for (i, sub) in arr.iter().take(14).enumerate() {
                            match sub.as_array() {
                                Ok(sa) => {
                                    let vals: Vec<String> = sa
                                        .iter()
                                        .take(6)
                                        .map(|o| match o {
                                            Object::Integer(v) => v.to_string(),
                                            Object::Real(v) => format!("{v}"),
                                            Object::Array(_) => "arr".into(),
                                            _ => "other".into(),
                                        })
                                        .collect();
                                    println!("{indent}    W[{i}]: ARRAY len={} {vals:?}", sa.len());
                                }
                                Err(_) => {
                                    let v = match sub {
                                        Object::Integer(v) => v.to_string(),
                                        Object::Real(v) => format!("{v}"),
                                        _ => "other".to_string(),
                                    };
                                    println!("{indent}    W[{i}]: NUM {v}");
                                }
                            }
                        }
                    }
                }
                Err(_) => println!("{indent}  DescendantFonts <非数组>"),
            },
            Err(_) => println!("{indent}  无 DescendantFonts"),
        }
    } else {
        let fc = d.get(b"FirstChar").ok().and_then(|o| o.as_float().ok());
        let wl = d
            .get(b"Widths")
            .ok()
            .and_then(|o| o.as_array().ok())
            .map(|a| a.len());
        println!("{indent}  FirstChar={fc:?} Widths={}项", wl.unwrap_or(0));
    }
}

fn dump_res_fonts(doc: &Document, res: Option<&lopdf::Dictionary>, where_: &str, indent: &str) {
    let Some(res) = res else {
        println!("{indent}{where_}: 无 Resources");
        return;
    };
    let Ok(fonts) = res.get(b"Font") else {
        println!("{indent}{where_}: Resources 无 /Font 键");
        return;
    };
    let dict = match deref(doc, fonts) {
        Some(Object::Dictionary(f)) => f,
        _ => {
            println!("{indent}{where_}: /Font <非字典>");
            return;
        }
    };
    println!("{indent}{where_}: /Font {} 项", dict.len());
    let mut entries: Vec<_> = dict.iter().collect();
    entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
    for (k, v) in entries {
        dump_font(doc, &String::from_utf8_lossy(k), v, indent);
    }
}

fn dump_form_xobjects(doc: &Document, res: &lopdf::Dictionary, depth: usize, indent: &str) {
    if depth > 3 {
        return;
    }
    let Ok(xo) = res.get(b"XObject") else {
        return;
    };
    let Ok(xd) = xo.as_dict() else {
        return;
    };
    let mut entries: Vec<_> = xd.iter().collect();
    entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
    for (name, v) in entries {
        let oid = match v {
            Object::Reference(id) => *id,
            _ => continue,
        };
        let Ok(o) = doc.get_object(oid) else {
            continue;
        };
        let Some(s) = o.as_stream().ok() else {
            continue;
        };
        let subtype = s
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|o| o.as_name().ok())
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        println!(
            "{indent}XObject /{} Subtype={subtype} BBox={:?}",
            String::from_utf8_lossy(name),
            s.dict.get(b"BBox").ok().and_then(|o| o.as_array().ok())
        );
        let fres = s
            .dict
            .get(b"Resources")
            .ok()
            .and_then(|o| deref(doc, o))
            .and_then(obj_dict);
        match fres {
            Some(fres) => dump_res_fonts(
                doc,
                Some(fres),
                "自带 Resources",
                &(indent.to_string() + "  "),
            ),
            None => println!("{indent}  无自带 Resources（继承调用方）"),
        }
        if let Some(fres) = fres {
            dump_form_xobjects(doc, fres, depth + 1, &(indent.to_string() + "  "));
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = &args[1];
    let page_num: u32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1);
    let doc = Document::load(path).expect("加载失败");
    let pages = doc.get_pages();
    let Some(&page_id) = pages.get(&page_num) else {
        println!("页 {page_num} 不存在");
        return;
    };
    let page_dict = obj_dict(doc.get_object(page_id).expect("页对象")).expect("页字典");
    let res = page_dict
        .get(b"Resources")
        .ok()
        .and_then(|o| deref(&doc, o))
        .and_then(obj_dict);
    dump_res_fonts(&doc, res, "页面 Resources", "");
    if let Some(res) = res {
        dump_form_xobjects(&doc, res, 0, "");
    }
}
