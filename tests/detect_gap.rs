//! detect_gap 中间空白检测单元测试

mod common;

use pdf_crop_dual::detect_gap;

const X1: f32 = 0.0;
const X2: f32 = 1008.0; // 中线 504

#[test]
fn normal_two_columns() {
    // 左最大右缘 400 → +2；右最小左缘 560 → -2
    assert_eq!(
        detect_gap(&[(72.0, 400.0), (560.0, 900.0)], X1, X2),
        Some((402.0, 558.0))
    );
    // 非对称框（x1≠0）：mid=(x1+x2)/2=514，贴线数据可区分 mid=x2/2 类回归
    assert_eq!(
        detect_gap(&[(72.0, 510.0), (530.0, 900.0)], 10.0, 1018.0),
        Some((512.0, 528.0))
    );
}

#[test]
fn crossing_midline_no_gap() {
    assert_eq!(detect_gap(&[(400.0, 600.0)], X1, X2), None);
    // 跨线 + 两侧齐全：跨线 early-return，而非只取同侧区间
    assert_eq!(
        detect_gap(&[(72.0, 300.0), (400.0, 600.0), (700.0, 950.0)], X1, X2),
        None
    );
}

#[test]
fn below_10pt_after_margin_no_gap() {
    // l = 500+2 = 502, r = 510-2 = 508 → 宽 6 < 10
    assert_eq!(detect_gap(&[(0.0, 500.0), (510.0, 800.0)], X1, X2), None);
}

#[test]
fn exactly_10pt_after_margin_kept() {
    // l = 496+2 = 498, r = 510-2 = 508 → 宽 10，不 < 10
    assert_eq!(
        detect_gap(&[(0.0, 496.0), (510.0, 800.0)], X1, X2),
        Some((498.0, 508.0))
    );
}

#[test]
fn single_sided_or_empty_no_gap() {
    assert_eq!(detect_gap(&[(0.0, 400.0)], X1, X2), None);
    assert_eq!(detect_gap(&[(600.0, 900.0)], X1, X2), None);
    assert_eq!(detect_gap(&[], X1, X2), None);
}

#[test]
fn midline_boundary_ownership() {
    // b == mid 归左、a == mid 归右（严格不等式才判跨线）：宽间隙下贴线区间照常分类
    assert_eq!(
        detect_gap(&[(0.0, 504.0), (600.0, 900.0)], X1, X2),
        Some((506.0, 598.0))
    );
    assert_eq!(
        detect_gap(&[(72.0, 400.0), (504.0, 900.0)], X1, X2),
        Some((402.0, 502.0))
    );
    // 贴线且余量后负宽 → None
    assert_eq!(detect_gap(&[(400.0, 504.0), (504.0, 600.0)], X1, X2), None);
}

#[test]
fn multiple_intervals_extremes_order_independent() {
    let v = detect_gap(
        &[
            (72.0, 380.0),
            (700.0, 950.0),
            (100.0, 400.0),
            (560.0, 900.0),
            (150.0, 390.0),
            (620.0, 880.0),
        ],
        X1,
        X2,
    )
    .unwrap();
    assert_eq!(v, (402.0, 558.0));
}
