//! Direct multi-seed junction-graph router on GTA VI build 1.0.2.1 (`kSearch` `0x531C4A0`).
//!
//! Junction/edge/label layouts and `kSearch` / `kSeed` / `kHandOver` hook points are adapted
//! from Broekmans/GPS-Tools (MIT License).
//!
//! Instead of moving a helper blip around on guessed rings and waiting seconds for slot-3
//! trial routes, this hooks the game's junction search directly and runs one multi-seed
//! backward Dijkstra from every nearby road junction within 30 m of the pin (~1-5 ms, works
//! identically paused and unpaused). If another mod (e.g. GPS-Tools) already hooks `kSearch`,
//! installation cleanly declines and `Planner` falls back to its slot-3 trial search.

use std::cmp::Ordering as CmpOrdering;
use std::collections::BinaryHeap;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Diagnostics::Debug::{FlushInstructionCache, ReadProcessMemory};
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::{
    AcquireSRWLockExclusive, AcquireSRWLockShared, GetCurrentProcess, ReleaseSRWLockExclusive,
    ReleaseSRWLockShared, SRWLOCK, SRWLOCK_INIT,
};

use crate::hook::{alloc_near, write_far_jump};
use crate::ipc::log_line;
use crate::{GAME_BASE, GAME_FASTEST, Point, TRIAL_SLOT_PREEMPTED};

// Build 1.0.2.1 junction-search RVAs & verified prologues (Broekmans/GPS-Tools, MIT).
const K_SEARCH_RVA: usize = 0x0531_C4A0;
const K_SEED_CALL_RVA: usize = 0x0531_C688;
const K_SEED_RVA: usize = 0x005D_8060;
const K_ALLOWED_RVA: usize = 0x0531_D860;
const K_COST_FN_RVA: usize = 0x08D7_ABB8;
const K_PARAMS_RVA: usize = 0x08D7_AB88;
const K_LABELS_RVA: usize = 0x08D7_ABE0;
const K_PATHFIND_RVA: usize = 0x0A9E_88C0;
const K_HAND_OVER_RVA: usize = 0x0294_8150;
const K_START_JOB_RVA: usize = 0x016B_11F0;
const K_GPS_MANAGER_RVA: usize = 0x07BC_7E88;

const K_LABEL_COUNT: usize = 65_000;
const K_SLOTS: usize = 4;
const K_SLOT_SIZE: usize = 0x2FB90;
const K_SLOT_TYPE_OFF: usize = 0x2F990;
const K_MAX_ROUTE_REGIONS: usize = 200;

const K_SEARCH_HEAD: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];
const K_ALLOWED_HEAD: [u8; 7] = [0x56, 0x57, 0x53, 0x45, 0x8B, 0x50, 0x0C];
const K_HAND_OVER_HEAD: [u8; 24] = [
    0x48, 0x8D, 0x81, 0xB0, 0x02, 0x00, 0x00, 0x48, 0x8D, 0x91, 0x10, 0x02, 0x00, 0x00, 0x41, 0xB8,
    0x04, 0x00, 0x00, 0x00, 0x48, 0x89, 0xC1, 0xE9,
];

// Multi-seed search policy.
const K_END_SLACK_M: f32 = 30.0;
const K_MAX_Z_DIFF_M: f32 = 12.0;
const K_SHORT_TRIP_M: f32 = 1000.0;
const K_END_PENALTY_DIST: f32 = 2.0;
/// 150 cost units = 1 s of driving; 25 units/m (~6 m/s) charges ~2.2x normal city speed
/// for any extra gap from the pin on travel-time routes.
const K_END_PENALTY_TIME: f32 = 25.0;
const K_BANNED_TURN_COST: u32 = 1125;
const K_SEARCH_TIMEOUT: Duration = Duration::from_millis(250);
const K_MIN_SHIFT_GAIN_M: u32 = 60;
const K_MIN_SHIFT_GAIN_TIME: u32 = 750; // 5 seconds
const K_MIN_SHIFT_SHARE: f32 = 0.10;

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub(crate) struct Junction {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub flags_c: u32,
    pub flags_10: u32,
    pub id: u32,
    pub pad18: [u8; 0x0C],
    pub speed_half: u16,
    pub pad26: [u8; 5],
    pub road_type: u8,
    pub edge_count: u8,
    pub pad2d: [u8; 2],
    pub component: u8,
    pub flags_30: u32,
    pub node: u32,
    pub first_edge: u32,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub(crate) struct Edge {
    pub target: u32,
    pub length: u16,
    pub lanes_a: u8,
    pub lanes_b: u8,
    pub b8: u8,
    pub b9: u8,
    pub turn_mask: u16,
    pub flags: u32,
    pub h10: u16,
    pub h12: u16,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub(crate) struct Label {
    pub cost: u32,
    pub estimate: u32,
    pub next: u8,
    pub next2: u8,
    pub bits: u8,
    pub pad_b: u8,
}

const _: () = {
    assert!(std::mem::size_of::<Junction>() == 0x3C);
    assert!(std::mem::size_of::<Edge>() == 0x14);
    assert!(std::mem::size_of::<Label>() == 0x0C);
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    pub junction: u32,
    pub edge: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SolvedRoute {
    pub steps: Vec<Step>,
    pub goal: u32,
    pub cost: u32,
    pub length_m: u32,
    pub by_distance: bool,
}

pub(crate) struct SearchParams {
    pub start: u32,
    pub orig_goal: u32,
    pub first_edge: u8,
    pub first_edge_penalty: u32,
    pub last_edges: [u8; 16],
    pub last_edge_count: usize,
    pub last_edge_penalty: u32,
    pub banned_turns_hard: bool,
    /// True when one-way laws are disabled (`filter[0] & 8 == 0`, Fastest GPS): GTA VI's
    /// precomputed `turn_mask` clears bits for turning into one-way streets the wrong way,
    /// so enforcing it would charge +1125 (+102 m) at every wrong-way intersection.
    pub ignore_turn_bans: bool,
    pub lenient: bool,
    pub by_distance: bool,
}

pub(crate) trait GraphRules {
    fn allowed(&self, from: &Junction, to: &Junction, edge: &Edge, lenient: bool) -> bool;
    fn edge_cost(&self, to: &Junction, edge: &Edge) -> u32;
}

fn valid_junction(junctions: &[Junction], edges: &[Edge], j: u32) -> bool {
    let idx = j as usize;
    if idx >= junctions.len() {
        return false;
    }
    let first = junctions[idx].first_edge as usize;
    let count = junctions[idx].edge_count as usize;
    first.checked_add(count).is_some_and(|end| end <= edges.len())
}

fn reverse_edge(junctions: &[Junction], edges: &[Edge], a: u32, e: &Edge, b: u32) -> Option<u8> {
    let jb = &junctions[b as usize];
    let a_id = junctions[a as usize].id;
    let first = jb.first_edge as usize;
    let count = jb.edge_count as usize;
    let mut fallback = None;
    for k in 0..count {
        let rev = &edges[first + k];
        if rev.target != a_id {
            continue;
        }
        if rev.length == e.length {
            return Some(k as u8);
        }
        if fallback.is_none() {
            fallback = Some(k as u8);
        }
    }
    fallback
}

/// Read GTA VI's route out of the two per-junction `Label` tables.
pub(crate) fn from_labels(
    junctions: &[Junction],
    edges: &[Edge],
    a: &[Label],
    b: &[Label],
    start: u32,
    goal: u32,
) -> Option<(Vec<Step>, u32)> {
    if !valid_junction(junctions, edges, start)
        || !valid_junction(junctions, edges, goal)
        || (start as usize) >= a.len()
        || (goal as usize) >= a.len()
    {
        return None;
    }
    let mut lbl = if a[start as usize].cost <= b[start as usize].cost {
        a[start as usize]
    } else {
        b[start as usize]
    };
    let mut steps = Vec::new();
    let mut length_m = 0u32;
    let mut j = start;
    let mut e = lbl.next;
    let mut bits = lbl.bits;
    for _ in 0..K_LABEL_COUNT {
        if j == goal && e == 0xFF {
            return (!steps.is_empty()).then_some((steps, length_m));
        }
        let jc = junctions[j as usize].edge_count;
        if e >= jc {
            return None;
        }
        let edge_idx = junctions[j as usize].first_edge as usize + e as usize;
        let edge = &edges[edge_idx];
        steps.push(Step { junction: j, edge: e });
        length_m = length_m.saturating_add(u32::from(edge.length));
        j = edge.target >> 16;
        if !valid_junction(junctions, edges, j) || (j as usize) >= a.len() {
            return None;
        }
        let next_lbl = if (bits & 1) != 0 {
            b[j as usize]
        } else {
            a[j as usize]
        };
        if lbl.next2 != 0xFF {
            e = lbl.next2;
            bits = (lbl.bits >> 1) & 1;
        } else {
            e = next_lbl.next;
            bits = next_lbl.bits;
        }
        lbl = next_lbl;
    }
    None
}

/// Write a simple (non-repeating-junction) route into `Label` table `a`.
pub(crate) fn to_labels(route: &SolvedRoute, a: &mut [Label], b: &mut [Label]) -> bool {
    if route.steps.is_empty() || (route.goal as usize) >= a.len() || a.len() != b.len() {
        return false;
    }
    let start = route.steps[0].junction as usize;
    if start >= a.len() {
        return false;
    }
    // Check that no junction repeats (a shortest path without stops is always simple).
    let mut visited = Vec::with_capacity(route.steps.len() + 1);
    for s in &route.steps {
        if (s.junction as usize) >= a.len() {
            return false;
        }
        visited.push(s.junction);
    }
    visited.push(route.goal);
    visited.sort_unstable();
    if visited.windows(2).any(|w| w[0] == w[1]) {
        return false;
    }

    b[start].cost = 0x7FFF_FFFF;
    b[start].estimate = 0x7FFF_FFFF;
    for s in &route.steps {
        a[s.junction as usize] = Label {
            cost: route.cost,
            estimate: route.cost,
            next: s.edge,
            next2: 0xFF,
            bits: 0,
            pad_b: 0,
        };
    }
    let g = route.goal as usize;
    a[g] = Label {
        cost: 0,
        estimate: 0,
        next: 0xFF,
        next2: 0xFF,
        bits: 0,
        pad_b: 0,
    };
    b[g].next = 0xFF;
    b[g].next2 = 0xFF;
    true
}

pub(crate) fn region_count(junctions: &[Junction], steps: &[Step]) -> usize {
    let mut seen: Vec<u16> = Vec::with_capacity(32);
    for s in steps {
        let reg = (junctions[s.junction as usize].node & 0xFFFF) as u16;
        if !seen.contains(&reg) {
            seen.push(reg);
        }
    }
    seen.len() + 1
}

fn measure_route_cost(
    junctions: &[Junction],
    edges: &[Edge],
    rules: &dyn GraphRules,
    steps: &[Step],
    params: &SearchParams,
) -> u32 {
    let mut total = 0u32;
    for (idx, s) in steps.iter().enumerate() {
        let j = &junctions[s.junction as usize];
        let e = &edges[j.first_edge as usize + s.edge as usize];
        let b = e.target >> 16;
        let rev = valid_junction(junctions, edges, b)
            .then(|| reverse_edge(junctions, edges, s.junction, e, b))
            .flatten();

        if params.by_distance {
            total = total.saturating_add(u32::from(e.length));
        } else if let Some(rev) = rev {
            let rev_e = &edges[junctions[b as usize].first_edge as usize + rev as usize];
            total = total.saturating_add(rules.edge_cost(j, rev_e));
        }

        // Match solve_multi_seed's soft turn_mask penalty when entering steps[idx + 1].
        if let Some(next_s) = steps.get(idx + 1) {
            let mask = e.turn_mask;
            let out_edge = u32::from(next_s.edge);
            if !params.ignore_turn_bans
                && !params.banned_turns_hard
                && mask != 0xFFFF
                && rev.is_none_or(|r| out_edge != u32::from(r))
                && !(out_edge < 16 && ((mask >> out_edge) & 1) != 0)
            {
                let pen = if params.by_distance {
                    K_BANNED_TURN_COST / 11
                } else {
                    K_BANNED_TURN_COST
                };
                total = total.saturating_add(pen);
            }
        } else if !params.by_distance && b == params.orig_goal && params.last_edge_count > 0 {
            if let Some(rev) = rev {
                if !params.last_edges[..params.last_edge_count].contains(&rev)
                    && params.last_edge_penalty > 0
                {
                    total = total.saturating_add(params.last_edge_penalty);
                }
            }
        }
    }

    if let Some(first) = steps.first() {
        if first.junction == params.start
            && params.first_edge != 0xFF
            && first.edge != params.first_edge
            && params.first_edge_penalty > 0
        {
            let pen = if params.by_distance {
                params.first_edge_penalty / 11
            } else {
                params.first_edge_penalty
            };
            total = total.saturating_add(pen);
        }
    }
    total
}

/// Collect candidate end junctions within `orig_end_dist + K_END_SLACK_M` of the pin
/// and within `K_MAX_Z_DIFF_M` height of `orig_goal`, returning `(junction, extra_end_m)`.
pub(crate) fn collect_goal_candidates(
    junctions: &[Junction],
    edges: &[Edge],
    start: u32,
    orig_goal: u32,
    pin_x: f32,
    pin_y: f32,
) -> Vec<(u32, f32)> {
    let og = &junctions[orig_goal as usize];
    let orig_dist = (og.x - pin_x).hypot(og.y - pin_y);
    let max_dist = orig_dist + K_END_SLACK_M;
    let max_dist2 = max_dist * max_dist;
    let orig_z = og.z;

    let mut out = vec![(orig_goal, 0.0f32)];
    for (idx, j) in junctions.iter().enumerate() {
        let ji = idx as u32;
        if ji == orig_goal || ji == start || j.edge_count == 0 {
            continue;
        }
        let dx = j.x - pin_x;
        let dy = j.y - pin_y;
        let d2 = dx * dx + dy * dy;
        if d2 > max_dist2 || (j.z - orig_z).abs() > K_MAX_Z_DIFF_M {
            continue;
        }
        if !valid_junction(junctions, edges, ji) {
            continue;
        }
        let extra = (d2.sqrt() - orig_dist).max(0.0);
        out.push((ji, extra));
    }
    out
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct HeapItem {
    cost: u32,
    edge_id: u32,
}

impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        other
            .cost
            .cmp(&self.cost)
            .then_with(|| other.edge_id.cmp(&self.edge_id))
    }
}

impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Copy)]
struct State {
    cost: u32,
    price: u32,
    from: u32,
    junction: u32,
    goal: u32,
    done: bool,
}

