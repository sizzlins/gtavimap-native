use super::Point;

pub(crate) type JobId = u64;
pub(crate) type HelperId = u64;

const K_RINGS: [f32; 2] = [14.0, 28.0];
const K_DIRECTIONS: usize = 8;
const K_TRIALS: usize = K_DIRECTIONS * K_RINGS.len();
const K_END_SLACK: f32 = 30.0;
const K_MIN_GAIN: f32 = 60.0;
const K_MIN_GAIN_SHARE: f32 = 0.10;
const K_TOO_SHORT: f32 = 150.0;
const K_CLEAR_GAIN: f32 = 0.25;
const K_TRIAL_MS: u64 = 2500;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Slot {
    Waypoint,
    Trial,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BlipRef {
    Job,
    Helper(HelperId),
}

#[derive(Debug)]
pub(crate) enum Action {
    Log(String),
    Ask {
        job: JobId,
        slot: Slot,
        target: BlipRef,
        fastest: bool,
    },
    StopRoute {
        slot: Slot,
    },
    ClearPreempted,
    SetAnswered {
        job: JobId,
    },
    CreateHelper {
        id: HelperId,
        at: Point,
    },
    DropHelper,
    MoveHelper {
        id: HelperId,
        to: Point,
    },
    ExportRoute {
        pin: Point,
        length_m: f32,
        game_fastest: bool,
        points: Vec<(f32, f32)>,
    },
    ClearExport,
}

#[derive(Clone, Debug)]
pub(crate) struct FreshJob {
    pub id: JobId,
    pub log_tag: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RouteObservation {
    pub ready: bool,
    pub length: f32,
    pub count: i32,
    pub end: Option<Point>,
    pub points: Vec<(f32, f32)>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Observation {
    pub now_ms: u64,
    pub cfg: Option<bool>,
    pub fresh_job: Option<FreshJob>,
    pub job_pin: Option<Point>,
    pub waypoint_active: bool,
    pub slot0: RouteObservation,
    pub trial: RouteObservation,
    pub trial_busy: bool,
    pub trial_preempted: bool,
    pub helper_present: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    WaitBaseline,
    AppBaseline,
    Trial,
    AppRefresh,
}

#[derive(Clone, Copy)]
enum HelperState {
    None,
    Creating(HelperId),
    Active(HelperId),
}

pub(crate) struct Planner {
    phase: Phase,
    job: Option<JobId>,
    pin: Point,
    best: Point,
    baseline_len: f32,
    baseline_end_dist: f32,
    slot0_at_trials_start: f32,
    best_gain: f32,
    best_len: f32,
    best_points: Vec<(f32, f32)>,
    trial: usize,
    trial_began: u64,
    trials_began: u64,
    clear: bool,
    last_export_ms: u64,
    last_slot0_sig: (i32, i32),
    game_fastest: bool,
    cfg_initialized: bool,
    trial_owned: bool,
    trial_slot_ours: bool,
    preempted: bool,
    helper: HelperState,
    begin_pending: bool,
    next_helper_id: u64,
}

impl Planner {
    pub(crate) fn new() -> Self {
        Self {
            phase: Phase::Idle,
            job: None,
            pin: Point::default(),
            best: Point::default(),
            baseline_len: 0.0,
            baseline_end_dist: 0.0,
            slot0_at_trials_start: 0.0,
            best_gain: 0.0,
            best_len: 0.0,
            best_points: Vec::new(),
            trial: 0,
            trial_began: 0,
            trials_began: 0,
            clear: false,
            last_export_ms: 0,
            last_slot0_sig: (0, 0),
            game_fastest: true,
            cfg_initialized: false,
            trial_owned: false,
            trial_slot_ours: false,
            preempted: false,
            helper: HelperState::None,
            begin_pending: false,
            next_helper_id: 1,
        }
    }

    pub(crate) fn step(&mut self, obs: Observation) -> Vec<Action> {
        let mut actions = Vec::new();
        let now = obs.now_ms;

        let mut cfg_changed = false;
        if let Some(want) = obs.cfg {
            cfg_changed = self.cfg_initialized && want != self.game_fastest;
            self.game_fastest = want;
            self.cfg_initialized = true;
            if cfg_changed {
                actions.push(Action::Log(format!(
                    "in-game route cfg -> {} (legal)",
                    if want { "on" } else { "off" }
                )));
            }
        }

        if let HelperState::Creating(id) = self.helper {
            if obs.helper_present {
                self.helper = HelperState::Active(id);
                self.begin_pending = true;
            } else {
                self.helper = HelperState::None;
            }
        }

        self.preempted = obs.trial_preempted;
        if self.preempted {
            self.trial_owned = false;
            self.trial_slot_ours = false;
            if matches!(self.phase, Phase::AppBaseline | Phase::Trial | Phase::AppRefresh) {
                self.phase = Phase::Idle;
                self.begin_pending = false;
            }
            if !obs.trial_busy {
                actions.push(Action::ClearPreempted);
                self.preempted = false;
            }
        }

        if let Some(fresh) = obs.fresh_job {
            self.stop_our_trial(&mut actions);
            self.drop_helper(&mut actions);
            self.phase = Phase::WaitBaseline;
            self.job = Some(fresh.id);
            self.best_points.clear();
            self.last_slot0_sig = (0, 0);
            actions.push(Action::ClearExport);
            actions.push(Action::Log(format!(
                "new waypoint {} (game_fastest={})",
                fresh.log_tag, self.game_fastest
            )));
            return actions;
        }

        let Some(job) = self.job else {
            return actions;
        };

        if !obs.waypoint_active {
            self.stop_our_trial(&mut actions);
            self.drop_helper(&mut actions);
            self.phase = Phase::Idle;
            self.job = None;
            self.best_points.clear();
            actions.push(Action::ClearExport);
            return actions;
        }

        if self.phase == Phase::Idle && now.saturating_sub(self.last_export_ms) >= 500 {
            if let Some(cur_pin) = obs.job_pin {
                if (cur_pin.x - self.pin.x).hypot(cur_pin.y - self.pin.y) > 10.0 {
                    self.stop_our_trial(&mut actions);
                    self.drop_helper(&mut actions);
                    self.best_points.clear();
                    self.last_slot0_sig = (0, 0);
                    actions.push(Action::ClearExport);
                    actions.push(Action::Ask {
                        job,
                        slot: Slot::Waypoint,
                        target: BlipRef::Job,
                        fastest: self.game_fastest,
                    });
                    self.phase = Phase::WaitBaseline;
                    return actions;
                }
            }
        }

        if cfg_changed {
            self.stop_our_trial(&mut actions);
            self.drop_helper(&mut actions);
            self.best_points.clear();
            self.last_slot0_sig = (0, 0);
            actions.push(Action::Ask {
                job,
                slot: Slot::Waypoint,
                target: BlipRef::Job,
                fastest: self.game_fastest,
            });
            self.phase = Phase::WaitBaseline;
            return actions;
        }

        match self.phase {
            Phase::WaitBaseline => {
                if !obs.slot0.ready {
                    return actions;
                }
                let Some(pin) = obs.job_pin else {
                    return actions;
                };
                self.pin = pin;
                let s0_count = obs.slot0.count;
                let s0_len = obs.slot0.length;
                self.last_slot0_sig = (s0_count, s0_len.round() as i32);
                if self.game_fastest {
                    if obs.slot0.points.len() >= 2 {
                        actions.push(Action::ExportRoute {
                            pin: self.pin,
                            length_m: s0_len,
                            game_fastest: true,
                            points: obs.slot0.points.clone(),
                        });
                        self.last_export_ms = now;
                    }
                    if let Some(end) = obs.slot0.end {
                        self.start_trials(s0_len, end, now, &obs, &mut actions);
                    } else {
                        actions.push(Action::SetAnswered { job });
                        self.phase = Phase::Idle;
                    }
                } else if self.try_ask_trial(BlipRef::Job, obs.trial_busy, &mut actions) {
                    self.trial_began = now;
                    self.phase = Phase::AppBaseline;
                } else {
                    if obs.slot0.points.len() >= 2 {
                        actions.push(Action::ExportRoute {
                            pin: self.pin,
                            length_m: s0_len,
                            game_fastest: false,
                            points: obs.slot0.points.clone(),
                        });
                        self.last_export_ms = now;
                    }
                    self.phase = Phase::Idle;
                }
            }
            Phase::AppBaseline => {
                let ready = obs.trial.ready;
                if !ready && now.saturating_sub(self.trial_began) < K_TRIAL_MS {
                    return actions;
                }
                if !ready {
                    self.stop_our_trial(&mut actions);
                    self.phase = Phase::Idle;
                    return actions;
                }
                let len = obs.trial.length;
                if obs.trial.points.len() >= 2 {
                    actions.push(Action::ExportRoute {
                        pin: self.pin,
                        length_m: len,
                        game_fastest: false,
                        points: obs.trial.points.clone(),
                    });
                    self.last_export_ms = now;
                }
                if let Some(end) = obs.trial.end {
                    self.start_trials(len, end, now, &obs, &mut actions);
                } else {
                    self.stop_our_trial(&mut actions);
                    actions.push(Action::SetAnswered { job });
                    self.phase = Phase::Idle;
                }
            }
            Phase::Trial => {
                if self.begin_pending {
                    self.begin_pending = false;
                    if let HelperState::Active(helper) = self.helper {
                        self.begin_trial(helper, now, &obs, &mut actions);
                    } else {
                        actions.push(Action::SetAnswered { job });
                        self.phase = Phase::Idle;
                    }
                    return actions;
                }
                let HelperState::Active(helper) = self.helper else {
                    self.helper = HelperState::None;
                    actions.push(Action::SetAnswered { job });
                    self.phase = Phase::Idle;
                    return actions;
                };

                if self.game_fastest
                    && now.saturating_sub(self.last_export_ms) >= 500
                    && obs.slot0.ready
                {
                    let count = obs.slot0.count;
                    let len = obs.slot0.length;
                    let sig = (count, len.round() as i32);
                    if sig != self.last_slot0_sig && count >= 2 && obs.slot0.points.len() >= 2 {
                        actions.push(Action::ExportRoute {
                            pin: self.pin,
                            length_m: len,
                            game_fastest: true,
                            points: obs.slot0.points.clone(),
                        });
                        self.last_slot0_sig = sig;
                    }
                    self.last_export_ms = now;
                }

                let ready = obs.trial.ready;
                if !ready && now.saturating_sub(self.trial_began) < K_TRIAL_MS {
                    return actions;
                }
                let cur_slot0 = if obs.slot0.ready {
                    obs.slot0.length
                } else {
                    self.slot0_at_trials_start
                };
                let cur_base = effective_trial_baseline(
                    self.game_fastest,
                    self.baseline_len,
                    self.slot0_at_trials_start,
                    cur_slot0,
                );
                if ready {
                    if let Some(end) = obs.trial.end {
                        let end_dist = (end.x - self.pin.x).hypot(end.y - self.pin.y);
                        if end_dist <= self.baseline_end_dist + K_END_SLACK {
                            let len = obs.trial.length;
                            let trial_gain = cur_base - len;
                            if len > 0.0 && trial_gain > self.best_gain {
                                self.best_gain = trial_gain;
                                self.best_len = len;
                                self.best = self.trial_point(self.trial);
                                self.best_points = obs.trial.points.clone();
                                self.clear = trial_gain > cur_base * K_CLEAR_GAIN;
                            }
                        }
                    }
                }
                let gain = is_meaningful_gain(cur_base, self.best_gain);
                self.trial += 1;
                if self.trial < K_TRIALS && !self.clear && !(gain && self.trial % K_DIRECTIONS == 0) {
                    self.begin_trial(helper, now, &obs, &mut actions);
                } else {
                    self.finish_trials(now, &obs, &mut actions);
                }
            }
            Phase::AppRefresh => {
                let ready = obs.trial.ready;
                if !ready && now.saturating_sub(self.trial_began) < K_TRIAL_MS {
                    return actions;
                }
                if ready && obs.trial.points.len() >= 2 {
                    actions.push(Action::ExportRoute {
                        pin: self.pin,
                        length_m: obs.trial.length,
                        game_fastest: false,
                        points: obs.trial.points.clone(),
                    });
                }
                self.stop_our_trial(&mut actions);
                self.last_export_ms = now;
                self.phase = Phase::Idle;
            }
            Phase::Idle => {
                if self.game_fastest {
                    if now.saturating_sub(self.last_export_ms) >= 350 && obs.slot0.ready {
                        let count = obs.slot0.count;
                        let len = obs.slot0.length;
                        let sig = (count, len.round() as i32);
                        if sig != self.last_slot0_sig && count >= 2 && obs.slot0.points.len() >= 2 {
                            actions.push(Action::ExportRoute {
                                pin: self.pin,
                                length_m: len,
                                game_fastest: true,
                                points: obs.slot0.points.clone(),
                            });
                            self.last_slot0_sig = sig;
                        }
                        self.last_export_ms = now;
                    }
                } else if now.saturating_sub(self.last_export_ms) >= 600 && obs.slot0.ready {
                    let count = obs.slot0.count;
                    let len = obs.slot0.length;
                    let sig = (count, len.round() as i32);
                    if sig != self.last_slot0_sig && count >= 2 {
                        let target = match self.helper {
                            HelperState::Active(id) => BlipRef::Helper(id),
                            _ => BlipRef::Job,
                        };
                        if self.try_ask_trial(target, obs.trial_busy, &mut actions) {
                            self.last_slot0_sig = sig;
                            self.trial_began = now;
                            self.phase = Phase::AppRefresh;
                            return actions;
                        }
                    }
                    self.last_export_ms = now;
                }
            }
        }
        actions
    }

    fn trial_point(&self, trial: usize) -> Point {
        let (dx, dy) = trial_offset(trial);
        Point {
            x: self.pin.x + dx,
            y: self.pin.y + dy,
            z: self.pin.z,
        }
    }

    fn stop_our_trial(&mut self, actions: &mut Vec<Action>) {
        if should_stop_trial_slot(self.trial_owned, self.preempted) {
            actions.push(Action::StopRoute { slot: Slot::Trial });
        }
        self.trial_owned = false;
    }

    fn drop_helper(&mut self, actions: &mut Vec<Action>) {
        actions.push(Action::DropHelper);
        self.helper = HelperState::None;
        self.begin_pending = false;
    }

    fn begin_trial(&mut self, helper: HelperId, now: u64, obs: &Observation, actions: &mut Vec<Action>) {
        actions.push(Action::MoveHelper {
            id: helper,
            to: self.trial_point(self.trial),
        });
        if self.try_ask_trial(BlipRef::Helper(helper), obs.trial_busy, actions) {
            self.trial_began = now;
        } else {
            self.finish_trials(now, obs, actions);
        }
    }

    fn try_ask_trial(&mut self, target: BlipRef, busy: bool, actions: &mut Vec<Action>) -> bool {
        if !can_claim_trial_state(self.trial_owned, self.trial_slot_ours, self.preempted, busy) {
            return false;
        }
        if self.trial_owned || busy {
            actions.push(Action::StopRoute { slot: Slot::Trial });
        }
        let Some(job) = self.job else {
            return false;
        };
        actions.push(Action::Ask {
            job,
            slot: Slot::Trial,
            target,
            fastest: true,
        });
        self.trial_owned = true;
        self.trial_slot_ours = true;
        true
    }

    fn start_trials(
        &mut self,
        baseline_len: f32,
        end: Point,
        now: u64,
        obs: &Observation,
        actions: &mut Vec<Action>,
    ) {
        self.baseline_len = baseline_len;
        self.baseline_end_dist = (end.x - self.pin.x).hypot(end.y - self.pin.y);
        if baseline_len < K_TOO_SHORT {
            if let Some(job) = self.job {
                actions.push(Action::SetAnswered { job });
            }
            self.phase = Phase::Idle;
            return;
        }
        let id = self.next_helper_id;
        self.next_helper_id += 1;
        actions.push(Action::CreateHelper { id, at: self.pin });
        self.helper = HelperState::Creating(id);
        self.begin_pending = false;
        self.slot0_at_trials_start = if obs.slot0.ready {
            obs.slot0.length
        } else {
            baseline_len
        };
        self.best_gain = 0.0;
        self.best_len = 0.0;
        self.best_points.clear();
        self.trial = 0;
        self.clear = false;
        self.trials_began = now;
        self.phase = Phase::Trial;
    }

    fn finish_trials(&mut self, now: u64, obs: &Observation, actions: &mut Vec<Action>) {
        self.stop_our_trial(actions);
        self.phase = Phase::Idle;
        let elapsed = now.saturating_sub(self.trials_began) as f32 / 1000.0;
        let cur_slot0 = if obs.slot0.ready {
            obs.slot0.length
        } else {
            self.slot0_at_trials_start
        };
        let cur_base = effective_trial_baseline(
            self.game_fastest,
            self.baseline_len,
            self.slot0_at_trials_start,
            cur_slot0,
        );
        if self.best_len <= 0.0 || !is_meaningful_gain(cur_base, self.best_gain) {
            actions.push(Action::Log(format!(
                "kept fastest baseline {:.0} m (best gain {:.0} m, {:.1} s)",
                cur_base, self.best_gain, elapsed
            )));
            self.drop_helper(actions);
            if let Some(job) = self.job {
                actions.push(Action::SetAnswered { job });
            }
            return;
        }

        let helper = match self.helper {
            HelperState::Active(id) => Some(id),
            _ => None,
        };
        if let Some(job) = self.job {
            actions.push(Action::SetAnswered { job });
        }
        if let Some(id) = helper {
            actions.push(Action::MoveHelper {
                id,
                to: self.best,
            });
            if self.game_fastest {
                if let Some(job) = self.job {
                    actions.push(Action::Ask {
                        job,
                        slot: Slot::Waypoint,
                        target: BlipRef::Helper(id),
                        fastest: true,
                    });
                }
            }
        }
        if self.best_points.len() >= 2 {
            actions.push(Action::ExportRoute {
                pin: self.pin,
                length_m: self.best_len,
                game_fastest: self.game_fastest,
                points: self.best_points.clone(),
            });
            self.last_export_ms = now;
        }
        let dist = (self.best.x - self.pin.x).hypot(self.best.y - self.pin.y);
        actions.push(Action::Log(format!(
            "improved route {:.0} m -> {:.0} m (aimed {:.0} m from pin, game_fastest={}, {:.1} s)",
            self.baseline_len, self.best_len, dist, self.game_fastest, elapsed
        )));
    }
}

fn trial_offset(trial: usize) -> (f32, f32) {
    const ORDER: [usize; K_DIRECTIONS] = [0, 4, 2, 6, 1, 5, 3, 7];
    let ring = K_RINGS[trial / K_DIRECTIONS];
    let angle = std::f32::consts::TAU * (ORDER[trial % K_DIRECTIONS] as f32) / (K_DIRECTIONS as f32);
    (ring * angle.cos(), ring * angle.sin())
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
    baseline_len > 0.0 && gain >= K_MIN_GAIN && gain >= baseline_len * K_MIN_GAIN_SHARE
}

fn can_claim_trial_slot(trial_owned: bool, preempted: bool, slot_busy: bool) -> bool {
    !preempted && (trial_owned || !slot_busy)
}

fn can_claim_trial_state(
    trial_owned: bool,
    trial_slot_ours: bool,
    preempted: bool,
    slot_busy: bool,
) -> bool {
    can_claim_trial_slot(trial_owned || trial_slot_ours, preempted, slot_busy)
}

fn should_stop_trial_slot(trial_owned: bool, preempted: bool) -> bool {
    trial_owned && !preempted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f32, y: f32) -> Point {
        Point { x, y, z: 0.0 }
    }

    fn base_obs(now: u64) -> Observation {
        Observation {
            now_ms: now,
            waypoint_active: true,
            ..Observation::default()
        }
    }

    fn route_ready(len: f32, end: Point) -> RouteObservation {
        RouteObservation {
            ready: true,
            length: len,
            count: 4,
            end: Some(end),
            points: vec![(0.0, 0.0), (end.x, end.y)],
        }
    }

    fn logs(actions: &[Action]) -> Vec<&str> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::Log(s) => Some(s.as_str()),
                _ => None,
            })
            .collect()
    }

    fn helper_id(actions: &[Action]) -> HelperId {
        actions
            .iter()
            .find_map(|a| match a {
                Action::CreateHelper { id, .. } => Some(*id),
                _ => None,
            })
            .expect("expected CreateHelper")
    }

    fn has_ask(actions: &[Action], slot: Slot, target: BlipRef, fastest: bool) -> bool {
        actions.iter().any(|a| {
            matches!(
                a,
                Action::Ask { slot: s, target: t, fastest: f, .. }
                    if *s == slot && *t == target && *f == fastest
            )
        })
    }

    fn setup_fastest_on(p: &mut Planner, baseline_len: f32) -> HelperId {
        let a = p.step(Observation {
            cfg: Some(true),
            fresh_job: Some(FreshJob { id: 1, log_tag: "abc".into() }),
            job_pin: Some(pt(0.0, 0.0)),
            ..base_obs(1000)
        });
        assert_eq!(logs(&a), vec!["new waypoint abc (game_fastest=true)"]);
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(baseline_len, pt(baseline_len, 0.0)),
            ..base_obs(1100)
        });
        let helper = helper_id(&a);
        assert!(a.iter().any(|x| matches!(
            x,
            Action::ExportRoute { game_fastest: true, length_m, .. } if *length_m == baseline_len
        )));
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(baseline_len, pt(baseline_len, 0.0)),
            helper_present: true,
            ..base_obs(1200)
        });
        assert!(a.iter().any(|x| matches!(x, Action::MoveHelper { id, .. } if *id == helper)));
        assert!(has_ask(&a, Slot::Trial, BlipRef::Helper(helper), true));
        helper
    }

    fn setup_fastest_off_baseline(p: &mut Planner) -> HelperId {
        let a = p.step(Observation {
            cfg: Some(false),
            fresh_job: Some(FreshJob { id: 1, log_tag: "1".into() }),
            job_pin: Some(pt(0.0, 0.0)),
            ..base_obs(1000)
        });
        assert_eq!(logs(&a), vec!["new waypoint 1 (game_fastest=false)"]);
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            ..base_obs(1100)
        });
        assert!(has_ask(&a, Slot::Trial, BlipRef::Job, true));
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            trial: route_ready(1000.0, pt(1000.0, 0.0)),
            trial_busy: true,
            ..base_obs(1200)
        });
        let helper = helper_id(&a);
        assert!(a.iter().any(|x| matches!(
            x,
            Action::ExportRoute { game_fastest: false, length_m, .. } if *length_m == 1000.0
        )));
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            helper_present: true,
            ..base_obs(1300)
        });
        assert!(has_ask(&a, Slot::Trial, BlipRef::Helper(helper), true));
        helper
    }

    #[test]
    fn improvement_accepted_starts_next_trial() {
        let mut p = Planner::new();
        let helper = setup_fastest_on(&mut p, 1000.0);
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            trial: route_ready(800.0, pt(800.0, 0.0)),
            trial_busy: true,
            helper_present: true,
            ..base_obs(1300)
        });
        assert!(a.iter().any(|x| matches!(x, Action::MoveHelper { id, to } if *id == helper && (to.x + 14.0).abs() < 1e-3 && to.y.abs() < 1e-3)));
        assert!(a.iter().any(|x| matches!(x, Action::StopRoute { slot: Slot::Trial })));
        assert!(has_ask(&a, Slot::Trial, BlipRef::Helper(helper), true));
        assert!(!a.iter().any(|x| matches!(x, Action::ExportRoute { .. })));
        assert!(logs(&a).is_empty());
    }

    #[test]
    fn clear_gain_early_stop_exports_winner() {
        let mut p = Planner::new();
        let helper = setup_fastest_on(&mut p, 1000.0);
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            trial: route_ready(700.0, pt(700.0, 0.0)),
            trial_busy: true,
            helper_present: true,
            ..base_obs(1300)
        });
        assert!(matches!(a[0], Action::StopRoute { slot: Slot::Trial }));
        assert!(matches!(a[1], Action::SetAnswered { job: 1 }));
        assert!(matches!(a[2], Action::MoveHelper { id, to } if id == helper && to == pt(14.0, 0.0)));
        assert!(matches!(a[3], Action::Ask { job: 1, slot: Slot::Waypoint, target: BlipRef::Helper(id), fastest: true } if id == helper));
        assert!(matches!(&a[4], Action::ExportRoute { length_m, game_fastest: true, points, .. } if *length_m == 700.0 && points.len() == 2));
        assert!(matches!(&a[5], Action::Log(s) if s == "improved route 1000 m -> 700 m (aimed 14 m from pin, game_fastest=true, 0.2 s)"));
        assert_eq!(a.len(), 6);
    }

    #[test]
    fn below_threshold_trials_keep_baseline() {
        let mut p = Planner::new();
        setup_fastest_on(&mut p, 1000.0);
        let mut last = Vec::new();
        for i in 0..K_TRIALS {
            last = p.step(Observation {
                job_pin: Some(pt(0.0, 0.0)),
                slot0: route_ready(1000.0, pt(1000.0, 0.0)),
                trial: route_ready(950.0, pt(950.0, 0.0)),
                trial_busy: true,
                helper_present: true,
                ..base_obs(1300 + i as u64 * 100)
            });
            if i + 1 < K_TRIALS {
                assert!(has_ask(&last, Slot::Trial, BlipRef::Helper(1), true), "trial {i} should continue");
            }
        }
        assert!(logs(&last)[0].starts_with("kept fastest baseline 1000 m (best gain 50 m, 1.7 s)"));
        assert!(last.iter().any(|x| matches!(x, Action::DropHelper)));
        assert!(last.iter().any(|x| matches!(x, Action::SetAnswered { job: 1 })));
        assert!(!last.iter().any(|x| matches!(x, Action::ExportRoute { .. })));
        assert!(!last.iter().any(|x| matches!(x, Action::Ask { .. })));
    }

    #[test]
    fn trial_timeout_advances_to_next_trial() {
        let mut p = Planner::new();
        setup_fastest_on(&mut p, 1000.0);
        let waiting = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            trial_busy: true,
            helper_present: true,
            ..base_obs(3699)
        });
        assert!(waiting.is_empty());
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            trial_busy: true,
            helper_present: true,
            ..base_obs(3700)
        });
        assert!(matches!(a[0], Action::MoveHelper { to, .. } if (to.x + 14.0).abs() < 1e-3 && to.y.abs() < 1e-3));
        assert!(matches!(a[1], Action::StopRoute { slot: Slot::Trial }));
        assert!(has_ask(&a, Slot::Trial, BlipRef::Helper(1), true));
    }

    #[test]
    fn slot_busy_falls_back_to_slot0_without_interfering() {
        let mut p = Planner::new();
        p.step(Observation {
            cfg: Some(false),
            fresh_job: Some(FreshJob { id: 1, log_tag: "1".into() }),
            job_pin: Some(pt(0.0, 0.0)),
            ..base_obs(1000)
        });
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            trial_busy: true,
            ..base_obs(1100)
        });
        assert!(a.iter().any(|x| matches!(x, Action::ExportRoute { game_fastest: false, length_m, .. } if *length_m == 1000.0)));
        assert!(!a.iter().any(|x| matches!(x, Action::Ask { .. })));
        assert!(!a.iter().any(|x| matches!(x, Action::StopRoute { .. })));
    }

    #[test]
    fn preemption_aborts_trial_and_clears_when_slot_frees() {
        let mut p = Planner::new();
        setup_fastest_on(&mut p, 1000.0);
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            trial_busy: true,
            trial_preempted: true,
            helper_present: true,
            ..base_obs(1300)
        });
        assert!(a.is_empty(), "unexpected actions after preemption: {a:?}");
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            trial_preempted: true,
            helper_present: true,
            ..base_obs(1400)
        });
        assert!(matches!(a.as_slice(), [Action::ClearPreempted]));
    }

    #[test]
    fn orphan_trial_slot_is_reclaimed() {
        let mut p = Planner::new();
        p.step(Observation {
            cfg: Some(false),
            fresh_job: Some(FreshJob { id: 1, log_tag: "1".into() }),
            job_pin: Some(pt(0.0, 0.0)),
            ..base_obs(1000)
        });
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            ..base_obs(1100)
        });
        assert!(has_ask(&a, Slot::Trial, BlipRef::Job, true));
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            trial_busy: true,
            ..base_obs(3600)
        });
        assert!(matches!(a.as_slice(), [Action::StopRoute { slot: Slot::Trial }]));
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(900.0, pt(900.0, 0.0)),
            trial_busy: true,
            ..base_obs(3700)
        });
        assert!(matches!(a[0], Action::StopRoute { slot: Slot::Trial }));
        assert!(has_ask(&a, Slot::Trial, BlipRef::Job, true));
    }

    #[test]
    fn fastest_off_baseline_and_idle_refresh() {
        let mut p = Planner::new();
        let helper = setup_fastest_off_baseline(&mut p);
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            trial: route_ready(700.0, pt(700.0, 0.0)),
            trial_busy: true,
            helper_present: true,
            ..base_obs(1400)
        });
        assert!(matches!(a[0], Action::StopRoute { slot: Slot::Trial }));
        assert!(matches!(a[1], Action::SetAnswered { job: 1 }));
        assert!(matches!(a[2], Action::MoveHelper { id, to } if id == helper && to == pt(14.0, 0.0)));
        assert!(matches!(a[3], Action::ExportRoute { length_m, game_fastest: false, .. } if length_m == 700.0));
        assert!(matches!(&a[4], Action::Log(s) if s.starts_with("improved route 1000 m -> 700 m")));
        assert!(!a.iter().any(|x| matches!(x, Action::Ask { .. })));
        assert_eq!(a.len(), 5);

        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(900.0, pt(900.0, 0.0)),
            helper_present: true,
            ..base_obs(2000)
        });
        assert!(matches!(a.as_slice(), [Action::Ask { job: 1, slot: Slot::Trial, target: BlipRef::Helper(id), fastest: true }] if *id == helper));

        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(900.0, pt(900.0, 0.0)),
            trial: route_ready(650.0, pt(650.0, 0.0)),
            trial_busy: true,
            helper_present: true,
            ..base_obs(2100)
        });
        assert!(matches!(a[0], Action::ExportRoute { length_m, game_fastest: false, .. } if length_m == 650.0));
        assert!(matches!(a[1], Action::StopRoute { slot: Slot::Trial }));
    }

    #[test]
    fn pin_moved_over_ten_metres_refreshes_slot0() {
        let mut p = Planner::new();
        p.step(Observation {
            cfg: Some(true),
            fresh_job: Some(FreshJob { id: 1, log_tag: "abc".into() }),
            job_pin: Some(pt(0.0, 0.0)),
            ..base_obs(1000)
        });
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(100.0, pt(100.0, 0.0)),
            ..base_obs(1100)
        });
        assert!(a.iter().any(|x| matches!(x, Action::SetAnswered { job: 1 })));
        let a = p.step(Observation {
            job_pin: Some(pt(10.0, 0.0)),
            slot0: route_ready(100.0, pt(100.0, 0.0)),
            ..base_obs(1700)
        });
        assert!(!a.iter().any(|x| matches!(x, Action::Ask { .. })));
        let a = p.step(Observation {
            job_pin: Some(pt(10.01, 0.0)),
            slot0: route_ready(100.0, pt(100.0, 0.0)),
            ..base_obs(2300)
        });
        assert!(matches!(a[0], Action::DropHelper));
        assert!(matches!(a[1], Action::ClearExport));
        assert!(matches!(a[2], Action::Ask { job: 1, slot: Slot::Waypoint, target: BlipRef::Job, fastest: true }));
        assert_eq!(a.len(), 3);
    }

    #[test]
    fn config_toggled_mid_trial_restarts_baseline() {
        let mut p = Planner::new();
        setup_fastest_on(&mut p, 1000.0);
        let a = p.step(Observation {
            cfg: Some(false),
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            trial_busy: true,
            helper_present: true,
            ..base_obs(1300)
        });
        assert!(matches!(&a[0], Action::Log(s) if s == "in-game route cfg -> off (legal)"));
        assert!(matches!(a[1], Action::StopRoute { slot: Slot::Trial }));
        assert!(matches!(a[2], Action::DropHelper));
        assert!(matches!(a[3], Action::Ask { job: 1, slot: Slot::Waypoint, target: BlipRef::Job, fastest: false }));
        assert_eq!(a.len(), 4);
    }

    #[test]
    fn waypoint_cleared_mid_trial_stops_and_clears() {
        let mut p = Planner::new();
        setup_fastest_on(&mut p, 1000.0);
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            trial_busy: true,
            helper_present: true,
            waypoint_active: false,
            ..base_obs(1300)
        });
        assert!(matches!(a[0], Action::StopRoute { slot: Slot::Trial }));
        assert!(matches!(a[1], Action::DropHelper));
        assert!(matches!(a[2], Action::ClearExport));
        assert_eq!(a.len(), 3);
        let after = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(800.0, pt(800.0, 0.0)),
            ..base_obs(1400)
        });
        assert!(after.is_empty());
    }

    #[test]
    fn fresh_job_during_trial_switches_job() {
        let mut p = Planner::new();
        setup_fastest_on(&mut p, 1000.0);
        let a = p.step(Observation {
            fresh_job: Some(FreshJob { id: 2, log_tag: "def".into() }),
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            trial_busy: true,
            helper_present: true,
            ..base_obs(1300)
        });
        assert!(matches!(a[0], Action::StopRoute { slot: Slot::Trial }));
        assert!(matches!(a[1], Action::DropHelper));
        assert!(matches!(a[2], Action::ClearExport));
        assert!(matches!(&a[3], Action::Log(s) if s == "new waypoint def (game_fastest=true)"));
        assert_eq!(a.len(), 4);
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(500.0, pt(500.0, 0.0)),
            ..base_obs(2000)
        });
        assert!(a.iter().any(|x| matches!(x, Action::ExportRoute { length_m, .. } if *length_m == 500.0)));
        assert!(a.iter().any(|x| matches!(x, Action::CreateHelper { .. })));
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(500.0, pt(500.0, 0.0)),
            helper_present: true,
            ..base_obs(2100)
        });
        assert!(a.iter().any(|x| matches!(x, Action::Ask { job: 2, slot: Slot::Trial, .. })));
    }

    #[test]
    fn helper_creation_failure_marks_job_answered() {
        let mut p = Planner::new();
        p.step(Observation {
            cfg: Some(true),
            fresh_job: Some(FreshJob { id: 1, log_tag: "abc".into() }),
            job_pin: Some(pt(0.0, 0.0)),
            ..base_obs(1000)
        });
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            ..base_obs(1100)
        });
        assert!(a.iter().any(|x| matches!(x, Action::CreateHelper { .. })));
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            helper_present: false,
            ..base_obs(1200)
        });
        assert!(matches!(a.as_slice(), [Action::SetAnswered { job: 1 }]));
    }
}