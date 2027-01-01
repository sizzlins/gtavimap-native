//! Fastest GPS better-side ring search and slot-3 orchestration.

use crate::Point;

const K_RINGS: [f32; 2] = [16.0, 30.0];
const K_DIRECTIONS: usize = 4;
const K_TRIALS: usize = K_DIRECTIONS * K_RINGS.len();
const K_END_SLACK: f32 = 30.0;
const K_END_PENALTY: f32 = 2.0;
const K_MIN_GAIN: f32 = 60.0;
const K_MAX_MIN_GAIN: f32 = 180.0;
const K_MIN_GAIN_SHARE: f32 = 0.10;
const K_TOO_SHORT: f32 = 150.0;
const K_SHORT_TRIP_M: f32 = 1000.0;
const K_CLEAR_GAIN: f32 = 0.25;
const K_TRIAL_MS: u64 = 2500;
const K_HEADING_LOOKBACK_M: f32 = 5.0;

#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Slot {
    Waypoint = 0,
    Trial = 3,
}

pub(crate) trait RouteHost {
    fn now_ms(&self) -> u64;
    fn poll_cfg(&mut self) -> Option<bool>;
    fn take_fresh_job(&mut self) -> Option<String>;
    fn clear_job(&mut self);
    fn job_pin(&self) -> Option<Point>;
    fn waypoint_active(&self) -> bool;
    /// Ready route metadata `(point_count, length_m)` for `slot`, or `None` if not ready.
    fn route_meta(&self, slot: Slot) -> Option<(i32, f32)>;
    fn graph_active(&self) -> bool { false }
    fn take_shift_hint(&mut self, _slot: Slot, _pin: Point) -> Option<Point> { None }
    fn clear_shift_hints(&mut self) {}
    fn route_end(&self, slot: Slot) -> Option<Point>;
    fn read_route_points(&self, slot: Slot, out: &mut Vec<(f32, f32)>);
    fn trial_busy(&self) -> bool;
    fn trial_preempted(&self) -> bool;
    fn clear_preempted(&mut self);
    fn ask(&mut self, slot: Slot, use_helper: bool, fastest: bool, by_distance: bool);
    fn stop_trial(&mut self);
    fn set_answered(&mut self, by_distance: bool);
    fn clear_answered(&mut self);
    fn create_helper(&mut self, at: Point) -> bool;
    fn move_helper(&mut self, to: Point);
    fn drop_helper(&mut self);
    fn export_route(&mut self, pin: Point, length_m: f32, game_fastest: bool, points: &[(f32, f32)]);
    fn clear_export(&mut self);
    fn log(&mut self, msg: &str);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrialSlot {
    Foreign,
    OwnedIdle,
    OwnedActive,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TrialKind {
    Probe(usize),
    ShortAtPin,
}

struct BestTrial {
    point: Option<Point>,
    by_distance: bool,
    len: f32,
    gain: f32,
    points: Vec<(f32, f32)>,
}

struct TrialSearch {
    baseline_len: f32,
    baseline_end_dist: f32,
    slot0_start: f32,
    perp_dir: (f32, f32),
    include_short: bool,
    best: Option<BestTrial>,
    trial: usize,
    trial_began: u64,
    trials_began: u64,
}

impl TrialSearch {
    fn effective_baseline(&self, game_fastest: bool, host: &dyn RouteHost) -> f32 {
        let cur_slot0 = host
            .route_meta(Slot::Waypoint)
            .map_or(self.slot0_start, |(_, len)| len);
        effective_trial_baseline(game_fastest, self.baseline_len, self.slot0_start, cur_slot0)
    }
}

enum Phase {
    Idle,
    WaitBaseline,
    AppBaseline { began: u64 },
    Trial(TrialSearch),
    AppRefresh { began: u64 },
}

pub(crate) struct Planner {
    has_job: bool,
    has_helper: bool,
    best_by_distance: bool,
    phase: Phase,
    pin: Point,
    last_export_ms: u64,
    last_pin_check_ms: u64,
    last_slot0_sig: (i32, i32),
    game_fastest: Option<bool>,
    trial_slot: TrialSlot,
    scratch_pts: Vec<(f32, f32)>,
}

impl Planner {
    pub(crate) fn new() -> Self {
        Self {
            has_job: false,
            has_helper: false,
            best_by_distance: false,
            phase: Phase::Idle,
            pin: Point::default(),
            last_export_ms: 0,
            last_pin_check_ms: 0,
            last_slot0_sig: (0, 0),
            game_fastest: None,
            trial_slot: TrialSlot::Foreign,
            scratch_pts: Vec::new(),
        }
    }

    pub(crate) fn step(&mut self, host: &mut dyn RouteHost) {
        let now = host.now_ms();

        let mut cfg_changed = false;
        if let Some(want) = host.poll_cfg() {
            cfg_changed = self.game_fastest.is_some_and(|prev| prev != want);
            self.game_fastest = Some(want);
            if cfg_changed {
                host.log(&format!(
                    "in-game route cfg -> {} (fastest)",
                    if want { "on" } else { "off" }
                ));
            }
        }
        let game_fastest = self.game_fastest.unwrap_or(true);

        if host.trial_preempted() {
            self.trial_slot = TrialSlot::Foreign;
            if matches!(self.phase, Phase::Trial(_)) {
                self.drop_helper(host);
            }
            if matches!(self.phase, Phase::AppBaseline { .. } | Phase::Trial(_) | Phase::AppRefresh { .. }) {
                self.phase = Phase::Idle;
            }
            if !host.trial_busy() {
                host.clear_preempted();
            }
        }

        if let Some(tag) = host.take_fresh_job() {
            self.reset_active_search(host);
            self.has_job = true;
            self.phase = Phase::WaitBaseline;
            host.clear_export();
            host.log(&format!("new waypoint {tag} (game_fastest={game_fastest})"));
            return;
        }

        if !self.has_job {
            return;
        }

        if !host.waypoint_active() {
            self.reset_active_search(host);
            host.clear_shift_hints();
            self.phase = Phase::Idle;
            self.has_job = false;
            host.clear_job();
            host.clear_export();
            return;
        }

        if matches!(self.phase, Phase::Idle) && now.saturating_sub(self.last_pin_check_ms) >= 500 {
            self.last_pin_check_ms = now;
            if let Some(cur_pin) = host.job_pin() {
                if (cur_pin.x - self.pin.x).hypot(cur_pin.y - self.pin.y) > 10.0 {
                    self.reset_active_search(host);
                    host.clear_shift_hints();
                    host.clear_export();
                    host.ask(Slot::Waypoint, false, game_fastest, false);
                    self.phase = Phase::WaitBaseline;
                    return;
                }
            }
        }

        if cfg_changed {
            self.reset_active_search(host);
            host.clear_shift_hints();
            host.ask(Slot::Waypoint, false, game_fastest, false);
            self.phase = Phase::WaitBaseline;
            return;
        }

        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::WaitBaseline => {
                let Some((s0_count, s0_len)) = host.route_meta(Slot::Waypoint) else {
                    self.phase = Phase::WaitBaseline;
                    return;
                };
                let Some(pin) = host.job_pin() else {
                    self.phase = Phase::WaitBaseline;
                    return;
                };
                self.pin = pin;
                self.last_pin_check_ms = now;
                self.last_slot0_sig = (s0_count, s0_len.round() as i32);
                if game_fastest {
                    self.export_slot(host, Slot::Waypoint, s0_len, true, now);
                    if let Some(end) = host.route_end(Slot::Waypoint) {
                        self.start_trials(host, s0_len, end, now, true);
                    } else {
                        host.set_answered(false);
                    }
                } else if self.try_ask_trial(host, false, false) {
                    self.phase = Phase::AppBaseline { began: now };
                } else {
                    self.export_slot(host, Slot::Waypoint, s0_len, false, now);
                }
            }
            Phase::AppBaseline { began } => {
                let Some((_, len)) = host.route_meta(Slot::Trial) else {
                    if now.saturating_sub(began) < K_TRIAL_MS {
                        self.phase = Phase::AppBaseline { began };
                    } else {
                        self.stop_our_trial(host);
                    }
                    return;
                };
                self.export_slot(host, Slot::Trial, len, false, now);
                if let Some(end) = host.route_end(Slot::Trial) {
                    self.start_trials(host, len, end, now, false);
                } else {
                    self.stop_our_trial(host);
                    host.set_answered(false);
                }
            }
            Phase::Trial(mut s) => {
                if game_fastest {
                    self.maybe_export_slot0(host, now, 500);
                }
                let trial_meta = host.route_meta(Slot::Trial);
                if trial_meta.is_none() && now.saturating_sub(s.trial_began) < K_TRIAL_MS {
                    self.phase = Phase::Trial(s);
                    return;
                }
                let cur_base = s.effective_baseline(game_fastest, host);
                let mut clear_gain = false;
                if let Some((_, len)) = trial_meta {
                    if let Some(end) = host.route_end(Slot::Trial) {
                        let end_dist = (end.x - self.pin.x).hypot(end.y - self.pin.y);
                        let prev_gain = s.best.as_ref().map_or(0.0, |b| b.gain);
                        // Charge 2x any extra gap from the pin so an offset probe needs a real
                        // detour win rather than edging out an exact-pin route by stopping short.
                        let extra_end = (end_dist - s.baseline_end_dist).max(0.0);
                        let trial_gain = cur_base - (len + extra_end * K_END_PENALTY);
                        if end_dist <= s.baseline_end_dist + K_END_SLACK
                            && len > 0.0
                            && trial_gain > prev_gain
                        {
                            let mut points = Vec::new();
                            host.read_route_points(Slot::Trial, &mut points);
                            let kind = trial_kind(s.trial, s.include_short);
                            let (point, by_distance) = match kind {
                                Some(TrialKind::Probe(idx)) => (Some(self.trial_point(idx, s.perp_dir)), false),
                                Some(TrialKind::ShortAtPin) => (None, true),
                                None => (None, false),
                            };
                            s.best = Some(BestTrial {
                                point,
                                by_distance,
                                len,
                                gain: trial_gain,
                                points,
                            });
                            clear_gain = trial_gain >= K_MIN_GAIN && trial_gain > cur_base * K_CLEAR_GAIN;
                        }
                    }
                }
                let gain = is_meaningful_gain(cur_base, s.best.as_ref().map_or(0.0, |b| b.gain));
                s.trial += 1;
                let ring1_end = if s.include_short { K_DIRECTIONS + 1 } else { K_DIRECTIONS };
                if trial_kind(s.trial, s.include_short).is_some()
                    && !clear_gain
                    && !(gain && s.trial == ring1_end)
                {
                    self.begin_trial(host, s, now, game_fastest);
                } else {
                    self.finish_trials(host, s, now, game_fastest);
                }
            }
            Phase::AppRefresh { began } => {
                let Some((_, len)) = host.route_meta(Slot::Trial) else {
                    if now.saturating_sub(began) < K_TRIAL_MS {
                        self.phase = Phase::AppRefresh { began };
                    } else {
                        self.stop_our_trial(host);
                        self.last_export_ms = now;
                    }
                    return;
                };
                self.export_slot(host, Slot::Trial, len, false, now);
                self.stop_our_trial(host);
                self.last_export_ms = now;
            }
            Phase::Idle => {
                if game_fastest {
                    self.maybe_export_slot0(host, now, 350);
                } else if now.saturating_sub(self.last_export_ms) >= 600 {
                    if let Some((count, len)) = host.route_meta(Slot::Waypoint) {
                        let sig = (count, len.round() as i32);
                        if sig != self.last_slot0_sig && count >= 2 {
                            if self.try_ask_trial(host, self.has_helper, self.best_by_distance) {
                                self.last_slot0_sig = sig;
                                self.phase = Phase::AppRefresh { began: now };
                                return;
                            }
                        }
                        self.last_export_ms = now;
                    }
                }
            }
        }
    }

    fn reset_active_search(&mut self, host: &mut dyn RouteHost) {
        self.stop_our_trial(host);
        self.drop_helper(host);
        self.best_by_distance = false;
        host.clear_answered();
        self.last_slot0_sig = (0, 0);
    }

    fn export_slot(&mut self, host: &mut dyn RouteHost, slot: Slot, len: f32, game_fastest: bool, now: u64) {
        host.read_route_points(slot, &mut self.scratch_pts);
        if self.scratch_pts.len() >= 2 {
            host.export_route(self.pin, len, game_fastest, &self.scratch_pts);
            self.last_export_ms = now;
        }
    }

    fn maybe_export_slot0(&mut self, host: &mut dyn RouteHost, now: u64, interval_ms: u64) {
        if now.saturating_sub(self.last_export_ms) < interval_ms {
            return;
        }
        let Some((count, len)) = host.route_meta(Slot::Waypoint) else {
            return;
        };
        let sig = (count, len.round() as i32);
        if sig != self.last_slot0_sig && count >= 2 {
            host.read_route_points(Slot::Waypoint, &mut self.scratch_pts);
            if self.scratch_pts.len() >= 2 {
                host.export_route(self.pin, len, true, &self.scratch_pts);
                self.last_slot0_sig = sig;
            }
        }
        self.last_export_ms = now;
    }

    fn trial_point(&self, trial: usize, perp_dir: (f32, f32)) -> Point {
        let (dx, dy) = trial_offset(trial, perp_dir);
        Point {
            x: self.pin.x + dx,
            y: self.pin.y + dy,
            z: self.pin.z,
        }
    }

    fn stop_our_trial(&mut self, host: &mut dyn RouteHost) {
        if self.trial_slot == TrialSlot::OwnedActive && !host.trial_preempted() {
            host.stop_trial();
            self.trial_slot = TrialSlot::OwnedIdle;
        }
    }

    fn drop_helper(&mut self, host: &mut dyn RouteHost) {
        if self.has_helper {
            host.drop_helper();
            self.has_helper = false;
        }
    }

    fn try_ask_trial(&mut self, host: &mut dyn RouteHost, use_helper: bool, by_distance: bool) -> bool {
        if host.trial_preempted() {
            return false;
        }
        let busy = host.trial_busy();
        if busy && self.trial_slot == TrialSlot::Foreign {
            return false;
        }
        if self.trial_slot == TrialSlot::OwnedActive || busy {
            host.stop_trial();
        }
        host.ask(Slot::Trial, use_helper, true, by_distance);
        self.trial_slot = TrialSlot::OwnedActive;
        true
    }

    fn start_trials(
        &mut self,
        host: &mut dyn RouteHost,
        baseline_len: f32,
        end: Point,
        now: u64,
        game_fastest: bool,
    ) {
        if host.graph_active() {
            if !self.has_helper {
                let slot = if game_fastest { Slot::Waypoint } else { Slot::Trial };
                if let Some(target) = host.take_shift_hint(slot, self.pin) {
                    if host.create_helper(target) {
                        self.has_helper = true;
                        if game_fastest {
                            host.set_answered(false);
                            self.stop_our_trial(host);
                            host.ask(Slot::Waypoint, true, true, false);
                            return;
                        } else if self.try_ask_trial(host, true, false) {
                            host.set_answered(false);
                            self.phase = Phase::AppRefresh { began: now };
                            return;
                        } else {
                            self.drop_helper(host);
                        }
                    } else {
                        host.log("graph shift helper blip unavailable; keeping exact pin");
                    }
                }
            }
            self.stop_our_trial(host);
            host.set_answered(false);
            return;
        }
        if baseline_len < K_TOO_SHORT {
            self.stop_our_trial(host);
            host.set_answered(false);
            return;
        }
        if !host.create_helper(self.pin) {
            host.log("helper blip unavailable; kept baseline");
            self.stop_our_trial(host);
            host.set_answered(false);
            return;
        }
        self.has_helper = true;
        let slot0_start = host
            .route_meta(Slot::Waypoint)
            .map_or(baseline_len, |(_, len)| len);
        let search = TrialSearch {
            baseline_len,
            baseline_end_dist: (end.x - self.pin.x).hypot(end.y - self.pin.y),
            slot0_start,
            perp_dir: end_perp_dir(&self.scratch_pts),
            include_short: baseline_len < K_SHORT_TRIP_M,
            best: None,
            trial: 0,
            trial_began: now,
            trials_began: now,
        };
        self.begin_trial(host, search, now, game_fastest);
    }

    fn begin_trial(
        &mut self,
        host: &mut dyn RouteHost,
        mut s: TrialSearch,
        now: u64,
        game_fastest: bool,
    ) {
        let Some(kind) = trial_kind(s.trial, s.include_short) else {
            self.finish_trials(host, s, now, game_fastest);
            return;
        };
        let started = match kind {
            TrialKind::Probe(idx) => {
                host.move_helper(self.trial_point(idx, s.perp_dir));
                self.try_ask_trial(host, true, false)
            }
            TrialKind::ShortAtPin => self.try_ask_trial(host, false, true),
        };
        if started {
            s.trial_began = now;
            self.phase = Phase::Trial(s);
        } else {
            self.finish_trials(host, s, now, game_fastest);
        }
    }

    fn finish_trials(
        &mut self,
        host: &mut dyn RouteHost,
        s: TrialSearch,
        now: u64,
        game_fastest: bool,
    ) {
        self.stop_our_trial(host);
        let elapsed = now.saturating_sub(s.trials_began) as f32 / 1000.0;
        let cur_base = s.effective_baseline(game_fastest, host);
        let Some(best) = s.best.as_ref().filter(|b| b.len > 0.0 && is_meaningful_gain(cur_base, b.gain)) else {
            let best_gain = s.best.as_ref().map_or(0.0, |b| b.gain);
            host.log(&format!(
                "kept fastest baseline {:.0} m (best gain {:.0} m, {:.1} s)",
                cur_base, best_gain, elapsed
            ));
            self.drop_helper(host);
            host.set_answered(false);
            return;
        };

        self.best_by_distance = best.by_distance;
        host.set_answered(best.by_distance);
        let reason = if let Some(pt) = best.point {
            if self.has_helper {
                host.move_helper(pt);
                if game_fastest {
                    host.ask(Slot::Waypoint, true, true, best.by_distance);
                }
            }
            let dist = (pt.x - self.pin.x).hypot(pt.y - self.pin.y);
            format!("aimed {dist:.0} m from pin")
        } else {
            self.drop_helper(host);
            if game_fastest {
                host.ask(Slot::Waypoint, false, true, best.by_distance);
            }
            "short-trip distance".to_string()
        };
        if best.points.len() >= 2 {
            host.export_route(self.pin, best.len, game_fastest, &best.points);
            self.last_export_ms = now;
        }
        host.log(&format!(
            "improved route {:.0} m -> {:.0} m ({reason}, game_fastest={}, {:.1} s)",
            s.baseline_len, best.len, game_fastest, elapsed
        ));
    }
}

/// Ordered trial schedule: inner perpendicular pair, optional short-trip distance probe at pin,
/// inner along-heading pair, then outer ring (+perp, -perp, +heading, -heading).
fn trial_kind(trial: usize, include_short: bool) -> Option<TrialKind> {
    if !include_short {
        return (trial < K_TRIALS).then_some(TrialKind::Probe(trial));
    }
    match trial {
        0 | 1 => Some(TrialKind::Probe(trial)),
        2 => Some(TrialKind::ShortAtPin),
        t if t <= K_TRIALS => Some(TrialKind::Probe(t - 1)),
        _ => None,
    }
}

/// Unit vector perpendicular (+90 deg) to the road heading at the end of `points`.
/// Walks back until a point at least `K_HEADING_LOOKBACK_M` away avoids stub jitter;
/// falls back to `(1.0, 0.0)` when the polyline is empty or degenerate.
fn end_perp_dir(points: &[(f32, f32)]) -> (f32, f32) {
    let Some(&(lx, ly)) = points.last() else {
        return (1.0, 0.0);
    };
    let mut best = (0.0f32, 0.0f32, 0.0f32);
    for &(px, py) in points[..points.len() - 1].iter().rev().take(16) {
        let dx = lx - px;
        let dy = ly - py;
        let mag = dx.hypot(dy);
        if mag.is_finite() && mag > best.2 {
            best = (dx, dy, mag);
            if mag >= K_HEADING_LOOKBACK_M {
                break;
            }
        }
    }
    if best.2 > 0.5 && best.2.is_finite() {
        (-best.1 / best.2, best.0 / best.2)
    } else {
        (1.0, 0.0)
    }
}

fn trial_offset(trial: usize, perp_dir: (f32, f32)) -> (f32, f32) {
    let (px, py) = perp_dir;
    // perp_dir is +90 deg CCW from road heading, so (py, -px) points along heading.
    let dirs = [(px, py), (-px, -py), (py, -px), (-py, px)];
    let ring = K_RINGS[trial / K_DIRECTIONS];
    let (dx, dy) = dirs[trial % K_DIRECTIONS];
    (dx * ring, dy * ring)
}

fn effective_trial_baseline(
    game_fastest: bool,
    baseline_len: f32,
    slot0_start: f32,
    cur_slot0: f32,
) -> f32 {
    if game_fastest && cur_slot0 > 0.0 {
        return cur_slot0;
    }
    let driven = (slot0_start - cur_slot0).max(0.0);
    (baseline_len - driven).max(1.0)
}

fn is_meaningful_gain(baseline_len: f32, gain: f32) -> bool {
    if !baseline_len.is_finite() || baseline_len <= 0.0 || !gain.is_finite() {
        return false;
    }
    let required = (baseline_len * K_MIN_GAIN_SHARE).clamp(K_MIN_GAIN, K_MAX_MIN_GAIN);
    gain >= required
}

#[cfg(test)]
#[path = "planner_tests.rs"]
mod tests;