const K_NONE: u32 = u32::MAX;

/// Reusable scratch buffers for the backward multi-seed Dijkstra (avoids per-search allocation).
pub(crate) struct SearchWorkspace {
    seen: Vec<u32>,
    states: Vec<State>,
    gen: u32,
    heap: BinaryHeap<HeapItem>,
}

impl SearchWorkspace {
    pub(crate) fn new() -> Self {
        Self {
            seen: Vec::new(),
            states: Vec::new(),
            gen: 0,
            heap: BinaryHeap::new(),
        }
    }

    /// Run one multi-seed backward Dijkstra from `candidates` (`(goal_junction, extra_end_m)`) to
    /// `params.start`. Pure Dijkstra (`h = 0`) guarantees exact optimality regardless of `kCostFn`
    /// highway/special-road weights without heuristic-admissibility assumptions.
    pub(crate) fn solve_multi_seed(
        &mut self,
        junctions: &[Junction],
        edges: &[Edge],
        rules: &dyn GraphRules,
        params: &SearchParams,
        candidates: &[(u32, f32)],
    ) -> Option<SolvedRoute> {
        if !valid_junction(junctions, edges, params.start)
            || !valid_junction(junctions, edges, params.orig_goal)
            || params.start == params.orig_goal
        {
            return None;
        }
        let n_edges = edges.len();
        if self.seen.len() < n_edges {
            self.seen.resize(n_edges, 0);
            self.states.resize(
                n_edges,
                State {
                    cost: 0,
                    price: 0,
                    from: K_NONE,
                    junction: 0,
                    goal: 0,
                    done: false,
                },
            );
        }
        self.gen = self.gen.wrapping_add(1);
        if self.gen == 0 {
            self.seen.fill(0);
            self.gen = 1;
        }
        self.heap.clear();

        let start_first = junctions[params.start as usize].first_edge;
        let deadline = Instant::now() + K_SEARCH_TIMEOUT;

        // Seed every candidate end junction simultaneously.
        for &(goal, extra_end) in candidates {
            if !valid_junction(junctions, edges, goal) {
                continue;
            }
            let penalty = if params.by_distance {
                (extra_end * K_END_PENALTY_DIST).round() as u32
            } else {
                (extra_end * K_END_PENALTY_TIME).round() as u32
            };
            let g_edges = junctions[goal as usize].edge_count;
            for i in 0..g_edges {
                let mut c = penalty;
                // In distance mode (< 1 km), allow approaching orig_goal from either lane so
                // GTA VI's time-unit right-side-of-road penalty never stops short at a neighbor.
                if !params.by_distance && goal == params.orig_goal && params.last_edge_count > 0 {
                    let allowed_last = params.last_edges[..params.last_edge_count].contains(&i);
                    if !allowed_last {
                        if params.last_edge_penalty == 0 {
                            continue;
                        }
                        c = c.saturating_add(params.last_edge_penalty);
                    }
                }
                self.relax(junctions, edges, rules, params, goal, i, c, K_NONE, goal);
            }
        }

        let mut pops = 0u32;
        while let Some(top) = self.heap.pop() {
            pops = pops.wrapping_add(1);
            if (pops & 0x0FFF) == 0 && Instant::now() >= deadline {
                return None;
            }
            let st = self.states[top.edge_id as usize];
            if st.done || top.cost != st.price {
                continue;
            }
            self.states[top.edge_id as usize].done = true;

            let y = st.junction;
            if y == params.start && top.edge_id >= start_first {
                let mut steps = Vec::new();
                let mut length_m = 0u32;
                let mut cur = top.edge_id;
                while cur != K_NONE {
                    let s = self.states[cur as usize];
                    let e_off = (cur - junctions[s.junction as usize].first_edge) as u8;
                    steps.push(Step {
                        junction: s.junction,
                        edge: e_off,
                    });
                    length_m = length_m.saturating_add(u32::from(edges[cur as usize].length));
                    cur = s.from;
                }
                return (!steps.is_empty()).then_some(SolvedRoute {
                    steps,
                    goal: st.goal,
                    cost: st.price,
                    length_m,
                    by_distance: params.by_distance,
                });
            }

            let jy = &junctions[y as usize];
            let k = (top.edge_id - jy.first_edge) as u8;
            for i in 0..jy.edge_count {
                // No U-turns on the spot (same rule as GTA VI's router).
                if i == k {
                    continue;
                }
                self.relax(
                    junctions,
                    edges,
                    rules,
                    params,
                    y,
                    i,
                    st.cost,
                    top.edge_id,
                    st.goal,
                );
            }
        }
        None
    }

