use super::*;

#[derive(Clone)]
struct FakeRoute {
    len: f32,
    count: i32,
    end: Point,
    points: Vec<(f32, f32)>,
}

fn route(len: f32, end: Point) -> FakeRoute {
    FakeRoute {
        len,
        count: 10,
        end,
        points: vec![(0.0, 0.0), (end.x, end.y)],
    }
}

fn pt(x: f32, y: f32) -> Point {
    Point { x, y, z: 0.0 }
}

struct FakeHost {
    now_ms: u64,
    cfg: Option<bool>,
    fresh_job: Option<String>,
    has_job: bool,
    pin: Option<Point>,
    waypoint_active: bool,
    slot0: Option<FakeRoute>,
    trial: Option<FakeRoute>,
    trial_busy: bool,
    trial_preempted: bool,
    allow_helper: bool,
    helper_pos: Option<Point>,
    answered: bool,
    asks: Vec<(Slot, bool, bool)>,
    stops: usize,
    exports: Vec<(f32, bool)>,
    clears: usize,
    logs: Vec<String>,
}

impl FakeHost {
    fn new() -> Self {
        Self {
            now_ms: 1000,
            cfg: None,
            fresh_job: None,
            has_job: false,
            pin: Some(pt(0.0, 0.0)),
            waypoint_active: true,
            slot0: None,
            trial: None,
            trial_busy: false,
            trial_preempted: false,
            allow_helper: true,
            helper_pos: None,
            answered: false,
            asks: Vec::new(),
            stops: 0,
            exports: Vec::new(),
            clears: 0,
            logs: Vec::new(),
        }
    }

    fn reset_events(&mut self) {
        self.asks.clear();
        self.stops = 0;
        self.exports.clear();
        self.clears = 0;
        self.logs.clear();
    }

    fn start_fastest_on(&mut self, p: &mut Planner, baseline_len: f32) {
        self.now_ms = 1000;
        self.cfg = Some(true);
        self.fresh_job = Some("job1".into());
        p.step(self);
        self.now_ms = 1100;
        self.slot0 = Some(route(baseline_len, pt(0.0, 0.0)));
        self.reset_events();
        p.step(self);
        // Synchronous RouteHost creates helper and begins trial 0 on the same tick.
        assert!(self.helper_pos.is_some());
        assert_eq!(self.asks, vec![(Slot::Trial, true, true)]);
        self.trial_busy = true;
        self.reset_events();
    }
}

impl RouteHost for FakeHost {
    fn now_ms(&self) -> u64 { self.now_ms }
    fn poll_cfg(&mut self) -> Option<bool> { self.cfg.take() }
    fn take_fresh_job(&mut self) -> Option<String> {
        let j = self.fresh_job.take();
        if j.is_some() {
            self.has_job = true;
        }
        j
    }
    fn clear_job(&mut self) { self.has_job = false; }
    fn job_pin(&self) -> Option<Point> { self.pin }
    fn waypoint_active(&self) -> bool { self.waypoint_active }
    fn route_meta(&self, slot: Slot) -> Option<(i32, f32)> {
        let r = match slot {
            Slot::Waypoint => self.slot0.as_ref()?,
            Slot::Trial => self.trial.as_ref()?,
        };
        Some((r.count, r.len))
    }
    fn route_end(&self, slot: Slot) -> Option<Point> {
        match slot {
            Slot::Waypoint => self.slot0.as_ref().map(|r| r.end),
            Slot::Trial => self.trial.as_ref().map(|r| r.end),
        }
    }
    fn read_route_points(&self, slot: Slot, out: &mut Vec<(f32, f32)>) {
        let pts = match slot {
            Slot::Waypoint => self.slot0.as_ref().map(|r| r.points.as_slice()).unwrap_or(&[]),
            Slot::Trial => self.trial.as_ref().map(|r| r.points.as_slice()).unwrap_or(&[]),
        };
        out.clear();
        out.extend_from_slice(pts);
    }
    fn trial_busy(&self) -> bool { self.trial_busy }
    fn trial_preempted(&self) -> bool { self.trial_preempted }
    fn clear_preempted(&mut self) { self.trial_preempted = false; }
    fn ask(&mut self, slot: Slot, use_helper: bool, fastest: bool) {
        self.asks.push((slot, use_helper, fastest));
        if slot == Slot::Trial {
            self.trial = None;
            self.trial_busy = true;
        }
    }
    fn stop_trial(&mut self) {
        self.stops += 1;
        self.trial = None;
        self.trial_busy = false;
    }
    fn set_answered(&mut self) { self.answered = true; }
    fn clear_answered(&mut self) { self.answered = false; }
    fn create_helper(&mut self, at: Point) -> bool {
        if self.allow_helper {
            self.helper_pos = Some(at);
            true
        } else {
            false
        }
    }
    fn move_helper(&mut self, to: Point) { self.helper_pos = Some(to); }
    fn drop_helper(&mut self) { self.helper_pos = None; }
    fn export_route(&mut self, _pin: Point, length_m: f32, game_fastest: bool, _pts: &[(f32, f32)]) {
        self.exports.push((length_m, game_fastest));
    }
    fn clear_export(&mut self) { self.clears += 1; }
    fn log(&mut self, msg: &str) { self.logs.push(msg.to_string()); }
}

