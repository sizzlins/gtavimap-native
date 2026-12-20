use super::*;

#[test]
fn aimed_point_picks_nearest_inside_cone() {
    // Facing North (+y): 0 is ahead/far, 1 ahead/near, 2 behind, 3 off to the side.
    let pts = [(0, 0.0, 100.0), (1, 2.0, 30.0), (2, 0.0, -5.0), (3, 20.0, 5.0)];
    assert_eq!(aimed_point(&pts, 0.0, 0.0, 0.0, 1.0, 500.0, 15.0), Some(1));
    assert_eq!(aimed_point(&pts, 0.0, 0.0, 0.0, 1.0, 20.0, 15.0), None);
    // Turning East picks up the side point.
    assert_eq!(aimed_point(&pts, 0.0, 0.0, 1.0, 0.0, 500.0, 15.0), Some(3));
}

#[test]
fn game_to_uv_maps_known_markers_inside_map() {
    let (u, v) = game_to_uv(-5027.0546875, 7038.17626953125);
    assert!((u - 0.441_28).abs() < 0.001, "u={u}");
    assert!((v - 0.255_28).abs() < 0.001, "v={v}");
    let (u2, v2) = game_to_uv(-2573.551, -3050.731);
    assert!((0.0..=1.0).contains(&u2) && (0.0..=1.0).contains(&v2));
}

#[test]
fn tile_bounds_match_cdn_grid() {
    assert_eq!(tile_bounds(8), (127, 127));
    assert_eq!(tile_bounds(9), (254, 255));
    assert_eq!(tile_bounds(10), (508, 511));
    assert_eq!(local_to_tile(10, 2, 2), (510, 510));
    // Zoom clamps at both ends instead of shifting past i32.
    assert_eq!(tile_bounds(0), (127, 127));
    assert_eq!(local_to_tile(0, 2, 2), (129, 129));
    assert_eq!(tile_bounds(MAX_TILE_ZOOM), (65024, 65535));
    assert_eq!(tile_bounds(33), tile_bounds(MAX_TILE_ZOOM));
    assert_eq!(tile_bounds(40), tile_bounds(MAX_TILE_ZOOM));
    assert_eq!(local_to_tile(40, 2, 2), local_to_tile(MAX_TILE_ZOOM, 2, 2));
}

#[test]
fn zoom_at_preserves_cursor_world_position() {
    let mut cam = Camera::default();
    let (vp_w, vp_h) = (1000.0, 800.0);
    let (cx, cy) = (320.0, 610.0);
    let (u0, v0) = cam.viewport_to_uv(cx, cy, vp_w, vp_h);
    cam.zoom_at(1.5, cx, cy, vp_w, vp_h);
    let (u1, v1) = cam.viewport_to_uv(cx, cy, vp_w, vp_h);
    assert!((u0 - u1).abs() < 1e-9);
    assert!((v0 - v1).abs() < 1e-9);

    cam.rotation = 0.73;
    let (u0, v0) = cam.viewport_to_uv(cx, cy, vp_w, vp_h);
    cam.zoom_at(-0.8, cx, cy, vp_w, vp_h);
    let (u1, v1) = cam.viewport_to_uv(cx, cy, vp_w, vp_h);
    assert!((u0 - u1).abs() < 1e-9);
    assert!((v0 - v1).abs() < 1e-9);
}