    /// Solve across `candidates` and return `(exact_route, shift_route)`:
    /// - `exact_route`: any winning route ending at `params.orig_goal` (safe to write to `kLabels`).
    /// - `shift_route`: any shifted endpoint (`goal != orig_goal`) that beats both the baseline
    ///   and `exact_route` (if any) by the full adoption threshold, to be applied via a helper
    ///   blip (hint consumed once; blip kept for the rest of the job) without mutating `p + 0x24`.
    pub(crate) fn plan_route(
        &mut self,
        junctions: &[Junction],
        edges: &[Edge],
        rules: &dyn GraphRules,
        params: &SearchParams,
        candidates: &[(u32, f32)],
        baseline_len_m: u32,
        baseline_cost: u32,
    ) -> (Option<SolvedRoute>, Option<SolvedRoute>) {
        let fits = |r: &SolvedRoute, ref_len: u32, ref_cost: u32| {
            should_adopt(r, params.orig_goal, ref_len, ref_cost)
                && region_count(junctions, &r.steps) <= K_MAX_ROUTE_REGIONS
        };
        let Some(solved) = self.solve_multi_seed(junctions, edges, rules, params, candidates)
        else {
            return (None, None);
        };
        if solved.goal == params.orig_goal {
            let exact = fits(&solved, baseline_len_m, baseline_cost).then_some(solved);
            return (exact, None);
        }
        let exact = self
            .solve_multi_seed(junctions, edges, rules, params, &[(params.orig_goal, 0.0)])
            .filter(|r| fits(r, baseline_len_m, baseline_cost));
        let (ref_len, ref_cost) = exact
            .as_ref()
            .map_or((baseline_len_m, baseline_cost), |r| (r.length_m, r.cost));
        let shift = fits(&solved, ref_len, ref_cost).then_some(solved);
        (exact, shift)
    }

    #[allow(clippy::too_many_arguments)]
    fn relax(
        &mut self,
        junctions: &[Junction],
        edges: &[Edge],
        rules: &dyn GraphRules,
        params: &SearchParams,
        x: u32,
        i: u8,
        mut cost: u32,
        from: u32,
        goal: u32,
    ) {
        let jx = &junctions[x as usize];
        let e = &edges[jx.first_edge as usize + i as usize];
        let z = e.target >> 16;
        if !valid_junction(junctions, edges, z) || z == goal {
            return;
        }
        let jz = &junctions[z as usize];
        if !rules.allowed(jx, jz, e, params.lenient) {
            return;
        }
        let Some(k) = reverse_edge(junctions, edges, x, e, z) else {
            return;
        };
        let rev_id = jz.first_edge + u32::from(k);
        if from != K_NONE && !params.ignore_turn_bans {
            let mask = edges[rev_id as usize].turn_mask;
            let out_edge = from - jx.first_edge;
            if mask != 0xFFFF
                && out_edge != u32::from(i)
                && !(out_edge < 16 && ((mask >> out_edge) & 1) != 0)
            {
                if params.banned_turns_hard {
                    return;
                }
                let pen = if params.by_distance {
                    K_BANNED_TURN_COST / 11
                } else {
                    K_BANNED_TURN_COST
                };
                cost = cost.saturating_add(pen);
            }
        }
        let step_cost = if params.by_distance {
            u32::from(e.length)
        } else {
            rules.edge_cost(jz, e)
        };
        cost = cost.saturating_add(step_cost);

        let mut price = cost;
        if z == params.start && params.first_edge != 0xFF && k != params.first_edge {
            if params.first_edge_penalty == 0 {
                return;
            }
            let pen = if params.by_distance {
                params.first_edge_penalty / 11
            } else {
                params.first_edge_penalty
            };
            price = price.saturating_add(pen);
        }

        let idx = rev_id as usize;
        if self.seen[idx] == self.gen && (self.states[idx].done || self.states[idx].price <= price)
        {
            return;
        }
        self.seen[idx] = self.gen;
        self.states[idx] = State {
            cost,
            price,
            from,
            junction: z,
            goal,
            done: false,
        };
        self.heap.push(HeapItem {
            cost: price,
            edge_id: rev_id,
        });
    }
}

/// Decide whether `solved` should replace GTA VI's baseline route.
/// - Same endpoint (`solved.goal == orig_goal`): adopt whenever strictly cheaper (e.g. `< 1 km` distance).
/// - Shifted endpoint (`solved.goal != orig_goal`): require a meaningful gain so we never move the
///   destination off the user's clicked road for a trivial saving.
pub(crate) fn should_adopt(
    solved: &SolvedRoute,
    orig_goal: u32,
    baseline_len_m: u32,
    baseline_cost: u32,
) -> bool {
    if solved.goal == orig_goal {
        return if solved.by_distance {
            solved.length_m < baseline_len_m
        } else {
            solved.cost < baseline_cost
        };
    }
    let len_gain = baseline_len_m.saturating_sub(solved.length_m);
    if solved.by_distance {
        let min_len = ((baseline_len_m as f32) * K_MIN_SHIFT_SHARE).max(K_MIN_SHIFT_GAIN_M as f32) as u32;
        solved.cost < baseline_cost && len_gain >= min_len
    } else {
        let time_gain = baseline_cost.saturating_sub(solved.cost);
        time_gain >= K_MIN_SHIFT_GAIN_TIME && len_gain >= K_MIN_SHIFT_GAIN_M
    }
}

// ---- Live game hooks & memory bridge ---------------------------------------

type SearchFn = unsafe extern "C" fn();
type SeedFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> bool;
type StartJobFn = unsafe extern "C" fn(*mut c_void, *mut c_void, u32) -> *mut c_void;
type AllowedFn = unsafe extern "C" fn(*const u8, *const Junction, *const Junction, *const Edge) -> bool;
type CostFn = unsafe extern "C" fn(u32, *const Junction, *const Edge, *const u8) -> u32;

struct SyncLock(std::cell::UnsafeCell<SRWLOCK>);
unsafe impl Sync for SyncLock {}

#[derive(Clone, Copy)]
struct AskedSlot {
    used: bool,
    is_waypoint: bool,
    seq: u64,
    from: [f32; 3],
    to: [f32; 3],
}

impl AskedSlot {
    const fn empty() -> Self {
        Self {
            used: false,
            is_waypoint: false,
            seq: 0,
            from: [0.0; 3],
            to: [0.0; 3],
        }
    }
}

#[derive(Clone, Copy)]
struct ShiftHint {
    pin: Point,
    target: Point,
}

static GRAPH_ACTIVE: AtomicBool = AtomicBool::new(false);
static SEARCH_BUSY: AtomicBool = AtomicBool::new(false);
static SEARCH_ORIG: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static ASKED_SEQ: AtomicU64 = AtomicU64::new(0);
static ASKED_LOCK: SyncLock = SyncLock(std::cell::UnsafeCell::new(SRWLOCK_INIT));
static mut ASKED: [AskedSlot; K_SLOTS] = [AskedSlot::empty(); K_SLOTS];
static mut SHIFT_HINTS: [Option<ShiftHint>; K_SLOTS] = [None; K_SLOTS];
static mut SEEN_FILTER: [u8; 0x18] = [0; 0x18];
static mut HAVE_FILTER: bool = false;
static mut WORKSPACE: Option<SearchWorkspace> = None;

pub(crate) fn is_active() -> bool {
    GRAPH_ACTIVE.load(Ordering::Acquire)
}

fn match_and_take_hint(hints: &mut [Option<ShiftHint>; K_SLOTS], slot: usize, pin: Point) -> Option<Point> {
    if slot >= K_SLOTS {
        return None;
    }
    let hint = hints[slot]?;
    if (hint.pin.x - pin.x).hypot(hint.pin.y - pin.y) <= 5.0 {
        hints[slot] = None;
        Some(hint.target)
    } else {
        None
    }
}