#[test]
fn clear_gain_early_stop_exports_winner() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.start_fastest_on(&mut p, 1000.0);

    h.now_ms = 1300;
    h.trial = Some(route(700.0, pt(10.0, 0.0)));
    p.step(&mut h);

    assert!(h.answered);
    assert!(h.helper_pos.is_some());
    assert_eq!(h.asks, vec![(Slot::Waypoint, true, true)]);
    assert_eq!(h.exports, vec![(700.0, true)]);
    assert_eq!(h.stops, 1);
    assert!(h.logs.iter().any(|l| l.contains("improved route 1000 m -> 700 m")));
}

#[test]
fn improvement_accepted_stops_after_first_ring() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.start_fastest_on(&mut p, 1000.0);

    // 15% gain (150 m) is meaningful (>= 60 m & >= 10%) but below 25% clear-gain.
    h.now_ms = 1200;
    h.trial = Some(route(850.0, pt(5.0, 0.0)));
    p.step(&mut h);
    assert!(!h.answered, "continues scanning ring 1");
    assert_eq!(h.asks, vec![(Slot::Trial, true, true)]);

    for i in 1..K_DIRECTIONS {
        h.reset_events();
        h.now_ms = 1200 + (i as u64 + 1) * 100;
        h.trial = Some(route(990.0, pt(5.0, 0.0)));
        p.step(&mut h);
    }
    assert!(h.answered, "stops after ring 1 once meaningful gain found");
    assert_eq!(h.asks, vec![(Slot::Waypoint, true, true)]);
    assert_eq!(h.exports, vec![(850.0, true)]);
}

#[test]
fn below_threshold_trials_keep_baseline_and_drop_helper() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.start_fastest_on(&mut p, 1000.0);

    for i in 0..K_TRIALS {
        h.reset_events();
        h.now_ms = 1200 + (i as u64) * 100;
        h.trial = Some(route(960.0, pt(0.0, 0.0)));
        p.step(&mut h);
    }
    assert!(h.answered);
    assert!(h.helper_pos.is_none());
    assert!(h.exports.is_empty());
    assert!(h.logs.iter().any(|l| l.contains("kept fastest baseline")));
}

#[test]
fn endpoint_beyond_slack_is_rejected() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.start_fastest_on(&mut p, 1000.0);

    for i in 0..K_TRIALS {
        h.reset_events();
        h.now_ms = 1200 + (i as u64) * 100;
        h.trial = Some(route(500.0, pt(50.0, 0.0)));
        p.step(&mut h);
    }
    assert!(h.answered);
    assert!(h.helper_pos.is_none());
    assert!(h.exports.is_empty());
}

#[test]
fn trial_timeout_advances_to_next_trial() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.start_fastest_on(&mut p, 1000.0);

    h.now_ms = 3599;
    h.trial = None;
    p.step(&mut h);
    assert!(h.asks.is_empty());

    h.now_ms = 3600;
    p.step(&mut h);
    assert_eq!(h.asks, vec![(Slot::Trial, true, true)]);
}