#[test]
fn rotation_round_trips_and_puts_look_heading_up() {
    let mut cam = Camera { rotation: 0.9, ..Camera::default() };
    let (vp_w, vp_h) = (1200.0, 800.0);
    let (sx, sy) = cam.uv_to_viewport(0.61, 0.37, vp_w, vp_h);
    let (u, v) = cam.viewport_to_uv(sx, sy, vp_w, vp_h);
    assert!((u - 0.61).abs() < 1e-12 && (v - 0.37).abs() < 1e-12);

    // Heading east (1, 0) must appear straight up on screen.
    cam.rotation = heading_rotation(1.0, 0.0);
    let (sx, sy) = cam.map_delta_to_screen(0.25, 0.0);
    assert!(sx.abs() < 1e-12 && sy < -0.24, "east={sx},{sy}");
    // Panning by screen pixels moves the map in the same rotated direction.
    let mut panned = cam;
    let (u0, v0) = cam.viewport_to_uv(500.0, 400.0, vp_w, vp_h);
    panned.pan_by_pixels(100.0, 0.0);
    let (u1, v1) = panned.viewport_to_uv(500.0, 400.0, vp_w, vp_h);
    let (du, dv) = panned.viewport_to_uv(600.0, 400.0, vp_w, vp_h);
    assert!((du - u0).abs() < 1e-12 && (dv - v0).abs() < 1e-12);
    assert!((u1 - u0).abs() > 1e-6 || (v1 - v0).abs() > 1e-6);
    assert_eq!(heading_rotation(f64::NAN, 0.0), 0.0);
    assert_eq!(heading_rotation(0.0, 0.0), 0.0);
}

#[test]
fn trail_records_only_past_threshold_caps_at_250_and_resets_on_teleport() {
    let mut t = PlayerTrail::default();
    assert!(t.record(0.5, 0.5));
    assert!(!t.record(0.5, 0.5)); // no movement
    let near_u = 0.5 + 2.0 / WORLD_SIZE; // 2 m < 5 m threshold
    assert!(!t.record(near_u, 0.5));
    let far_u = 0.5 + 10.0 / WORLD_SIZE; // 10 m from last recorded point
    assert!(t.record(far_u, 0.5));
    assert_eq!(t.len(), 2);

    // Ring buffer: 300 more points 10 m apart keep only the last 250.
    let mut u = far_u;
    for _ in 0..300 {
        u += 10.0 / WORLD_SIZE;
        assert!(t.record(u, 0.5));
    }
    assert_eq!(t.len(), TRAIL_MAX);
    assert_eq!(*t.points().back().unwrap(), (u, 0.5));

    // Teleport (>1 km) starts a fresh trail instead of a line across the map.
    assert!(t.record(0.9, 0.9));
    assert_eq!(t.len(), 1);
    t.clear();
    assert_eq!(t.len(), 0);
}

#[test]
fn distance_route_and_nearest_helpers() {
    // uv <-> game round trip
    let (gx, gy) = uv_to_game(0.25, 0.75);
    let (u, v) = game_to_uv(gx, gy);
    assert!((u - 0.25).abs() < 1e-12 && (v - 0.75).abs() < 1e-12);

    assert_eq!(format_distance(42.4), "42 m");
    assert_eq!(format_distance(1000.0), "1.0 km");
    assert_eq!(format_distance(2500.0), "2.5 km");

    // 0.001 uv = 24.576 m; two segments of that length.
    assert!((route_distance_m(&[(0.0, 0.0), (0.001, 0.0), (0.001, 0.001)]) - 49.152).abs() < 1e-6);
    assert_eq!(route_distance_m(&[(0.5, 0.5)]), 0.0);
    assert_eq!(route_distance_m(&[]), 0.0);

    assert_eq!(
        nearest_point(&[(0, 100.0, 0.0), (1, 3.0, 4.0), (2, 50.0, 0.0)], 0.0, 0.0),
        Some(1)
    );
    assert_eq!(nearest_point(&[], 0.0, 0.0), None);
}

#[test]
fn hit_test_picks_nearest_within_radius() {
    let pts = [(0, 100.0, 100.0), (1, 104.0, 103.0), (2, 130.0, 100.0)];
    assert_eq!(hit_test(&pts, 105.0, 104.0, 10.0), Some(1));
    assert_eq!(hit_test(&pts, 200.0, 200.0, 10.0), None);
}

