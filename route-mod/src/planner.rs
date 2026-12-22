use super::Point;
use std::rc::Rc;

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
        points: Rc<Vec<(f32, f32)>>,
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
    pub points: Option<Rc<Vec<(f32, f32)>>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RouteNeeds {
    pub slot0: bool,
    pub slot0_points: bool,
    pub trial: bool,
    pub trial_points: bool,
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
    best_points: Rc<Vec<(f32, f32)>>,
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
            best_points: Rc::default(),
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
            self.best_points = Rc::default();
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
            self.best_points = Rc::default();
            actions.push(Action::ClearExport);
            return actions;
        }

        if self.phase == Phase::Idle && now.saturating_sub(self.last_export_ms) >= 500 {
            if let Some(cur_pin) = obs.job_pin {
                if (cur_pin.x - self.pin.x).hypot(cur_pin.y - self.pin.y) > 10.0 {
                    self.stop_our_trial(&mut actions);
                    self.drop_helper(&mut actions);
                    self.best_points = Rc::default();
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
            self.best_points = Rc::default();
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
                    let pts = obs.slot0.points.clone().filter(|p| p.len() >= 2);
                    if let Some(points) = pts {
                        actions.push(Action::ExportRoute {
                            pin: self.pin,
                            length_m: s0_len,
                            game_fastest: true,
                            points,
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
                    let pts = obs.slot0.points.clone().filter(|p| p.len() >= 2);
                    if let Some(points) = pts {
                        actions.push(Action::ExportRoute {
                            pin: self.pin,
                            length_m: s0_len,
                            game_fastest: false,
                            points,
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
                if let Some(points) = obs.trial.points.clone().filter(|p| p.len() >= 2) {
                    actions.push(Action::ExportRoute {
                        pin: self.pin,
                        length_m: len,
                        game_fastest: false,
                        points,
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
                    if sig != self.last_slot0_sig
                        && count >= 2
                        && obs.slot0.points.as_ref().is_some_and(|p| p.len() >= 2)
                    {
                        let points = obs.slot0.points.clone().unwrap();
                        actions.push(Action::ExportRoute {
                            pin: self.pin,
                            length_m: len,
                            game_fastest: true,
                            points,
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
                                self.best_points = obs.trial.points.clone().unwrap_or_default();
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
                if ready {
                    if let Some(points) = obs.trial.points.clone().filter(|p| p.len() >= 2) {
                        actions.push(Action::ExportRoute {
                            pin: self.pin,
                            length_m: obs.trial.length,
                            game_fastest: false,
                            points,
                        });
                    }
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
                        if sig != self.last_slot0_sig
                            && count >= 2
                            && obs.slot0.points.as_ref().is_some_and(|p| p.len() >= 2)
                        {
                            let points = obs.slot0.points.clone().unwrap();
                            actions.push(Action::ExportRoute {
                                pin: self.pin,
                                length_m: len,
                                game_fastest: true,
                                points,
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

    pub(crate) fn route_needs(&self, now_ms: u64) -> RouteNeeds {
        if self.job.is_none() {
            return RouteNeeds::default();
        }
        match self.phase {
            Phase::Idle if self.game_fastest => {
                let due = now_ms.saturating_sub(self.last_export_ms) >= 350;
                RouteNeeds { slot0: due, slot0_points: due, ..RouteNeeds::default() }
            }
            Phase::Idle => {
                let due = now_ms.saturating_sub(self.last_export_ms) >= 600;
                RouteNeeds { slot0: due, ..RouteNeeds::default() }
            }
            Phase::WaitBaseline => RouteNeeds {
                slot0: true,
                slot0_points: true,
                ..RouteNeeds::default()
            },
            Phase::AppBaseline => RouteNeeds {
                slot0: true,
                trial: true,
                trial_points: true,
                ..RouteNeeds::default()
            },
            Phase::AppRefresh => RouteNeeds {
                trial: true,
                trial_points: true,
                ..RouteNeeds::default()
            },
            Phase::Trial => RouteNeeds {
                slot0: true,
                slot0_points: self.game_fastest
                    && now_ms.saturating_sub(self.last_export_ms) >= 500,
                trial: true,
                trial_points: true,
            },
        }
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
        self.best_points = Rc::default();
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
#[path = "planner_tests.rs"]
mod tests;