#[test]
fn slot_busy_falls_back_to_slot0_without_interfering() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.cfg = Some(false);
    h.fresh_job = Some("j".into());
    p.step(&mut h);

    h.now_ms = 1100;
    h.slot0 = Some(route(1000.0, pt(0.0, 0.0)));
    h.trial_busy = true;
    h.reset_events();
    p.step(&mut h);

    assert!(h.asks.is_empty());
    assert_eq!(h.stops, 0);
    assert_eq!(h.exports, vec![(1000.0, false)]);
}

#[test]
fn preemption_aborts_trial_drops_helper_and_clears_when_slot_frees() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.start_fastest_on(&mut p, 1000.0);

    h.now_ms = 1300;
    h.trial_busy = true;
    h.trial_preempted = true;
    p.step(&mut h);
    assert!(h.helper_pos.is_none(), "preemption during Trial drops unvalidated helper");
    assert!(h.trial_preempted, "preempted flag stays set while foreign route busy");
    assert_eq!(h.stops, 0, "never stops a preempted foreign route");

    h.now_ms = 1400;
    h.trial_busy = false;
    p.step(&mut h);
    assert!(!h.trial_preempted, "clears preempted once slot 3 frees");
}

#[test]
fn orphan_trial_slot_is_reclaimed() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.cfg = Some(false);
    h.fresh_job = Some("j".into());
    p.step(&mut h);

    h.now_ms = 1100;
    h.slot0 = Some(route(1000.0, pt(0.0, 0.0)));
    h.reset_events();
    p.step(&mut h);
    assert_eq!(h.asks, vec![(Slot::Trial, false, true)]);

    // AppBaseline times out; slot 3 stops and stays owned-idle so it can be reclaimed even if busy.
    h.now_ms = 3600;
    h.trial = None;
    h.reset_events();
    p.step(&mut h);
    assert_eq!(h.stops, 1);

    // Idle refresh sees slot0 signature change while slot 3 still appears busy -> reclaims it.
    h.now_ms = 4300;
    h.slot0 = Some(route(900.0, pt(0.0, 0.0)));
    h.trial_busy = true;
    h.reset_events();
    p.step(&mut h);
    assert_eq!(h.stops, 1);
    assert_eq!(h.asks, vec![(Slot::Trial, false, true)]);
}

#[test]
fn fastest_off_short_baseline_stops_trial_slot() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.cfg = Some(false);
    h.fresh_job = Some("j".into());
    p.step(&mut h);

    h.now_ms = 1100;
    h.slot0 = Some(route(100.0, pt(0.0, 0.0)));
    h.reset_events();
    p.step(&mut h);
    assert_eq!(h.asks, vec![(Slot::Trial, false, true)]);

    h.now_ms = 1200;
    h.trial = Some(route(100.0, pt(0.0, 0.0)));
    h.reset_events();
    p.step(&mut h);
    assert_eq!(h.stops, 1);
    assert!(h.answered);
    assert_eq!(h.exports, vec![(100.0, false)]);
}

#[test]
fn fastest_off_baseline_and_idle_refresh() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.cfg = Some(false);
    h.fresh_job = Some("j".into());
    p.step(&mut h);

    h.now_ms = 1100;
    h.slot0 = Some(route(1000.0, pt(0.0, 0.0)));
    h.reset_events();
    p.step(&mut h);
    assert_eq!(h.asks, vec![(Slot::Trial, false, true)]);

    h.now_ms = 1200;
    h.trial = Some(route(950.0, pt(0.0, 0.0)));
    h.reset_events();
    p.step(&mut h);
    assert_eq!(h.exports, vec![(950.0, false)]);
    assert!(h.helper_pos.is_some());

    // Winning trial -> helper kept, slot 0 NOT overridden in fastest=off mode.
    h.now_ms = 1400;
    h.trial = Some(route(600.0, pt(10.0, 0.0)));
    h.reset_events();
    p.step(&mut h);
    assert!(h.asks.is_empty(), "fastest=off must not touch slot 0");
    assert_eq!(h.exports, vec![(600.0, false)]);
    assert!(h.helper_pos.is_some());

    // After 600 ms and a slot0 signature change, idle refresh asks slot 3 with helper.
    h.now_ms = 2100;
    h.slot0 = Some(route(900.0, pt(0.0, 0.0)));
    h.reset_events();
    p.step(&mut h);
    assert_eq!(h.asks, vec![(Slot::Trial, true, true)]);

    h.now_ms = 2200;
    h.trial = Some(route(550.0, pt(10.0, 0.0)));
    h.reset_events();
    p.step(&mut h);
    assert_eq!(h.exports, vec![(550.0, false)]);
    assert_eq!(h.stops, 1);
}

