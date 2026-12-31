//! Mat 矩阵、x_extents、clip_intervals_to_bbox 单元测试

mod common;

use pdf_crop_dual::{Mat, clip_intervals_to_bbox, x_extents};

#[test]
fn identity_matrix_preserves_coordinates() {
    assert_eq!(Mat::I.x_of(3.0, 4.0), 3.0);
}

#[test]
fn translation_matrix_moves_point() {
    let m = Mat::translate(10.0, 5.0);
    assert_eq!(m.x_of(3.0, 4.0), 13.0);
}

#[test]
fn mul_applies_m1_then_m2() {
    let scale2 = Mat::of(2.0, 0.0, 0.0, 2.0, 0.0, 0.0);
    // 先平移 10 再缩放 2：x' = 2(x+10) = 2x + 20
    let m = Mat::mul(Mat::translate(10.0, 0.0), scale2);
    assert_eq!(m.x_of(1.0, 0.0), 22.0);
    // 先缩放 2 再平移 10：x' = 2x + 10
    let m = Mat::mul(scale2, Mat::translate(10.0, 0.0));
    assert_eq!(m.x_of(1.0, 0.0), 12.0);
}

#[test]
fn mul_translation_before_rotation() {
    let r90 = Mat::of(0.0, -1.0, 1.0, 0.0, 0.0, 0.0);
    let m = Mat::mul(Mat::translate(10.0, 30.0), r90);
    // 先平移：(x+10, y+30)；再按该矩阵映射 (u, v) → (v, -u)：x' = y + 30
    // e' 中的 m1.f*m2.c 项（30·1）在此首次非零，漏写即失败
    assert_eq!(m.x_of(0.0, 0.0), 30.0);
    assert_eq!(m.x_of(1.0, 2.0), 32.0);
}

#[test]
/// 两个平移矩阵复合后等于总位移之和
fn translation_composition() {
    let m = Mat::mul(Mat::translate(1.0, 2.0), Mat::translate(3.0, 4.0));
    assert_eq!(m.x_of(0.0, 0.0), 4.0);
}

#[test]
fn rotation_matrix_swaps_axes() {
    // 90° 旋转（该矩阵实现映射 (x, y) → (y, -x)），故 x' = y
    let m = Mat::of(0.0, -1.0, 1.0, 0.0, 0.0, 0.0);
    assert_eq!(m.x_of(3.0, 7.0), 7.0);
    assert_eq!(m.x_of(-2.0, 5.0), 5.0);
}

#[test]
fn x_extents_scale_and_translation() {
    let m = Mat::of(2.0, 0.0, 0.0, 2.0, 5.0, 0.0);
    let (lo, hi) = x_extents(m, &[(1.0, 0.0), (3.0, 0.0), (2.0, 5.0)]);
    assert_eq!(lo, 7.0); // 2*1 + 5
    assert_eq!(hi, 11.0); // 2*3 + 5
}

#[test]
fn x_extents_negative_scale_min_max_swapped() {
    let m = Mat::of(-1.0, 0.0, 0.0, 1.0, 0.0, 0.0);
    let (lo, hi) = x_extents(m, &[(1.0, 0.0), (3.0, 0.0), (2.0, 0.0)]);
    assert_eq!(lo, -3.0);
    assert_eq!(hi, -1.0);
}

#[test]
fn clip_clamp_crossing_and_drop_outside() {
    let mut iv = vec![(5.0, 15.0), (100.0, 200.0), (20.0, 30.0)];
    clip_intervals_to_bbox(&mut iv, 0, 0.0, 10.0);
    assert_eq!(iv, vec![(5.0, 10.0)]);
}

#[test]
fn clip_clamp_left_edge_and_drop_left_outside() {
    // 左缘钳位（a < bx0）、左侧完全在外剔除、框内原样通过、双缘同时钳位
    let mut iv = vec![(-5.0, 3.0), (-20.0, -5.0), (2.0, 8.0), (-5.0, 100.0)];
    clip_intervals_to_bbox(&mut iv, 0, 0.0, 10.0);
    assert_eq!(iv, vec![(0.0, 3.0), (2.0, 8.0), (0.0, 10.0)]);
}

#[test]
fn clip_only_intervals_after_mark() {
    // 前缀区间刻意选用裁剪下会变化的形态：忽略 mark（全部裁剪）的实现会失败
    let mut iv = vec![(5.0, 15.0), (5.0, 15.0)];
    clip_intervals_to_bbox(&mut iv, 1, 0.0, 10.0);
    assert_eq!(iv, vec![(5.0, 15.0), (5.0, 10.0)]);
}

#[test]
fn clip_degenerate_intervals_dropped() {
    let mut iv = vec![(10.0, 10.0), (12.0, 8.0)];
    clip_intervals_to_bbox(&mut iv, 0, 0.0, 10.0);
    assert!(iv.is_empty());
}
