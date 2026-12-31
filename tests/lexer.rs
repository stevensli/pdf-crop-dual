//! Tok 内容流词法器单元测试

mod common;

use pdf_crop_dual::{Item, Parsed, Tok, Val};

fn items(data: &str) -> Vec<Item> {
    let mut tk = Tok::new(data.as_bytes());
    let mut out = Vec::new();
    while let Some(it) = tk.next_item() {
        out.push(it);
    }
    out
}

fn parse(data: &str) -> Parsed {
    let mut tk = Tok::new(data.as_bytes());
    tk.parse_val()
}

fn val(it: &Item) -> &Val {
    match it {
        Item::Val(v) => v,
        Item::Op(_) => panic!("期望 Val，实际是 Op"),
    }
}

fn is_num(v: &Val, x: f32) -> bool {
    matches!(v, Val::Num(n) if (n - x).abs() < 1e-6)
}

fn is_name(v: &Val, n: &[u8]) -> bool {
    matches!(v, Val::Name(x) if x == n)
}

fn is_str(v: &Val, s: &[u8]) -> bool {
    matches!(v, Val::Str(x) if x == s)
}

fn is_op(it: &Item, v: &str) -> bool {
    matches!(it, Item::Op(o) if o == v)
}

#[test]
/// 数值字面量的各种写法（正负号、小数点前/后省略整数部分）均按数值解析
fn number_forms() {
    let v = items("123 -4.5 +7 .25 3.");
    assert_eq!(v.len(), 5);
    for (i, x) in v.iter().zip([123.0, -4.5, 7.0, 0.25, 3.0]) {
        assert!(is_num(val(i), x), "数字解析错误: {:?} != {x}", val(i));
    }
}

#[test]
fn isolated_symbol_is_error() {
    assert!(matches!(parse("-"), Parsed::Err));
    assert!(items("-x").is_empty());
    assert!(items("").is_empty());
    assert!(items("  \n\t ").is_empty());
}

#[test]
fn name_and_hex_escape() {
    let v = items("/F1 /Co#6Cor");
    assert!(is_name(val(&v[0]), b"F1"));
    assert!(is_name(val(&v[1]), b"Color")); // C o #6C('l') o r
    // % 是注释起始，终止名称
    let v = items("/A%B");
    assert_eq!(v.len(), 1);
    assert!(is_name(val(&v[0]), b"A"));
}

#[test]
fn literal_string_escapes() {
    let r = |input: &str, expect: &[u8]| {
        assert!(
            matches!(parse(input), Parsed::Val(Val::Str(s)) if s == expect),
            "输入 {input:?} 未按预期解析"
        );
    };
    r(r"(a\nb)", b"a\nb");
    r(r"(\(\)\\)", b"()\\");
    r(r"(\101)", b"A"); // 八进制
    r(r"(\12)", &[10]); // 八进制 12 = 十进制 10
    r(r"(\8)", b"8"); // 非法八进制退化为原字符
}

#[test]
fn literal_string_line_continuation() {
    assert!(matches!(parse("(a\\\nb)"), Parsed::Val(Val::Str(s)) if s == b"ab"));
    assert!(matches!(parse("(a\\\r\nb)"), Parsed::Val(Val::Str(s)) if s == b"ab"));
}

#[test]
fn literal_string_nested_parens() {
    assert!(matches!(parse("(a(b)c)"), Parsed::Val(Val::Str(s)) if s == b"a(b)c"));
}

#[test]
fn literal_string_unclosed_is_error() {
    assert!(matches!(parse("(abc"), Parsed::Err));
}

#[test]
fn hex_string() {
    assert!(matches!(parse("<4849>"), Parsed::Val(Val::Str(s)) if s == b"HI"));
    assert!(matches!(parse("<48 49>"), Parsed::Val(Val::Str(s)) if s == b"HI"));
    // 奇数位补 0：4 → "40" → 0x40
    assert!(matches!(parse("<4>"), Parsed::Val(Val::Str(s)) if s == [0x40]));
    assert!(matches!(parse("<zz>"), Parsed::Err));
}

#[test]
fn array_nesting() {
    let v = items("[1 2.5 (s) /n [3]]");
    assert_eq!(v.len(), 1);
    assert!(matches!(&v[0], Item::Val(Val::Arr(a)) if a.len() == 5
        && is_num(&a[0], 1.0) && is_num(&a[1], 2.5)
        && is_str(&a[2], b"s") && is_name(&a[3], b"n")
        && matches!(&a[4], Val::Arr(b) if b.len() == 1 && is_num(&b[0], 3.0))));
}

#[test]
fn bare_words_and_dicts_in_array_dropped() {
    let v = items("[BT 1 << /A 2 >> 2]");
    assert!(matches!(&v[0], Item::Val(Val::Arr(a)) if a.len() == 2
        && is_num(&a[0], 1.0) && is_num(&a[1], 2.0)));
}

