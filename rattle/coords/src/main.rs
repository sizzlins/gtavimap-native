//! Smoke binary for the Rattle CLI experiment (`rattle build --unproved`).
//! On Windows/Linux with plain rustc, `rustc --edition 2024 src/main.rs` runs the same checks.

#[path = "lib.rs"]
mod coords;

use coords::*;

fn main() {
    assert_eq!(tile_bounds(8), (127, 127));
    assert_eq!(tile_bounds(10), (508, 511));
    assert_eq!(local_to_tile(10, 2, 2), (510, 510));

    let (u, v) = game_to_uv(-5027.0546875, 7038.17626953125);
    assert!((u - 0.441_28).abs() < 0.001);
    assert!((v - 0.255_28).abs() < 0.001);

    let mut cam = Camera::default();
    let (vp_w, vp_h) = (1000.0, 800.0);
    let (cx, cy) = (320.0, 610.0);
    let (u0, v0) = cam.viewport_to_uv(cx, cy, vp_w, vp_h);
    cam.zoom_at(1.5, cx, cy, vp_w, vp_h);
    let (u1, v1) = cam.viewport_to_uv(cx, cy, vp_w, vp_h);
    assert!((u0 - u1).abs() < 1e-9 && (v0 - v1).abs() < 1e-9);
    assert!((heading_rotation(1.0, 0.0) + std::f64::consts::FRAC_PI_2).abs() < 1e-12);
    assert_eq!(heading_rotation(f64::NAN, 0.0), 0.0);

    assert_eq!(format_distance(42.4), "42 m");
    assert_eq!(format_distance(2500.0), "2.5 km");
    assert!((route_distance_m(&[(0.0, 0.0), (0.001, 0.0), (0.001, 0.001)]) - 49.152).abs() < 1e-6);
    assert_eq!(
        nearest_point(&[(0, 100.0, 0.0), (1, 3.0, 4.0), (2, 50.0, 0.0)], 0.0, 0.0),
        Some(1)
    );
    let pts = [(0, 0.0, 100.0), (1, 2.0, 30.0), (2, 0.0, -5.0), (3, 20.0, 5.0)];
    assert_eq!(aimed_point(&pts, 0.0, 0.0, 0.0, 1.0, 500.0, 15.0), Some(1));
    assert_eq!(hit_test(&pts, 0.0, 100.0, 10.0), Some(0));

    let mut trail = PlayerTrail::default();
    assert!(trail.record(0.5, 0.5));
    assert!(!trail.record(0.5, 0.5));
    assert!(trail.record(0.5 + 10.0 / WORLD_SIZE, 0.5));
    assert_eq!(trail.len(), 2);
    assert!(trail.record(0.9, 0.9));
    assert_eq!(trail.len(), 1);

    let mut nan_cam = Camera { zoom: f64::NAN, center_u: f64::NAN, center_v: f64::NAN, rotation: 0.0 };
    nan_cam.clamp();
    assert_eq!(nan_cam, Camera::default());
    assert_eq!(tile_bounds(40), tile_bounds(MAX_TILE_ZOOM));
    assert_eq!(hit_test(&[(0, 0.0, 0.0)], 0.0, 0.0, -10.0), None);
    assert_eq!(aimed_point(&[(0, 0.0, 0.0)], 0.0, 0.0, 0.0, 1.0, 50.0, 30.0), Some(0));
    assert_eq!(
        aimed_point(&[(0, 0.0, 12.0), (1, 0.0, 40.0)], 0.0, 0.0, 0.0, 5.0, 50.0, 30.0),
        Some(0)
    );
    assert_eq!(format_distance(999.6), "1.0 km");

    println!("coords smoke: ok");
}