#[test]
fn nan_inputs_do_not_poison_trail_or_nearest_helpers() {
    let mut trail = PlayerTrail::default();
    assert!(!trail.record(f64::NAN, 0.5));
    assert_eq!(trail.len(), 0);
    assert!(trail.record(0.5, 0.5));
    assert!(!trail.record(0.5, f64::INFINITY));
    assert_eq!(trail.len(), 1);

    assert_eq!(
        nearest_point(&[(0, f64::NAN, 0.0), (1, 10.0, 0.0)], 0.0, 0.0),
        Some(1)
    );
    assert_eq!(
        aimed_point(&[(0, f64::NAN, 0.0), (1, 0.0, 10.0)], 0.0, 0.0, 0.0, 1.0, 50.0, 30.0),
        Some(1)
    );
}

#[test]
fn camera_clamp_bounds_and_delta_rotation_are_consistent() {
    let mut cam = Camera { center_u: 2.0, center_v: -1.0, zoom: 99.0, rotation: f64::NAN };
    cam.clamp();
    assert_eq!((cam.center_u, cam.center_v), (1.0, 0.0));
    assert_eq!(cam.zoom, MAX_ZOOM);
    assert_eq!(cam.rotation, 0.0);
    cam.zoom = -5.0;
    cam.center_u = -2.0;
    cam.rotation = f64::INFINITY;
    cam.clamp();
    assert_eq!(cam.zoom, MIN_ZOOM);
    assert_eq!(cam.center_u, 0.0);
    assert_eq!(cam.rotation, 0.0);

    let cam = Camera { rotation: std::f64::consts::FRAC_PI_2, ..Camera::default() };
    let (sx, sy) = cam.map_delta_to_screen(1.0, 0.0); // east -> down after 90 deg clockwise
    assert!(sx.abs() < 1e-12 && (sy - 1.0).abs() < 1e-12);
    let (sx, sy) = cam.map_delta_to_screen(0.0, -1.0); // north -> right
    assert!((sx - 1.0).abs() < 1e-12 && sy.abs() < 1e-12);
    for (dx, dy) in [(0.3, -1.7), (-4.0, 2.0), (0.0, 0.0)] {
        let (sx, sy) = cam.map_delta_to_screen(dx, dy);
        let (bx, by) = cam.screen_delta_to_map(sx, sy);
        assert!((bx - dx).abs() < 1e-12 && (by - dy).abs() < 1e-12);
    }
}

#[test]
fn camera_clamp_recovers_from_nan_fields() {
    let mut cam = Camera { zoom: f64::NAN, center_u: f64::NAN, center_v: f64::NAN, rotation: f64::NAN };
    cam.clamp();
    assert_eq!(cam, Camera::default());

    let mut cam = Camera::default();
    cam.zoom_at(f64::NAN, 100.0, 100.0, 800.0, 600.0);
    assert_eq!(cam, Camera::default());

    let mut cam = Camera::default();
    cam.pan_by_pixels(f64::NAN, f64::NAN);
    assert_eq!(cam, Camera::default());
    assert!(format!("{:?}", Camera::default()).contains("Camera"));
}

#[test]
fn heading_rotation_handles_cardinals_diagonals_and_nonfinite_inputs() {
    assert_eq!(heading_rotation(0.0, 1.0), 0.0);
    assert!((heading_rotation(1.0, 0.0) + std::f64::consts::FRAC_PI_2).abs() < 1e-12);
    assert!((heading_rotation(1.0, 0.0) - heading_rotation(2.0, 0.0)).abs() < 1e-12);
    assert!((heading_rotation(-1.0, 0.0) - std::f64::consts::FRAC_PI_2).abs() < 1e-12);
    assert!((heading_rotation(0.0, -1.0).abs() - std::f64::consts::PI).abs() < 1e-12);
    let diag = heading_rotation(1.0, 1.0);
    assert!((diag + std::f64::consts::FRAC_PI_4).abs() < 1e-12);
    assert_eq!(heading_rotation(f64::NAN, 1.0), 0.0);
    assert_eq!(heading_rotation(0.0, f64::INFINITY), 0.0);
    assert_eq!(heading_rotation(0.0, 0.0), 0.0);
}