#[test]
fn dict_skipped_as_whole_position_correct() {
    assert!(matches!(
        parse("<< /A 1 /B [1 2] /C (x) /D 5 0 R >>"),
        Parsed::DictSkipped
    ));
    assert!(matches!(parse("<< >>"), Parsed::DictSkipped));
    // 字典后的 token 位置正确
    let v = items("<< /D 5 0 R >> BT");
    assert_eq!(v.len(), 1);
    assert!(is_op(&v[0], "BT"));
}

#[test]
/// `%` 注释（行内与文件尾无换行两种）被词法器跳过，不产生词条
fn comment() {
    let v = items("% c\n1");
    assert_eq!(v.len(), 1);
    assert!(is_num(val(&v[0]), 1.0));
    // 文件尾无换行注释
    assert_eq!(items("1 % trailing comment").len(), 1);
}

#[test]
/// 数值/名称/字符串/数组/操作符混排时按出现顺序逐项解析
fn mixed_stream_order() {
    let v = items("1.5 -2 /F1 (abc) [1 2 3] BT");
    assert_eq!(v.len(), 6);
    assert!(is_num(val(&v[0]), 1.5));
    assert!(is_num(val(&v[1]), -2.0));
    assert!(is_name(val(&v[2]), b"F1"));
    assert!(is_str(val(&v[3]), b"abc"));
    assert!(matches!(&v[4], Item::Val(Val::Arr(a)) if a.len() == 3));
    assert!(is_op(&v[5], "BT"));
}

#[test]
fn inline_image_bi_id_ei() {
    let data = b"BI << /Width 1 /Length 4 >> ID\nwxyz\nEI S";
    let mut tk = Tok::new(data);
    assert!(matches!(tk.next_item(), Some(Item::Op(ref o)) if o == "BI"));
    assert!(tk.handle_inline_image());
    assert!(matches!(tk.next_item(), Some(Item::Op(ref o)) if o == "S"));
}

#[test]
fn inline_image_crlf_variant() {
    let data = b"BI << /Length 4 >> ID\r\nwxyz\r\nEI";
    let mut tk = Tok::new(data);
    assert!(matches!(tk.next_item(), Some(Item::Op(ref o)) if o == "BI"));
    assert!(tk.handle_inline_image());
    assert!(tk.next_item().is_none());
}

#[test]
fn isolated_delimiter_error_no_crash_no_loop() {
    // 回归：`{`/`}`/`)`/`]` 等落入裸词分支时 read_word 不推进位置返回
    // 空 Vec，旧实现在 next_item 无条件递归直至栈溢出、parse_array 死循环
    for s in [
        "{",
        "}",
        ")",
        "]",
        ">",
        "{ 0 0 10 10 re f",
        "} 1",
        "] 2",
        "//",
    ] {
        assert!(matches!(parse(s), Parsed::Err), "输入 {s:?} 应为 Err");
        // items() 必须终止：遇错即停（不崩溃、不死循环）
        assert!(items(s).is_empty(), "输入 {s:?} 应终止于首个错误");
    }
    // 数组内孤立分隔符：parse_array 返回 None → 整体 Err
    assert!(matches!(parse("[{ 1]"), Parsed::Err));
    // 字典键位置孤立分隔符：skip_dict 须终止并返回 false
    assert!(matches!(parse("<< { /A 1 >>"), Parsed::Err));
    // 字典值位置孤立分隔符：skip_value 消费一字节保证进度，整体终止
    let v = items("<< /A { >> 1");
    assert_eq!(v.len(), 1, "跳过畸形字典后应继续解析后续操作数");
    assert!(is_num(val(&v[0]), 1.0));
    // 内联图像字典内孤立分隔符：inline_image_length 返回 None
    let mut tk = Tok::new(b"<< /Length { >> ID\nwxyz EI");
    assert!(tk.inline_image_length().is_none());
}

#[test]
fn eof_does_not_set_error_flag() {
    // next_item 对 EOF 与词法错误都返回 None，error 标记只在真错误时置位
    let mut tk = Tok::new(b"1 2");
    assert!(matches!(tk.next_item(), Some(Item::Val(Val::Num(n))) if n == 1.0));
    assert!(matches!(tk.next_item(), Some(Item::Val(Val::Num(n))) if n == 2.0));
    assert!(tk.next_item().is_none());
    assert!(!tk.error, "正常 EOF 不应置错误标记");
    let mut tk = Tok::new(b"1.2.3");
    assert!(tk.next_item().is_none());
    assert!(tk.error, "畸形数值应置错误标记");
}

#[test]
fn inline_image_corrupt() {
    // 缺 EI
    let data = b"BI << /Length 4 >> ID\nwxyz\nXX";
    let mut tk = Tok::new(data);
    let _ = tk.next_item();
    assert!(!tk.handle_inline_image());
    // Length 越界
    let data = b"BI << /Length 100 >> ID\nwxyz EI";
    let mut tk = Tok::new(data);
    let _ = tk.next_item();
    assert!(!tk.handle_inline_image());
}