unsafe fn set_shift_hint(slot: usize, hint: Option<ShiftHint>) {
    if slot >= K_SLOTS {
        return;
    }
    AcquireSRWLockExclusive(ASKED_LOCK.0.get());
    SHIFT_HINTS[slot] = hint;
    ReleaseSRWLockExclusive(ASKED_LOCK.0.get());
}

/// Consume a pending shifted-endpoint hint produced by `reroute()` for `slot` if its pin matches.
pub(crate) unsafe fn take_shift_hint(slot: usize, pin: Point) -> Option<Point> {
    AcquireSRWLockExclusive(ASKED_LOCK.0.get());
    let out = match_and_take_hint(&mut *ptr::addr_of_mut!(SHIFT_HINTS), slot, pin);
    ReleaseSRWLockExclusive(ASKED_LOCK.0.get());
    out
}

/// Drop all unconsumed hints so a reroute from a finished job cannot leak into the next one.
pub(crate) unsafe fn clear_shift_hints() {
    AcquireSRWLockExclusive(ASKED_LOCK.0.get());
    SHIFT_HINTS = [None; K_SLOTS];
    ReleaseSRWLockExclusive(ASKED_LOCK.0.get());
}

unsafe fn write8(target: *mut u8, val: u64) -> bool {
    let mut old = 0u32;
    if VirtualProtect(target as *const c_void, 8, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
        return false;
    }
    (*(target as *const AtomicI64)).swap(val as i64, Ordering::SeqCst);
    VirtualProtect(target as *const c_void, 8, old, &mut old);
    FlushInstructionCache(GetCurrentProcess(), target as *const c_void, 8);
    true
}

/// Install `kSearch`, `kSeedCall`, and `kHandOver` hooks if the build 1.0.2.1 bytes are
/// untouched (no conflict with GPS-Tools or another search hook).
pub(crate) unsafe fn install(base: usize) -> bool {
    let search = (base + K_SEARCH_RVA) as *mut u8;
    let seed_call = (base + K_SEED_CALL_RVA) as *mut u8;
    let seed = (base + K_SEED_RVA) as *const u8;
    let allowed = (base + K_ALLOWED_RVA) as *const u8;
    let hand_over = (base + K_HAND_OVER_RVA) as *mut u8;

    let mut seed_rel_bytes = [0u8; 4];
    ptr::copy_nonoverlapping(seed_call.add(1), seed_rel_bytes.as_mut_ptr(), 4);
    let seed_rel = i32::from_le_bytes(seed_rel_bytes) as isize;
    let seed_target = (seed_call as isize) + 5 + seed_rel;

    let mut ho_jmp_bytes = [0u8; 4];
    ptr::copy_nonoverlapping(hand_over.add(0x18), ho_jmp_bytes.as_mut_ptr(), 4);
    let ho_jmp = i32::from_le_bytes(ho_jmp_bytes) as isize;
    let ho_target = (hand_over as isize) + 0x1C + ho_jmp;

    let bytes_ok = std::slice::from_raw_parts(search, 8) == K_SEARCH_HEAD
        && *seed_call == 0xE8
        && seed_target == seed as isize
        && std::slice::from_raw_parts(seed, 8) == K_SEARCH_HEAD
        && std::slice::from_raw_parts(allowed, K_ALLOWED_HEAD.len()) == K_ALLOWED_HEAD
        && std::slice::from_raw_parts(hand_over, K_HAND_OVER_HEAD.len()) == K_HAND_OVER_HEAD
        && ho_target == (base + K_START_JOB_RVA) as isize;

    if !bytes_ok {
        log_line("graph router skipped (search hooks already taken or code differs); using trial search");
        return false;
    }

    let page = alloc_near(search as usize, 0x1000);
    if page.is_null() {
        log_line("graph router skipped (no near trampoline memory); using trial search");
        return false;
    }
    let slice = std::slice::from_raw_parts_mut(page, 0x1000);
    // +0: jump to search_hook
    write_far_jump(&mut slice[0..14], search_hook as *const () as usize);
    // +16: jump to seed_hook
    write_far_jump(&mut slice[16..30], seed_hook as *const () as usize);
    // +32: original kSearch prologue (8 bytes) + jump to kSearch + 8
    slice[32..40].copy_from_slice(&K_SEARCH_HEAD);
    write_far_jump(&mut slice[40..54], (search as usize) + 8);
    // +64: jump to hand_over_hook
    write_far_jump(&mut slice[64..78], hand_over_hook as *const () as usize);

    SEARCH_ORIG.store(page.add(32) as *mut c_void, Ordering::Release);

    let search_gap = (page as isize) - ((search as isize) + 5);
    let seed_gap = ((page as isize) + 16) - ((seed_call as isize) + 5);
    let ho_gap = ((page as isize) + 64) - ((hand_over as isize) + 5);
    if i32::try_from(search_gap).is_err()
        || i32::try_from(seed_gap).is_err()
        || i32::try_from(ho_gap).is_err()
    {
        return false;
    }

    let mut ho_patch = [0u8; 8];
    ptr::copy_nonoverlapping(hand_over, ho_patch.as_mut_ptr(), 8);
    ho_patch[0] = 0xE9;
    ho_patch[1..5].copy_from_slice(&(ho_gap as i32).to_le_bytes());
    ho_patch[5] = 0x90;
    ho_patch[6] = 0x90;

    let mut seed_patch = [0u8; 8];
    ptr::copy_nonoverlapping(seed_call, seed_patch.as_mut_ptr(), 8);
    seed_patch[1..5].copy_from_slice(&(seed_gap as i32).to_le_bytes());

    let mut search_patch = [0x90u8; 8];
    search_patch[0] = 0xE9;
    search_patch[1..5].copy_from_slice(&(search_gap as i32).to_le_bytes());

    let old_ho = *(hand_over as *const u64);
    let old_seed = *(seed_call as *const u64);
    if !write8(hand_over, u64::from_le_bytes(ho_patch)) {
        return false;
    }
    if !write8(seed_call, u64::from_le_bytes(seed_patch)) {
        let _ = write8(hand_over, old_ho);
        return false;
    }
    if !write8(search, u64::from_le_bytes(search_patch)) {
        let _ = write8(seed_call, old_seed);
        let _ = write8(hand_over, old_ho);
        return false;
    }

    GRAPH_ACTIVE.store(true, Ordering::Release);
    log_line("graph router active (multi-seed 0x531C4A0)");
    true
}

unsafe extern "C" fn hand_over_hook(task: *mut u8) -> *mut c_void {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        note_hand_over(task);
    }));
    let base = GAME_BASE.load(Ordering::Acquire);
    let start_job: StartJobFn = std::mem::transmute(base + K_START_JOB_RVA);
    start_job(task.add(0x2B0) as *mut c_void, task.add(0x210) as *mut c_void, 4)
}

/// Fault-safe read for external/volatile game pointers (avoids uncaught AV in Rust hooks).
unsafe fn peek<T: Copy>(addr: *const u8) -> Option<T> {
    if addr.is_null() {
        return None;
    }
    let mut val = std::mem::MaybeUninit::<T>::uninit();
    let mut got = 0usize;
    let ok = ReadProcessMemory(
        GetCurrentProcess(),
        addr as *const c_void,
        val.as_mut_ptr() as *mut c_void,
        std::mem::size_of::<T>(),
        &mut got,
    );
    (ok != 0 && got == std::mem::size_of::<T>()).then(|| val.assume_init())
}

unsafe fn note_hand_over(task: *const u8) {
    if task.is_null() {
        return;
    }
    let Some(ctx) = peek::<*const u8>(task.add(8)) else { return };
    if ctx.is_null() {
        return;
    }
    let Some(holder) = peek::<*const u8>(ctx.add(0x58)) else { return };
    if holder.is_null() {
        return;
    }
    let Some(slot_ptr) = peek::<*const u8>(holder.add(8)) else { return };
    if slot_ptr.is_null() {
        return;
    }
    let base = GAME_BASE.load(Ordering::Acquire);
    let Some(mgr) = peek::<*const u8>((base + K_GPS_MANAGER_RVA) as *const u8) else { return };
    if mgr.is_null() {
        return;
    }
    let Some(slots) = peek::<*const u8>(mgr.add(0x30)) else { return };
    if slots.is_null() {
        return;
    }
    let mut slot_idx = None;
    for i in 0..K_SLOTS {
        if slots.add(i * K_SLOT_SIZE) == slot_ptr {
            slot_idx = Some(i);
            break;
        }
    }
    let Some(i) = slot_idx else { return };
    let Some(from) = peek::<[f32; 3]>(task.add(0x210)) else { return };
    let Some(to) = peek::<[f32; 3]>(task.add(0x220)) else { return };
    let Some(slot_type) = peek::<u8>(slot_ptr.add(K_SLOT_TYPE_OFF)) else { return };
    let is_waypoint = i == 0 && slot_type == 4;
    let seq = ASKED_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    AcquireSRWLockExclusive(ASKED_LOCK.0.get());
    ASKED[i] = AskedSlot {
        used: true,
        is_waypoint,
        seq,
        from,
        to,
    };
    ReleaseSRWLockExclusive(ASKED_LOCK.0.get());
}