#[test]
fn pans_and_zooms_clamp_to_camera_bounds_and_preserve_rotation() {
    let (w, h) = (800.0, 600.0);
    let mut cam = Camera { rotation: 0.4, ..Camera::default() };
    cam.zoom_at(100.0, 123.0, 456.0, w, h);
    assert_eq!(cam.zoom, MAX_ZOOM);
    cam.zoom_at(-100.0, 123.0, 456.0, w, h);
    assert_eq!(cam.zoom, MIN_ZOOM);

    let mut panned = Camera { center_u: 0.5, center_v: 0.5, zoom: 12.0, rotation: 1.1 };
    panned.pan_by_pixels(-1e9, -1e9);
    assert!((0.0..=1.0).contains(&panned.center_u));
    assert!((0.0..=1.0).contains(&panned.center_v));
    panned.rotation = 0.0;
    panned.pan_by_pixels(-1e9, -1e9);
    assert_eq!((panned.center_u, panned.center_v), (1.0, 1.0));
    panned.pan_by_pixels(1e9, 1e9);
    assert_eq!((panned.center_u, panned.center_v), (0.0, 0.0));
}

#[test]
fn distance_format_boundaries_and_uv_game_roundtrip() {
    assert_eq!(format_distance(0.0), "0 m");
    assert_eq!(format_distance(999.4), "999 m");
    assert_eq!(format_distance(999.5), "1.0 km");
    assert_eq!(format_distance(999.6), "1.0 km");
    assert_eq!(format_distance(1000.0), "1.0 km");
    assert_eq!(format_distance(1500.0), "1.5 km");
    for &(u, v) in &[(0.0, 0.0), (0.25, 0.75), (1.0, 1.0), (0.999, 0.001)] {
        let (gx, gy) = uv_to_game(u, v);
        let (u2, v2) = game_to_uv(gx, gy);
        assert!((u2 - u).abs() < 1e-12 && (v2 - v).abs() < 1e-12);
    }
    let (gx, gy) = uv_to_game(0.0, 0.0);
    assert_eq!(game_to_uv(gx, gy), (0.0, 0.0));
    let (gx, gy) = uv_to_game(1.0, 1.0);
    assert_eq!(game_to_uv(gx, gy), (1.0, 1.0));
}

#[test]
fn nearest_and_hit_test_ties_and_radius_boundaries() {
    // Equal distance keeps the first candidate (strict `<` update).
    assert_eq!(nearest_point(&[(7, 3.0, 4.0), (8, -3.0, 4.0)], 0.0, 0.0), Some(7));
    assert_eq!(hit_test(&[(7, 5.0, 0.0), (8, -5.0, 0.0)], 0.0, 0.0, 5.0), Some(7));
    assert_eq!(hit_test(&[(1, 10.0, 0.0)], 0.0, 0.0, 10.0), Some(1));
    assert_eq!(hit_test(&[(1, 10.01, 0.0)], 0.0, 0.0, 10.0), None);
    // Zero radius still accepts an exact hit, but not a 1 px miss.
    assert_eq!(hit_test(&[(1, 0.0, 0.0)], 0.0, 0.0, 0.0), Some(1));
    assert_eq!(hit_test(&[(1, 1.0, 0.0)], 0.0, 0.0, 0.0), None);
    // Negative and NaN radii match nothing.
    assert_eq!(hit_test(&[(1, 0.0, 0.0)], 0.0, 0.0, -10.0), None);
    assert_eq!(hit_test(&[(1, 0.0, 0.0)], 0.0, 0.0, f64::NAN), None);
}