#[test]
fn helper_creation_failure_stops_trial_and_answers_job() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.allow_helper = false;
    h.cfg = Some(false);
    h.fresh_job = Some("j".into());
    p.step(&mut h);

    h.now_ms = 1100;
    h.slot0 = Some(route(1000.0, pt(0.0, 0.0)));
    p.step(&mut h);

    h.now_ms = 1200;
    h.trial = Some(route(950.0, pt(0.0, 0.0)));
    h.reset_events();
    p.step(&mut h);
    assert!(h.answered);
    assert_eq!(h.stops, 1);
    assert!(h.helper_pos.is_none());
}

#[test]
fn pin_moved_over_ten_metres_refreshes_slot0() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.cfg = Some(true);
    h.fresh_job = Some("j".into());
    p.step(&mut h);

    h.now_ms = 1100;
    h.slot0 = Some(route(100.0, pt(0.0, 0.0))); // short -> immediately Idle
    p.step(&mut h);
    assert!(h.answered);

    // Step at 60 FPS past the 350 ms export cadence so a shared timer would starve.
    h.pin = Some(pt(15.0, 0.0));
    h.reset_events();
    let mut now = 1116;
    while now <= 1700 {
        h.now_ms = now;
        p.step(&mut h);
        if !h.asks.is_empty() {
            break;
        }
        now += 16;
    }
    assert!(!h.answered);
    assert_eq!(h.clears, 1);
    assert_eq!(h.asks, vec![(Slot::Waypoint, false, true)]);
}

#[test]
fn clear_gain_does_not_abort_below_min_gain_on_short_route() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.start_fastest_on(&mut p, 200.0);

    // Trial 0 saves 55 m (> 25% of 200 m, but < 60 m K_MIN_GAIN) — must keep searching.
    h.reset_events();
    h.now_ms = 1200;
    h.trial = Some(route(145.0, pt(0.0, 0.0)));
    p.step(&mut h);
    assert!(!h.answered, "must not abort early below K_MIN_GAIN");
    assert_eq!(h.asks, vec![(Slot::Trial, true, true)]);

    // Trial 1 saves 80 m (>= K_MIN_GAIN and > 25%) — early stop and adopt it.
    h.reset_events();
    h.now_ms = 1300;
    h.trial = Some(route(120.0, pt(0.0, 0.0)));
    p.step(&mut h);
    assert!(h.answered);
    assert_eq!(h.exports, vec![(120.0, true)]);
}

#[test]
fn config_toggled_mid_trial_restarts_baseline() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.start_fastest_on(&mut p, 1000.0);

    h.now_ms = 1300;
    h.cfg = Some(false);
    p.step(&mut h);
    assert!(h.helper_pos.is_none());
    assert_eq!(h.stops, 1);
    assert_eq!(h.asks, vec![(Slot::Waypoint, false, false)]);
    assert!(h.logs.iter().any(|l| l.contains("in-game route cfg -> off (legal)")));
}

#[test]
fn waypoint_cleared_mid_trial_stops_and_clears() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.start_fastest_on(&mut p, 1000.0);

    h.now_ms = 1300;
    h.waypoint_active = false;
    p.step(&mut h);
    assert!(!h.has_job);
    assert!(h.helper_pos.is_none());
    assert_eq!(h.stops, 1);
    assert_eq!(h.clears, 1);
}