unsafe extern "C" fn seed_hook(graph: *mut c_void, params: *mut c_void, filter: *mut c_void) -> bool {
    if !filter.is_null() {
        ptr::copy_nonoverlapping(filter as *const u8, ptr::addr_of_mut!(SEEN_FILTER) as *mut u8, 0x18);
        HAVE_FILTER = true;
    }
    let base = GAME_BASE.load(Ordering::Acquire);
    let orig: SeedFn = std::mem::transmute(base + K_SEED_RVA);
    orig(graph, params, filter)
}

unsafe extern "C" fn search_hook() {
    let mine = !SEARCH_BUSY.swap(true, Ordering::Acquire);
    if mine {
        HAVE_FILTER = false;
    }
    let orig: SearchFn = std::mem::transmute(SEARCH_ORIG.load(Ordering::Acquire));
    orig();
    if mine {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            reroute();
        }));
        SEARCH_BUSY.store(false, Ordering::Release);
    }
}

unsafe fn is_gps_request(p: *const u8) -> bool {
    *(p.add(0x28) as *const u32) == 0xA00
        && *p.add(0x8A) == 1
        && *p.add(0x8B) == 1
        && *p.add(0x8C) == 1
}

fn pick_matching_slot(asked: &[AskedSlot; K_SLOTS], from: [f32; 3], to: [f32; 3]) -> Option<(usize, bool)> {
    // When Fastest GPS is Off, slot 0 and slot 3 request the exact same (from, to);
    // pick the most recently handed-over slot so slot 3 isn't shadowed by slot 0.
    asked
        .iter()
        .enumerate()
        .filter(|(_, a)| a.used && a.from == from && a.to == to)
        .max_by_key(|(_, a)| a.seq)
        .map(|(i, a)| (i, a.is_waypoint))
}

unsafe fn matching_slot(p: *const u8) -> Option<(usize, bool)> {
    let mut from = [0.0f32; 3];
    let mut to = [0.0f32; 3];
    ptr::copy_nonoverlapping(p, from.as_mut_ptr() as *mut u8, 12);
    ptr::copy_nonoverlapping(p.add(0x10), to.as_mut_ptr() as *mut u8, 12);
    AcquireSRWLockShared(ASKED_LOCK.0.get());
    let found = pick_matching_slot(&*ptr::addr_of!(ASKED), from, to);
    ReleaseSRWLockShared(ASKED_LOCK.0.get());
    found
}

struct LiveRules {
    filter: [u8; 0x18],
    allowed_fn: AllowedFn,
    cost_fn: CostFn,
}

impl GraphRules for LiveRules {
    fn allowed(&self, from: &Junction, to: &Junction, edge: &Edge, lenient: bool) -> bool {
        let ok = unsafe { (self.allowed_fn)(self.filter.as_ptr(), from, to, edge) };
        if ok {
            return true;
        }
        if !lenient || (self.filter[0] & 2) != 0 || !(to.edge_count >= 3 || (to.flags_c & 0x10) != 0)
        {
            return false;
        }
        if (self.filter[0] & 8) == 0 {
            return true;
        }
        if (self.filter[0] & 4) != 0
            && ((edge.flags & 1) != 0 || ((from.flags_30 | to.flags_30) & 0x0080_0000) != 0)
        {
            return true;
        }
        edge.lanes_a != 0
    }

    fn edge_cost(&self, to: &Junction, edge: &Edge) -> u32 {
        let c = unsafe { (self.cost_fn)(0, to, edge, self.filter.as_ptr()) };
        c.min(0x0100_0000)
    }
}

