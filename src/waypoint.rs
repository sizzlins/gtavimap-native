//! App-side waypoint round trip: grace window, session freshness, and route ownership.

use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use crate::live::{LiveRoute, RouteUpdate};

const WAYPOINT_REPORT_GRACE: Duration = Duration::from_secs(3);

pub(super) fn waypoint_report_matches(a: Option<(f64, f64)>, b: Option<(f64, f64)>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => (a.0 - b.0).abs() <= 1.0 && (a.1 - b.1).abs() <= 1.0,
        _ => false,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct WaypointReport {
    pub reported: Option<(f64, f64)>,
    pub mtime: Option<SystemTime>,
    pub session_started_at: Option<SystemTime>,
}

#[derive(Clone, Copy)]
struct PendingRequest {
    expected: Option<(f64, f64)>,
    deadline: Instant,
}

pub struct WaypointExchange {
    waypoint: Option<(f64, f64)>,
    pending: Option<PendingRequest>,
    route: Option<LiveRoute>,
    last_report_mtime: Option<SystemTime>,
    report_floor: Option<SystemTime>,
}

impl WaypointExchange {
    pub fn new(initial: Option<(f64, f64)>) -> Self {
        Self {
            waypoint: initial,
            pending: None,
            route: None,
            last_report_mtime: None,
            report_floor: None,
        }
    }

    pub fn waypoint(&self) -> Option<(f64, f64)> {
        self.waypoint
    }

    pub fn clear_pending(&mut self) {
        self.pending = None;
    }

    /// Route matching the current waypoint (within 50 m and at least 2 points).
    pub fn active_route(&self) -> Option<&LiveRoute> {
        let (gx, gy) = self.waypoint?;
        let route = self.route.as_ref()?;
        let d = (route.waypoint.0 - gx).hypot(route.waypoint.1 - gy);
        (d <= 50.0 && route.points_uv.len() >= 2).then_some(route)
    }

    #[cfg(test)]
    pub fn route(&self) -> Option<&LiveRoute> {
        self.route.as_ref()
    }

    pub fn request(
        &mut self,
        pin: (f64, f64),
        now: Instant,
        write: impl FnOnce((f64, f64)) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        self.pending = None;
        write(pin)?;
        self.report_floor = self.last_report_mtime;
        if !waypoint_report_matches(self.waypoint, Some(pin)) {
            self.route = None;
        }
        self.waypoint = Some(pin);
        self.pending = Some(PendingRequest {
            expected: Some(pin),
            deadline: now + WAYPOINT_REPORT_GRACE,
        });
        Ok(())
    }

    pub fn clear(
        &mut self,
        now: Instant,
        write: Option<impl FnOnce() -> std::io::Result<()>>,
    ) -> std::io::Result<bool> {
        self.waypoint = None;
        self.route = None;
        self.pending = None;
        self.report_floor = self.last_report_mtime;
        let Some(write) = write else {
            return Ok(false);
        };
        write()?;
        self.pending = Some(PendingRequest {
            expected: None,
            deadline: now + WAYPOINT_REPORT_GRACE,
        });
        Ok(true)
    }

    pub fn observe_report(&mut self, report: WaypointReport, now: Instant) -> bool {
        let fresh = match (report.mtime, report.session_started_at) {
            (Some(mtime), Some(started)) => mtime >= started,
            _ => false,
        };
        if !fresh {
            return false;
        }
        if let Some(floor) = self.report_floor {
            if report.mtime.is_some_and(|mtime| mtime <= floor) {
                return false;
            }
            self.report_floor = None;
        }
        self.last_report_mtime = report.mtime;
        let reported = report.reported;
        if let Some(pending) = self.pending {
            if waypoint_report_matches(pending.expected, reported) || now >= pending.deadline {
                self.pending = None;
            }
        }
        if self.pending.is_none() && !waypoint_report_matches(self.waypoint, reported) {
            self.waypoint = reported;
            if self.active_route().is_none() {
                self.route = None;
            }
            return true;
        }
        false
    }

    pub fn observe_route(&mut self, update: RouteUpdate) -> bool {
        match update {
            RouteUpdate::Cleared => self.route.take().is_some(),
            RouteUpdate::Active(route) => {
                if self.route.as_ref() == Some(&route) {
                    false
                } else {
                    self.route = Some(route);
                    true
                }
            }
        }
    }
}

/// The waypoint bridge script with the clicked coordinates baked in. VISE
/// hot-reloads it on change and the fresh copy places the waypoint once.
/// Keep the body in sync with `mod/gtavimap_waypoint.luau`.
pub(super) fn waypoint_script(gx: f64, gy: f64, clear: bool) -> String {
    static WP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let ts = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = WP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let req_id = format!("{ts}-{seq}");
    include_str!("../mod/gtavimap_waypoint.luau")
        .replacen("local ENABLED = false", "local ENABLED = true", 1)
        .replacen("local REQ_ID = \"\"", &format!("local REQ_ID = \"{req_id}\""), 1)
        .replacen(
            "local CLEAR_WAYPOINT = false",
            &format!("local CLEAR_WAYPOINT = {clear}"),
            1,
        )
        .replacen(
            "local WAYPOINT_X = 0.0",
            &format!("local WAYPOINT_X = {gx:.1}"),
            1,
        )
        .replacen(
            "local WAYPOINT_Y = 0.0",
            &format!("local WAYPOINT_Y = {gy:.1}"),
            1,
        )
}

/// Atomically replace the bridge script (temp file plus rename in the same
/// folder, so the VISE watcher sees one clean change).
pub(super) fn write_waypoint_request(path: &Path, gx: f64, gy: f64, clear: bool) -> std::io::Result<()> {
    if !clear && (!gx.is_finite() || !gy.is_finite()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "non-finite waypoint coordinates",
        ));
    }
    let tmp = path.with_file_name("gtavimap_waypoint.luau.tmp");
    std::fs::write(&tmp, waypoint_script(gx, gy, clear))?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(waypoint: (f64, f64)) -> LiveRoute {
        LiveRoute {
            waypoint,
            length_m: 100.0,
            points_uv: vec![(0.0, 0.0), waypoint],
        }
    }

    fn fresh(pin: Option<(f64, f64)>) -> WaypointReport {
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        WaypointReport {
            reported: pin,
            mtime: Some(started + Duration::from_secs(1)),
            session_started_at: Some(started),
        }
    }

    #[test]
    fn request_ignores_stale_echo_inside_grace_then_accepts_expected_report() {
        let mut writes = Vec::new();
        let now = Instant::now();
        let mut ex = WaypointExchange::new(None);
        ex.request((20.0, 20.0), now, |p| {
            writes.push(Some(p));
            Ok(())
        })
        .unwrap();
        assert_eq!(writes, vec![Some((20.0, 20.0))]);
        assert_eq!(ex.waypoint(), Some((20.0, 20.0)));

        assert!(!ex.observe_report(fresh(Some((10.0, 10.0))), now + Duration::from_millis(50)));
        assert_eq!(ex.waypoint(), Some((20.0, 20.0)));

        assert!(!ex.observe_report(fresh(Some((20.4, 19.8))), now + Duration::from_millis(100)));
        assert_eq!(ex.waypoint(), Some((20.0, 20.0)));

        assert!(ex.observe_report(fresh(Some((11.5, 19.8))), now + Duration::from_millis(150)));
        assert_eq!(ex.waypoint(), Some((11.5, 19.8)));
    }

    #[test]
    fn unchanged_pre_request_report_is_suppressed_until_rewritten() {
        let now = Instant::now();
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let old_mtime = started + Duration::from_secs(1);
        let old_report = WaypointReport {
            reported: Some((5.0, 5.0)),
            mtime: Some(old_mtime),
            session_started_at: Some(started),
        };
        let mut ex = WaypointExchange::new(None);
        assert!(ex.observe_report(old_report, now));
        assert_eq!(ex.waypoint(), Some((5.0, 5.0)));

        ex.request((20.0, 20.0), now, |_| Ok(())).unwrap();
        assert!(!ex.observe_report(old_report, now + Duration::from_secs(4)));
        assert_eq!(ex.waypoint(), Some((20.0, 20.0)), "old raw report is not re-adopted");

        let rewritten = WaypointReport {
            mtime: Some(old_mtime + Duration::from_secs(1)),
            ..old_report
        };
        assert!(ex.observe_report(rewritten, now + Duration::from_secs(4)));
        assert_eq!(ex.waypoint(), Some((5.0, 5.0)));
    }

    #[test]
    fn report_after_grace_wins_over_pending_request() {
        let now = Instant::now();
        let mut ex = WaypointExchange::new(None);
        ex.request((30.0, 30.0), now, |_| Ok(())).unwrap();
        let deadline = now + Duration::from_secs(3);
        assert!(!ex.observe_report(fresh(Some((40.0, 40.0))), deadline - Duration::from_millis(1)));
        assert_eq!(ex.waypoint(), Some((30.0, 30.0)));
        assert!(ex.observe_report(fresh(Some((40.0, 40.0))), deadline));
        assert_eq!(ex.waypoint(), Some((40.0, 40.0)));
    }

    #[test]
    fn clear_clears_route_and_waits_for_cleared_report() {
        let mut cleared = false;
        let now = Instant::now();
        let mut ex = WaypointExchange::new(None);
        ex.request((1.0, 2.0), now, |_| Ok(())).unwrap();
        assert!(ex.observe_route(RouteUpdate::Active(route((1.0, 2.0)))));
        assert!(ex.active_route().is_some());

        assert!(ex
            .clear(
                now + Duration::from_millis(10),
                Some(|| {
                    cleared = true;
                    Ok(())
                })
            )
            .unwrap());
        assert!(cleared);
        assert_eq!(ex.waypoint(), None);
        assert!(ex.route().is_none());

        assert!(!ex.observe_report(fresh(Some((1.0, 2.0))), now + Duration::from_millis(20)));
        assert_eq!(ex.waypoint(), None);
        assert!(!ex.observe_report(fresh(None), now + Duration::from_millis(30)));
        assert!(ex.observe_report(fresh(Some((7.0, 8.0))), now + Duration::from_millis(40)));
        assert_eq!(ex.waypoint(), Some((7.0, 8.0)));
    }

    #[test]
    fn unsolicited_in_game_pin_is_adopted_and_moving_invalidates_route() {
        let mut ex = WaypointExchange::new(None);
        let now = Instant::now();
        assert!(ex.observe_report(fresh(Some((7.0, 8.0))), now));
        assert_eq!(ex.waypoint(), Some((7.0, 8.0)));
        assert!(!ex.observe_report(fresh(Some((7.4, 7.6))), now));
        assert!(ex.observe_route(RouteUpdate::Active(route((7.0, 8.0)))));
        assert!(!ex.observe_route(RouteUpdate::Active(route((7.0, 8.0)))));
        assert!(ex.active_route().is_some());
        assert!(ex.observe_route(RouteUpdate::Active(route((500.0, 500.0)))));
        assert!(ex.active_route().is_none(), "route > 50m from current pin is not active");

        assert!(ex.observe_report(fresh(None), now));
        assert_eq!(ex.waypoint(), None);
        assert!(ex.route().is_none());
        assert!(ex.observe_route(RouteUpdate::Active(route((9.0, 9.0)))));
        assert!(ex.observe_route(RouteUpdate::Cleared));
        assert!(ex.route().is_none());

        ex.request((1.0, 1.0), now, |_| Ok(())).unwrap();
        assert!(ex.observe_route(RouteUpdate::Active(route((1.0, 1.0)))));
        ex.request((500.0, 500.0), now + Duration::from_secs(1), |_| Ok(())).unwrap();
        assert!(ex.route().is_none());
        assert!(ex.observe_route(RouteUpdate::Active(route((500.0, 500.0)))));
        let newer = WaypointReport {
            mtime: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(102)),
            ..fresh(Some((900.0, 900.0)))
        };
        assert!(ex.observe_report(newer, now + Duration::from_secs(10)));
        assert!(ex.route().is_none());
    }

    #[test]
    fn stale_session_report_is_ignored() {
        let now = Instant::now();
        let mut ex = WaypointExchange::new(Some((1.0, 1.0)));
        ex.request((20.0, 20.0), now, |_| Ok(())).unwrap();
        ex.observe_route(RouteUpdate::Active(route((20.0, 20.0))));
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(500);
        let stale = WaypointReport {
            reported: None,
            mtime: Some(started - Duration::from_secs(1)),
            session_started_at: Some(started),
        };
        assert!(!ex.observe_report(stale, now + Duration::from_secs(1)));
        assert_eq!(ex.waypoint(), Some((20.0, 20.0)));
        assert!(ex.route().is_some());
        let missing_mtime = WaypointReport {
            reported: Some((20.0, 20.0)),
            mtime: None,
            session_started_at: Some(started),
        };
        assert!(!ex.observe_report(missing_mtime, now + Duration::from_secs(1)));
        let missing_session = WaypointReport {
            reported: Some((20.0, 20.0)),
            mtime: Some(started),
            session_started_at: None,
        };
        assert!(!ex.observe_report(missing_session, now + Duration::from_secs(1)));
    }

    #[test]
    fn in_game_report_keeps_already_received_matching_route() {
        let now = Instant::now();
        let mut ex = WaypointExchange::new(None);
        assert!(ex.observe_route(RouteUpdate::Active(route((900.0, 900.0)))));
        assert!(ex.observe_report(fresh(Some((900.0, 900.0))), now));
        assert!(ex.active_route().is_some());

        let moved = WaypointReport {
            mtime: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(102)),
            ..fresh(Some((100.0, 100.0)))
        };
        assert!(ex.observe_report(moved, now + Duration::from_secs(1)));
        assert!(ex.route().is_none());
    }
}