#[test]
fn fresh_job_during_trial_switches_job() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.start_fastest_on(&mut p, 1000.0);

    h.now_ms = 1300;
    h.fresh_job = Some("job2".into());
    p.step(&mut h);
    assert!(h.helper_pos.is_none());
    assert_eq!(h.stops, 1);
    assert_eq!(h.clears, 1);
    assert!(h.logs.iter().any(|l| l.contains("new waypoint job2")));
}

#[test]
fn helper_math_covers_rings_gain_and_driving_compensation() {
    // Eastbound road -> perpendicular probes are north (+Y) and south (-Y).
    let perp = end_perp_dir(&[(0.0, 0.0), (100.0, 0.0)]);
    assert!(perp.0.abs() < 1e-4 && (perp.1 - 1.0).abs() < 1e-4);

    // Tiny end stub (< 5 m) is skipped in favor of the main approach segment.
    let perp_stub = end_perp_dir(&[(0.0, 0.0), (100.0, 0.0), (100.0, 1.0)]);
    assert!(perp_stub.0.abs() < 0.05 && perp_stub.1 > 0.99);

    // Degenerate/empty polylines fall back cleanly to +X/-X.
    assert_eq!(end_perp_dir(&[]), (1.0, 0.0));
    assert_eq!(end_perp_dir(&[(5.0, 5.0), (5.0, 5.0)]), (1.0, 0.0));

    let (x0, y0) = trial_offset(0, perp);
    let (x1, y1) = trial_offset(1, perp);
    assert!((x0 + x1).abs() < 1e-4 && (y0 + y1).abs() < 1e-4, "opposite sides first");
    assert!((x0.hypot(y0) - 16.0).abs() < 1e-4, "first ring is 16 m");
    let (x2, y2) = trial_offset(2, perp);
    assert!((x2.hypot(y2) - 30.0).abs() < 1e-4, "second ring is 30 m");

    assert!(is_meaningful_gain(600.0, 60.0));
    assert!(!is_meaningful_gain(600.0, 59.0));
    assert!(!is_meaningful_gain(1000.0, 99.0));
    assert!(is_meaningful_gain(1000.0, 100.0));
    // Long routes cap the required gain at K_MAX_MIN_GAIN (180 m).
    assert!(!is_meaningful_gain(5000.0, 179.0));
    assert!(is_meaningful_gain(5000.0, 180.0));
    assert!(!is_meaningful_gain(f32::NAN, 200.0));
    assert!(!is_meaningful_gain(1000.0, f32::NAN));

    assert_eq!(effective_trial_baseline(true, 1000.0, 1000.0, 820.0), 820.0);
    assert_eq!(effective_trial_baseline(false, 950.0, 1000.0, 900.0), 850.0);
}

#[test]
fn perpendicular_probes_orient_across_baseline_end_heading() {
    let mut p = Planner::new();
    let mut h = FakeHost::new();
    h.now_ms = 1000;
    h.cfg = Some(true);
    h.fresh_job = Some("job_dir".into());
    p.step(&mut h);

    // Approach heading east along +X to pin at (100, 0) -> trial 0 probes +16 Y, trial 1 probes -16 Y.
    h.now_ms = 1100;
    h.pin = Some(pt(100.0, 0.0));
    h.slot0 = Some(FakeRoute {
        len: 1000.0,
        count: 2,
        end: pt(100.0, 0.0),
        points: vec![(0.0, 0.0), (100.0, 0.0)],
    });
    h.reset_events();
    p.step(&mut h);
    let pos0 = h.helper_pos.expect("trial 0 helper");
    assert!((pos0.x - 100.0).abs() < 1e-3 && (pos0.y - 16.0).abs() < 1e-3);

    h.now_ms = 1200;
    h.trial = Some(route(990.0, pt(100.0, 0.0)));
    p.step(&mut h);
    let pos1 = h.helper_pos.expect("trial 1 helper");
    assert!((pos1.x - 100.0).abs() < 1e-3 && (pos1.y + 16.0).abs() < 1e-3);
}