#[test]
fn aimed_point_enforces_range_angle_nearest_and_edge_cases() {
    // Exactly at max range is accepted; just outside is ignored.
    let at_limit = (0, 0.0, 50.0);
    let too_far = (1, 0.0, 50.01);
    assert_eq!(aimed_point(&[at_limit, too_far], 0.0, 0.0, 0.0, 1.0, 50.0, 15.0), Some(0));
    // Inside vs just outside a 30 degree half-angle cone.
    let (a, r) = (30.0f64.to_radians(), 10.0);
    let inside = (0, (a - 0.02).sin() * r, (a - 0.02).cos() * r);
    let outside = (1, (a + 0.02).sin() * r, (a + 0.02).cos() * r);
    assert_eq!(aimed_point(&[inside, outside], 0.0, 0.0, 0.0, 1.0, 50.0, 30.0), Some(0));
    // Closest point in the cone wins.
    assert_eq!(
        aimed_point(
            &[(0, 0.0, 40.0), (1, 0.0, 12.0), (2, 0.0, 25.0)],
            0.0, 0.0, 0.0, 1.0, 50.0, 30.0
        ),
        Some(1)
    );
    // A point on the player is inside the cone; beyond range or non-finite forward is skipped.
    assert_eq!(aimed_point(&[(0, 0.0, 0.0)], 0.0, 0.0, 0.0, 1.0, 50.0, 30.0), Some(0));
    assert_eq!(aimed_point(&[(0, 0.0, 100.0)], 0.0, 0.0, 0.0, 1.0, 50.0, 30.0), None);
    assert_eq!(aimed_point(&[(0, 0.0, 10.0)], 0.0, 0.0, f64::NAN, 1.0, 50.0, 30.0), None);
    // Non-unit forward vectors are normalized; zero vectors and negative limits match nothing.
    assert_eq!(
        aimed_point(&[(0, 0.0, 40.0), (1, 0.0, 12.0)], 0.0, 0.0, 0.0, 5.0, 50.0, 30.0),
        Some(1)
    );
    assert_eq!(aimed_point(&[(0, 0.0, 10.0)], 0.0, 0.0, 0.0, 0.0, 50.0, 30.0), None);
    assert_eq!(aimed_point(&[(0, 0.0, 10.0)], 0.0, 0.0, 0.0, 1.0, -1.0, 30.0), None);
    assert_eq!(aimed_point(&[(0, 0.0, 10.0)], 0.0, 0.0, 0.0, 1.0, 50.0, -1.0), None);
}

#[test]
fn trail_threshold_clear_and_teleport_reset_details() {
    let mut trail = PlayerTrail::default();
    trail.clear();
    assert_eq!(trail.len(), 0);
    assert!(trail.points().is_empty());
    assert!(trail.record(0.5, 0.5));
    // Exactly the 5 m minimum is recorded; just under is ignored.
    let under = 0.5 + (TRAIL_MIN_MOVE_M - 0.01) / WORLD_SIZE;
    let at = 0.5 + TRAIL_MIN_MOVE_M / WORLD_SIZE;
    assert!(!trail.record(under, 0.5));
    assert!(trail.record(at, 0.5));
    assert_eq!(trail.points().front().copied(), Some((0.5, 0.5)));
    assert_eq!(trail.points().back().copied(), Some((at, 0.5)));
    // Teleport over 1 km clears the old breadcrumb and starts from the new point.
    let jump = at + (TRAIL_RESET_M + 1.0) / WORLD_SIZE;
    assert!(trail.record(jump, 0.5));
    assert_eq!(trail.len(), 1);
    assert_eq!(trail.points().back().copied(), Some((jump, 0.5)));
    trail.clear();
    assert_eq!(trail.len(), 0);
}

#[test]
fn world_pixels_and_distance_m_match_geometry() {
    let cam8 = Camera { zoom: 8.0, ..Camera::default() };
    assert_eq!(cam8.world_pixels(), 256.0);
    let cam10 = Camera { zoom: 10.0, ..Camera::default() };
    assert_eq!(cam10.world_pixels(), 1024.0);
    assert_eq!(distance_m((0.0, 0.0), (3.0, 4.0)), 5.0);
    assert_eq!(distance_m((10.0, -20.0), (10.0, -20.0)), 0.0);
}