unsafe fn reroute() {
    let base = GAME_BASE.load(Ordering::Acquire);
    let p = *((base + K_PARAMS_RVA) as *const *mut u8);
    if p.is_null() || !HAVE_FILTER || !is_gps_request(p) || *p.add(0x30) != 1 {
        return;
    }
    let Some((slot, is_waypoint)) = matching_slot(p) else {
        return;
    };
    let game_fastest = GAME_FASTEST.load(Ordering::Relaxed);
    let want = match slot {
        0 => is_waypoint && game_fastest,
        3 => !TRIAL_SLOT_PREEMPTED.load(Ordering::Acquire),
        _ => false,
    };
    if !want {
        return;
    }

    let Some(roads) = peek::<*const u8>((base + K_PATHFIND_RVA) as *const u8) else { return };
    if roads.is_null() {
        return;
    }
    let Some(graph) = peek::<*const u8>(roads.add(0xB4F0)) else { return };
    if graph.is_null() {
        return;
    }
    let Some(ja) = peek::<*const u8>(graph) else { return };
    let Some(ea) = peek::<*const u8>(graph.add(8)) else { return };
    if ja.is_null() || ea.is_null() {
        return;
    }
    let Some(j_count_u32) = peek::<u32>(ja.add(4)) else { return };
    let Some(j_ptr) = peek::<*const Junction>(ja.add(8)) else { return };
    let Some(e_count_u32) = peek::<u32>(ea.add(4)) else { return };
    let Some(e_ptr) = peek::<*const Edge>(ea.add(8)) else { return };
    let j_count = j_count_u32 as usize;
    let e_count = e_count_u32 as usize;
    let Some(cost_fn_ptr) = peek::<usize>((base + K_COST_FN_RVA) as *const u8) else { return };
    if j_ptr.is_null()
        || e_ptr.is_null()
        || cost_fn_ptr == 0
        || !(3..=K_LABEL_COUNT).contains(&j_count)
        || e_count == 0
        || e_count > 1_000_000
    {
        return;
    }
    // Probe first & last elements so an unmapped graph array cannot fault the search thread.
    if peek::<Junction>(j_ptr as *const u8).is_none()
        || peek::<Junction>(j_ptr.add(j_count - 1) as *const u8).is_none()
        || peek::<Edge>(e_ptr as *const u8).is_none()
        || peek::<Edge>(e_ptr.add(e_count - 1) as *const u8).is_none()
    {
        return;
    }
    let junctions = std::slice::from_raw_parts(j_ptr, j_count);
    let edges = std::slice::from_raw_parts(e_ptr, e_count);
    let labels_a = std::slice::from_raw_parts_mut((base + K_LABELS_RVA) as *mut Label, K_LABEL_COUNT);
    let labels_b = std::slice::from_raw_parts_mut(
        ((base + K_LABELS_RVA) as *mut Label).add(K_LABEL_COUNT),
        K_LABEL_COUNT,
    );

    let start = u32::from(*(p.add(0x22) as *const u16));
    let orig_goal = u32::from(*(p.add(0x26) as *const u16));
    let last_edge_count = *(p.add(0x70) as *const u32) as usize;
    if last_edge_count > 16 {
        return;
    }
    let mut last_edges = [0u8; 16];
    ptr::copy_nonoverlapping(p.add(0x74), last_edges.as_mut_ptr(), last_edge_count);

    let Some((baseline_steps, baseline_len_m)) =
        from_labels(junctions, edges, labels_a, labels_b, start, orig_goal)
    else {
        return;
    };

    let rules = LiveRules {
        filter: SEEN_FILTER,
        allowed_fn: std::mem::transmute(base + K_ALLOWED_RVA),
        cost_fn: std::mem::transmute(cost_fn_ptr),
    };

    let mut lenient = false;
    for s in &baseline_steps {
        let j = &junctions[s.junction as usize];
        let e = &edges[j.first_edge as usize + s.edge as usize];
        let to = e.target >> 16;
        if let Some(rev) = reverse_edge(junctions, edges, s.junction, e, to) {
            let rev_e = &edges[junctions[to as usize].first_edge as usize + rev as usize];
            if !rules.allowed(&junctions[to as usize], j, rev_e, false) {
                lenient = true;
                break;
            }
        }
    }

    let by_distance = (baseline_len_m as f32) < K_SHORT_TRIP_M;
    let pin_x = *(p.add(0x10) as *const f32);
    let pin_y = *(p.add(0x14) as *const f32);

    let t0 = Instant::now();

    let candidates = collect_goal_candidates(junctions, edges, start, orig_goal, pin_x, pin_y);
    let sp = SearchParams {
        start,
        orig_goal,
        first_edge: *p.add(0x64),
        first_edge_penalty: *(p.add(0x68) as *const u32),
        last_edges,
        last_edge_count,
        last_edge_penalty: *(p.add(0x84) as *const u32),
        banned_turns_hard: (rules.filter[0] & 0x10) != 0,
        ignore_turn_bans: (rules.filter[0] & 8) == 0,
        lenient,
        by_distance,
    };
    let baseline_cost = measure_route_cost(junctions, edges, &rules, &baseline_steps, &sp);

    let ws = (*ptr::addr_of_mut!(WORKSPACE)).get_or_insert_with(SearchWorkspace::new);
    let (exact, shift) = ws.plan_route(
        junctions,
        edges,
        &rules,
        &sp,
        &candidates,
        baseline_len_m,
        baseline_cost,
    );
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    // Never overwrite `p + 0x24` (`orig_goal`) or write a non-`orig_goal` route into `kLabels`:
    // GTA VI reads `p + 0x24` after `kSearch` to unsplit its temporary goal junction (`J63806`)
    // back out of the road graph; changing it leaves severed dangling edges in memory.
    let exact_applied = exact.filter(|r| to_labels(r, labels_a, labels_b));
    if let Some(ref shifted) = shift {
        let g = &junctions[shifted.goal as usize];
        let shift_m = (g.x - pin_x).hypot(g.y - pin_y);
        set_shift_hint(
            slot,
            Some(ShiftHint {
                pin: Point { x: pin_x, y: pin_y, z: 0.0 },
                target: Point { x: g.x, y: g.y, z: g.z },
            }),
        );
        let ref_len = exact_applied.as_ref().map_or(baseline_len_m, |r| r.length_m);
        log_line(&format!(
            "graph shift hint {} m -> {} m (target {shift_m:.0} m, {} cands, slot={slot}, {ms:.1} ms)",
            ref_len, shifted.length_m, candidates.len()
        ));
    } else {
        set_shift_hint(slot, None);
        if let Some(exact) = exact_applied {
            let mode = if exact.by_distance { "shortest <1km" } else { "faster" };
            log_line(&format!(
                "graph route {} m -> {} m ({mode}, slot={slot}, {ms:.1} ms)",
                baseline_len_m, exact.length_m
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_junction(idx: u32, x: f32, y: f32, z: f32, first_edge: u32, edge_count: u8) -> Junction {
        Junction {
            x,
            y,
            z,
            flags_c: 0,
            flags_10: 0,
            id: idx << 16,
            pad18: [0; 0x0C],
            speed_half: 0x4C00,
            pad26: [0; 5],
            road_type: 3,
            edge_count,
            pad2d: [0; 2],
            component: 2,
            flags_30: 0,
            node: idx & 0xFFFF,
            first_edge,
        }
    }

    fn mk_edge(target: u32, length: u16, cost_tag: u16) -> Edge {
        Edge {
            target: target << 16,
            length,
            lanes_a: 1,
            lanes_b: 1,
            b8: 0,
            b9: 0,
            turn_mask: 0xFFFF,
            flags: 0,
            h10: cost_tag,
            h12: 0,
        }
    }

    struct TestRules;
    impl GraphRules for TestRules {
        fn allowed(&self, _from: &Junction, _to: &Junction, _edge: &Edge, _lenient: bool) -> bool {
            true
        }
        fn edge_cost(&self, _to: &Junction, edge: &Edge) -> u32 {
            // h10 holds per-metre time weight when non-zero, else 10 units/m.
            let w = if edge.h10 > 0 { u32::from(edge.h10) } else { 10 };
            u32::from(edge.length) * w
        }
    }

    #[test]
    fn multi_seed_picks_opposite_carriageway_and_ignores_overpass() {
        // 0 (start) -> 1 (near carriageway, 200 m) -> 2 (u-turn loop, 500 m) -> 3 (orig_goal, far side)
        // 4 (overpass 20 m higher, 50 m from start) must be rejected by z-filter.
        let mut edges = Vec::new();
        let mut j = Vec::new();
        // J0 at (0, 0, 0): -> J1 (200 m), -> J4 (50 m)
        j.push(mk_junction(0, 0.0, 0.0, 0.0, edges.len() as u32, 2));
        edges.push(mk_edge(1, 200, 10));
        edges.push(mk_edge(4, 50, 10));
        // J1 at (200, 0, 0): -> J0 (200 m), -> J2 (300 m)
        j.push(mk_junction(1, 200.0, 0.0, 0.0, edges.len() as u32, 2));
        edges.push(mk_edge(0, 200, 10));
        edges.push(mk_edge(2, 300, 10));
        // J2 at (500, 0, 0): -> J1 (300 m), -> J3 (300 m)
        j.push(mk_junction(2, 500.0, 0.0, 0.0, edges.len() as u32, 2));
        edges.push(mk_edge(1, 300, 10));
        edges.push(mk_edge(3, 300, 10));
        // J3 (orig_goal) at (200, 16, 0): -> J2 (300 m)
        j.push(mk_junction(3, 200.0, 16.0, 0.0, edges.len() as u32, 1));
        edges.push(mk_edge(2, 300, 10));
        // J4 (overpass) at (200, 16, 20): -> J0 (50 m)
        j.push(mk_junction(4, 200.0, 16.0, 20.0, edges.len() as u32, 1));
        edges.push(mk_edge(0, 50, 10));

        let cands = collect_goal_candidates(&j, &edges, 0, 3, 200.0, 16.0);
        assert!(cands.iter().any(|&(g, _)| g == 1), "opposite carriageway is seeded");
        assert!(!cands.iter().any(|&(g, _)| g == 4), "overpass 20 m above is excluded");

        let sp = SearchParams {
            start: 0,
            orig_goal: 3,
            first_edge: 0xFF,
            first_edge_penalty: 0,
            last_edges: [0; 16],
            last_edge_count: 0,
            last_edge_penalty: 0,
            banned_turns_hard: false,
            ignore_turn_bans: false,
            lenient: false,
            by_distance: false,
        };
        let mut ws = SearchWorkspace::new();
        let solved = ws.solve_multi_seed(&j, &edges, &TestRules, &sp, &cands).unwrap();
        assert_eq!(solved.goal, 1);
        assert_eq!(solved.length_m, 200);
        assert!(should_adopt(&solved, 3, 800, 8000));

        let empty = Label { cost: u32::MAX, estimate: u32::MAX, next: 0xFF, next2: 0xFF, bits: 0, pad_b: 0 };
        let mut a = vec![empty; 8];
        let mut b = vec![empty; 8];
        assert!(to_labels(&solved, &mut a, &mut b));
        let (round_steps, round_len) = from_labels(&j, &edges, &a, &b, 0, 1).unwrap();
        assert_eq!(round_steps, solved.steps);
        assert_eq!(round_len, 200);
    }

    #[test]
    fn exact_pin_shortest_beats_stopping_short_on_same_road() {
        // J0 -> J1 (247 m, 12 m from pin) -> J2 (12 m, exact pin at 259 m)
        let mut edges = Vec::new();
        let mut j = Vec::new();
        j.push(mk_junction(0, 0.0, 0.0, 0.0, 0, 1));
        edges.push(mk_edge(1, 247, 10));
        j.push(mk_junction(1, 247.0, 0.0, 0.0, 1, 2));
        edges.push(mk_edge(0, 247, 10));
        edges.push(mk_edge(2, 12, 10));
        j.push(mk_junction(2, 259.0, 0.0, 0.0, 3, 1));
        edges.push(mk_edge(1, 12, 10));

        let cands = collect_goal_candidates(&j, &edges, 0, 2, 259.0, 0.0);
        let sp = SearchParams {
            start: 0,
            orig_goal: 2,
            first_edge: 0xFF,
            first_edge_penalty: 0,
            // Even if GTA VI preferred arriving from a different edge on orig_goal, distance mode
            // must still finish at orig_goal instead of stopping 12 m short at J1.
            last_edges: [99; 16],
            last_edge_count: 1,
            last_edge_penalty: 1125,
            banned_turns_hard: false,
            ignore_turn_bans: false,
            lenient: false,
            by_distance: true,
        };
        let mut ws = SearchWorkspace::new();
        let solved = ws.solve_multi_seed(&j, &edges, &TestRules, &sp, &cands).unwrap();
        assert_eq!(solved.goal, 2, "exact pin wins over stopping 12 m short despite last_edge_penalty");
        assert_eq!(solved.length_m, 259);
    }

    #[test]
    fn dijkstra_finds_optimal_ultra_fast_highway_detour() {
        // Direct city street J0 -> J2: 1000 m at 10 units/m = 10,000.
        // Curved highway J0 -> J1 -> J2: 1400 m total at 2 units/m = 2,800 (below any naive 3+/m heuristic).
        let mut edges = Vec::new();
        let mut j = Vec::new();
        j.push(mk_junction(0, 0.0, 0.0, 0.0, 0, 2));
        edges.push(mk_edge(2, 1000, 10));
        edges.push(mk_edge(1, 700, 2));
        j.push(mk_junction(1, 500.0, 500.0, 0.0, 2, 2));
        edges.push(mk_edge(0, 700, 2));
        edges.push(mk_edge(2, 700, 2));
        j.push(mk_junction(2, 1000.0, 0.0, 0.0, 4, 2));
        edges.push(mk_edge(0, 1000, 10));
        edges.push(mk_edge(1, 700, 2));

        let sp = SearchParams {
            start: 0,
            orig_goal: 2,
            first_edge: 0xFF,
            first_edge_penalty: 0,
            last_edges: [0; 16],
            last_edge_count: 0,
            last_edge_penalty: 0,
            banned_turns_hard: false,
            ignore_turn_bans: false,
            lenient: false,
            by_distance: false,
        };
        let mut ws = SearchWorkspace::new();
        let solved = ws.solve_multi_seed(&j, &edges, &TestRules, &sp, &[(2, 0.0)]).unwrap();
        assert_eq!(solved.cost, 2800);
        assert_eq!(solved.length_m, 1400);
        assert_eq!(solved.steps.len(), 2);
    }

    #[test]
    fn region_count_enforces_200_region_limit() {
        let j: Vec<Junction> = (0..205).map(|i| mk_junction(i, i as f32 * 10.0, 0.0, 0.0, 0, 0)).collect();
        let steps: Vec<Step> = (0..200).map(|i| Step { junction: i, edge: 0 }).collect();
        assert!(region_count(&j, &steps) > K_MAX_ROUTE_REGIONS);
        assert!(region_count(&j, &steps[..199]) <= K_MAX_ROUTE_REGIONS);
    }

    #[test]
    fn pick_matching_slot_prefers_latest_when_slot3_matches_slot0() {
        let from = [-6319.0, 3283.0, 5.0];
        let to = [-6411.7, 3453.2, 5.0];
        let mut asked = [AskedSlot::empty(); K_SLOTS];
        asked[0] = AskedSlot { used: true, is_waypoint: true, seq: 1, from, to };
        assert_eq!(pick_matching_slot(&asked, from, to), Some((0, true)));
        asked[3] = AskedSlot { used: true, is_waypoint: false, seq: 2, from, to };
        assert_eq!(pick_matching_slot(&asked, from, to), Some((3, false)));
    }

    #[test]
    fn should_adopt_accepts_faster_highway_shift_on_long_trip() {
        let solved = SolvedRoute {
            steps: vec![Step { junction: 0, edge: 0 }],
            goal: 2,
            cost: 29_000,
            length_m: 2941,
            by_distance: false,
        };
        assert!(should_adopt(&solved, 1, 3022, 30_200));
        // Trivial time gain (< 5 s) is still rejected.
        assert!(!should_adopt(&solved, 1, 3022, 29_500));

        // Distance mode (< 1 km) must never replace orig_goal with a longer route even if cost is lower.
        let longer_short = SolvedRoute {
            steps: vec![Step { junction: 0, edge: 0 }],
            goal: 1,
            cost: 379,
            length_m: 379,
            by_distance: true,
        };
        assert!(!should_adopt(&longer_short, 1, 368, 470));
    }

    #[test]
    fn workspace_reuse_across_growing_edge_slice_does_not_collide() {
        let mut ws = SearchWorkspace::new();
        let sp = SearchParams {
            start: 0,
            orig_goal: 1,
            first_edge: 0xFF,
            first_edge_penalty: 0,
            last_edges: [0; 16],
            last_edge_count: 0,
            last_edge_penalty: 0,
            banned_turns_hard: false,
            ignore_turn_bans: false,
            lenient: false,
            by_distance: true,
        };
        // First search: J0 <-> J1 (200 m).
        let j1 = vec![
            mk_junction(0, 0.0, 0.0, 0.0, 0, 1),
            mk_junction(1, 200.0, 0.0, 0.0, 1, 1),
        ];
        let e1 = vec![mk_edge(1, 200, 10), mk_edge(0, 200, 10)];
        let r1 = ws.solve_multi_seed(&j1, &e1, &TestRules, &sp, &[(1, 0.0)]).unwrap();
        assert_eq!(r1.length_m, 200);

        // Second search on the same workspace with a larger graph: J0 -> J2 -> J1 (120 m).
        let j2 = vec![
            mk_junction(0, 0.0, 0.0, 0.0, 0, 2),
            mk_junction(1, 200.0, 0.0, 0.0, 2, 2),
            mk_junction(2, 60.0, 0.0, 0.0, 4, 2),
        ];
        let e2 = vec![
            mk_edge(1, 200, 10),
            mk_edge(2, 60, 10),
            mk_edge(0, 200, 10),
            mk_edge(2, 60, 10),
            mk_edge(0, 60, 10),
            mk_edge(1, 60, 10),
        ];
        let r2 = ws.solve_multi_seed(&j2, &e2, &TestRules, &sp, &[(1, 0.0)]).unwrap();
        assert_eq!(r2.length_m, 120);
        assert_eq!(r2.steps.len(), 2);
    }

    #[test]
    fn relax_enforces_turn_mask_and_first_edge_penalty() {
        // J0 -> J1 -> J2 (200 m total, 2000 cost), with J0->J1->J2 turn banned by turn_mask.
        // Alternate J0 -> J3 -> J2 (250 m total, 2500 cost) has no turn ban.
        let j = vec![
            mk_junction(0, 0.0, 0.0, 0.0, 0, 2),
            mk_junction(1, 100.0, 0.0, 0.0, 2, 2),
            mk_junction(2, 200.0, 0.0, 0.0, 4, 2),
            mk_junction(3, 100.0, 50.0, 0.0, 6, 2),
        ];
        let mut e0_to_1 = mk_edge(1, 100, 10);
        // At J1, outgoing edge to J2 is edge offset 1; clearing bit 1 bans J0 -> J1 -> J2.
        e0_to_1.turn_mask = !(1u16 << 1);
        let edges = vec![
            e0_to_1,               // J0 e0 -> J1
            mk_edge(3, 125, 10),   // J0 e1 -> J3
            mk_edge(0, 100, 10),   // J1 e0 -> J0
            mk_edge(2, 100, 10),   // J1 e1 -> J2
            mk_edge(1, 100, 10),   // J2 e0 -> J1
            mk_edge(3, 125, 10),   // J2 e1 -> J3
            mk_edge(0, 125, 10),   // J3 e0 -> J0
            mk_edge(2, 125, 10),   // J3 e1 -> J2
        ];

        let mut ws = SearchWorkspace::new();
        let base_sp = |banned_hard, first_edge, first_pen| SearchParams {
            start: 0,
            orig_goal: 2,
            first_edge,
            first_edge_penalty: first_pen,
            last_edges: [0; 16],
            last_edge_count: 0,
            last_edge_penalty: 0,
            banned_turns_hard: banned_hard,
            ignore_turn_bans: false,
            lenient: false,
            by_distance: false,
        };

        // Soft turn ban adds K_BANNED_TURN_COST (1125 -> 3125 > 2500), so J0->J3->J2 wins.
        let soft = ws.solve_multi_seed(&j, &edges, &TestRules, &base_sp(false, 0xFF, 0), &[(2, 0.0)]).unwrap();
        assert_eq!(soft.steps[0].edge, 1);
        assert_eq!(soft.cost, 2500);

        // Ignoring turn bans (Fastest GPS wrong-way mode) lets the shorter J0->J1->J2 route win cleanly.
        let mut fastest_sp = base_sp(true, 0xFF, 0);
        fastest_sp.ignore_turn_bans = true;
        let wrong_way = ws.solve_multi_seed(&j, &edges, &TestRules, &fastest_sp, &[(2, 0.0)]).unwrap();
        assert_eq!(wrong_way.steps[0].edge, 0);
        assert_eq!(wrong_way.cost, 2000);
        assert_eq!(measure_route_cost(&j, &edges, &TestRules, &wrong_way.steps, &fastest_sp), 2000);

        // Hard turn ban also rejects J0->J1->J2 even if J0 must start on edge 0 -> no route.
        assert!(ws.solve_multi_seed(&j, &edges, &TestRules, &base_sp(true, 0, 0), &[(2, 0.0)]).is_none());

        // Soft turn ban + large first_edge_penalty preferring edge 0 makes J0->J1->J2 win (3125 < 2500 + 2000).
        let pref0 = ws.solve_multi_seed(&j, &edges, &TestRules, &base_sp(false, 0, 2000), &[(2, 0.0)]).unwrap();
        assert_eq!(pref0.steps[0].edge, 0);
        assert_eq!(pref0.cost, 2000 + K_BANNED_TURN_COST);

        // measure_route_cost must match solved.cost when first_edge, soft turn, and last_edge penalties all apply.
        let mut penalized_sp = base_sp(false, 1, 2000);
        penalized_sp.last_edges[0] = 1; // prefer arriving at J2 from J3 (edge 1), not J1 (edge 0)
        penalized_sp.last_edge_count = 1;
        penalized_sp.last_edge_penalty = 900;
        let only_j1_edges = vec![
            e0_to_1,               // J0 e0 -> J1
            mk_edge(0, 100, 10),   // J1 e0 -> J0
            mk_edge(2, 100, 10),   // J1 e1 -> J2
            mk_edge(1, 100, 10),   // J2 e0 -> J1
        ];
        let only_j1_j = vec![
            mk_junction(0, 0.0, 0.0, 0.0, 0, 1),
            mk_junction(1, 100.0, 0.0, 0.0, 1, 2),
            mk_junction(2, 200.0, 0.0, 0.0, 3, 1),
        ];
        let solved = ws
            .solve_multi_seed(&only_j1_j, &only_j1_edges, &TestRules, &penalized_sp, &[(2, 0.0)])
            .unwrap();
        let measured = measure_route_cost(&only_j1_j, &only_j1_edges, &TestRules, &solved.steps, &penalized_sp);
        assert_eq!(measured, solved.cost);
        assert_eq!(measured, 2000 + K_BANNED_TURN_COST + 900 + 2000);

        // Same parity check in distance mode (< 1 km: last_edge_penalty skipped, start/turn penalties / 11).
        penalized_sp.by_distance = true;
        let solved_d = ws
            .solve_multi_seed(&only_j1_j, &only_j1_edges, &TestRules, &penalized_sp, &[(2, 0.0)])
            .unwrap();
        let measured_d = measure_route_cost(&only_j1_j, &only_j1_edges, &TestRules, &solved_d.steps, &penalized_sp);
        assert_eq!(measured_d, solved_d.cost);
        assert_eq!(measured_d, 200 + K_BANNED_TURN_COST / 11 + 2000 / 11);
    }

    #[test]
    fn plan_route_falls_back_to_orig_goal_when_shifted_winner_is_rejected() {
        // Pin mid-block at (1010, 0) between J1 (1000, 0) and orig_goal = J2 (1020, 0).
        // Baseline city route J0->J2: 1020 m, cost 10_200.
        // Faster-but-longer highway route J0->J3->J1->J2: 1120 m total, cost 2_400.
        // Multi-seed hits J1 first (1100 m, cost 2_200), which fails should_adopt (len_gain=0 < 60),
        // so plan_route must fall back to orig_goal=J2 and still adopt the faster 2_400 route.
        let j = vec![
            mk_junction(0, 0.0, 0.0, 0.0, 0, 2),
            mk_junction(1, 1000.0, 0.0, 0.0, 2, 2),
            mk_junction(2, 1020.0, 0.0, 0.0, 4, 2),
            mk_junction(3, 500.0, 200.0, 0.0, 6, 2),
        ];
        let edges = vec![
            mk_edge(2, 1020, 10), // J0 e0 -> J2 (slow direct city baseline)
            mk_edge(3, 550, 2),   // J0 e1 -> J3 (fast highway)
            mk_edge(3, 550, 2),   // J1 e0 -> J3
            mk_edge(2, 20, 10),   // J1 e1 -> J2
            mk_edge(0, 1020, 10), // J2 e0 -> J0
            mk_edge(1, 20, 10),   // J2 e1 -> J1
            mk_edge(0, 550, 2),   // J3 e0 -> J0
            mk_edge(1, 550, 2),   // J3 e1 -> J1
        ];
        let cands = collect_goal_candidates(&j, &edges, 0, 2, 1010.0, 0.0);
        assert!(cands.iter().any(|&(g, _)| g == 1));
        let sp = SearchParams {
            start: 0,
            orig_goal: 2,
            first_edge: 0xFF,
            first_edge_penalty: 0,
            last_edges: [0; 16],
            last_edge_count: 0,
            last_edge_penalty: 0,
            banned_turns_hard: false,
            ignore_turn_bans: false,
            lenient: false,
            by_distance: false,
        };
        let mut ws = SearchWorkspace::new();
        let (exact, shift) = ws.plan_route(&j, &edges, &TestRules, &sp, &cands, 1020, 10_200);
        let exact = exact.expect("must fall back to orig_goal and adopt faster highway route");
        assert!(shift.is_none());
        assert_eq!(exact.goal, 2);
        assert_eq!(exact.cost, 2400);
        assert_eq!(exact.length_m, 1120);
    }

    #[test]
    fn plan_route_drops_shift_hint_when_exact_pin_already_captures_the_gain() {
        // Baseline 2400 m (cost 24_000). Exact highway route J0->J1->J2 is 2000 m (cost 6_105 + 1125 last_edge_penalty = 7_230).
        // Stopping 15 m short at J1 is 1985 m (cost 5_955 + 375 extra_end = 6_330 < 7_230), so raw multi-seed
        // picks J1 — but vs exact (2000 m), J1 only saves 15 m (< 60 m), so plan_route must return (Some(exact), None).
        let j = vec![
            mk_junction(0, 0.0, 0.0, 0.0, 0, 1),
            mk_junction(1, 1985.0, 0.0, 0.0, 1, 2),
            mk_junction(2, 2000.0, 0.0, 0.0, 3, 1),
        ];
        let edges = vec![
            mk_edge(1, 1985, 3),  // J0 e0 -> J1 (fast highway)
            mk_edge(0, 1985, 3),  // J1 e0 -> J0
            mk_edge(2, 15, 10),   // J1 e1 -> J2
            mk_edge(1, 15, 10),   // J2 e0 -> J1
        ];
        let cands = collect_goal_candidates(&j, &edges, 0, 2, 2000.0, 0.0);
        assert!(cands.iter().any(|&(g, _)| g == 1));
        let sp = SearchParams {
            start: 0,
            orig_goal: 2,
            first_edge: 0xFF,
            first_edge_penalty: 0,
            last_edges: [99; 16],
            last_edge_count: 1,
            last_edge_penalty: 1125,
            banned_turns_hard: false,
            ignore_turn_bans: false,
            lenient: false,
            by_distance: false,
        };
        let mut ws = SearchWorkspace::new();
        let (exact, shift) = ws.plan_route(&j, &edges, &TestRules, &sp, &cands, 2400, 24_000);
        let exact = exact.expect("exact-pin highway shortcut must be adopted");
        assert_eq!(exact.goal, 2);
        assert_eq!(exact.length_m, 2000);
        assert!(shift.is_none(), "15 m gain over exact-pin route must not emit a shift hint");
    }

    #[test]
    fn plan_route_emits_shift_hint_when_shifted_endpoint_beats_exact_pin() {
        // Baseline 2400 m / cost 24_000. Exact pin J2 route is 2000 m / cost 6_000.
        // Shifted J1 route is 1750 m / cost 5_250: 250 m and 750 time units better than exact,
        // clearing both adoption thresholds, so plan_route returns (Some(exact), Some(shift)).
        let j = vec![
            mk_junction(0, 0.0, 0.0, 0.0, 0, 2),
            mk_junction(1, 1990.0, 0.0, 0.0, 2, 1),
            mk_junction(2, 2000.0, 0.0, 0.0, 3, 2),
        ];
        let edges = vec![
            mk_edge(1, 1750, 3), // J0 e0 -> J1
            mk_edge(2, 2000, 3), // J0 e1 -> J2 (orig_goal)
            mk_edge(0, 1750, 3), // J1 e0 -> J0
            mk_edge(0, 2000, 3), // J2 e0 -> J0
            mk_edge(1, 1750, 3), // J2 e1 -> J1
        ];
        let cands = collect_goal_candidates(&j, &edges, 0, 2, 1995.0, 0.0);
        assert!(cands.iter().any(|&(g, _)| g == 1));
        assert!(cands.iter().any(|&(g, _)| g == 2));
        let sp = SearchParams {
            start: 0,
            orig_goal: 2,
            first_edge: 0xFF,
            first_edge_penalty: 0,
            last_edges: [0; 16],
            last_edge_count: 0,
            last_edge_penalty: 0,
            banned_turns_hard: false,
            ignore_turn_bans: false,
            lenient: false,
            by_distance: false,
        };
        let mut ws = SearchWorkspace::new();
        let (exact, shift) = ws.plan_route(&j, &edges, &TestRules, &sp, &cands, 2400, 24_000);
        let exact = exact.expect("exact-pin route must be adopted");
        let shift = shift.expect("shifted route beating exact-pin by full thresholds must emit a hint");
        assert_eq!(exact.goal, 2);
        assert_eq!(exact.length_m, 2000);
        assert_eq!(shift.goal, 1);
        assert_eq!(shift.length_m, 1750);
        assert_ne!(shift.goal, sp.orig_goal);
    }

    #[test]
    fn match_and_take_hint_matches_pin_and_slot_and_consumes_once() {
        let mut hints = [None; K_SLOTS];
        let pin = Point { x: -7633.3, y: 4682.5, z: 0.0 };
        let target = Point { x: -7656.5, y: 4720.4, z: 5.1 };
        hints[0] = Some(ShiftHint { pin, target });

        // Wrong slot or distant pin does not match or consume.
        assert_eq!(match_and_take_hint(&mut hints, 3, pin), None);
        assert_eq!(match_and_take_hint(&mut hints, 0, Point { x: -7600.0, y: 4682.5, z: 0.0 }), None);
        assert!(hints[0].is_some());

        // Nearby pin on matching slot consumes once.
        assert_eq!(
            match_and_take_hint(&mut hints, 0, Point { x: -7634.0, y: 4683.0, z: 7.2 }),
            Some(target)
        );
        assert_eq!(match_and_take_hint(&mut hints, 0, pin), None);
    }
}
