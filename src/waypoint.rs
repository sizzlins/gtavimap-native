use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use crate::live::{LiveRoute, LiveTracker};

const WAYPOINT_REPORT_GRACE: Duration = Duration::from_secs(3);

pub(super) fn waypoint_report_matches(a: Option<(f64, f64)>, b: Option<(f64, f64)>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => (a.0 - b.0).abs() <= 1.0 && (a.1 - b.1).abs() <= 1.0,
        _ => false,
    }
}

pub trait WaypointSink {
    fn write(&self, pin: Option<(f64, f64)>) -> Result<(), String>;
    fn via(&self) -> &'static str;
}

pub struct PluginWriter<'a> {
    pub live: &'a LiveTracker,
}

impl WaypointSink for PluginWriter<'_> {
    fn write(&self, pin: Option<(f64, f64)>) -> Result<(), String> {
        match pin {
            Some((x, y)) => self.live.write_waypoint_cmd(x, y, false),
            None => self.live.write_waypoint_cmd(0.0, 0.0, true),
        }
        .map_err(|e| e.to_string())
    }

    fn via(&self) -> &'static str {
        "plugin"
    }
}

pub struct ScriptWriter<'a> {
    pub path: &'a Path,
}

impl WaypointSink for ScriptWriter<'_> {
    fn write(&self, pin: Option<(f64, f64)>) -> Result<(), String> {
        match pin {
            Some((x, y)) => write_waypoint_request(self.path, x, y, false),
            None => write_waypoint_request(self.path, 0.0, 0.0, true),
        }
        .map_err(|e| e.to_string())
    }

    fn via(&self) -> &'static str {
        "VISE mod"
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

    pub fn route(&self) -> Option<&LiveRoute> {
        self.route.as_ref()
    }

    pub fn request(
        &mut self,
        pin: (f64, f64),
        now: Instant,
        writer: &dyn WaypointSink,
    ) -> Result<&'static str, String> {
        self.pending = None;
        writer.write(Some(pin))?;
        self.report_floor = self.last_report_mtime;
        if !waypoint_report_matches(self.waypoint, Some(pin)) {
            self.route = None;
        }
        self.waypoint = Some(pin);
        self.pending = Some(PendingRequest {
            expected: Some(pin),
            deadline: now + WAYPOINT_REPORT_GRACE,
        });
        Ok(writer.via())
    }

    pub fn clear(
        &mut self,
        now: Instant,
        writer: Option<&dyn WaypointSink>,
    ) -> Result<Option<&'static str>, String> {
        self.waypoint = None;
        self.route = None;
        self.pending = None;
        self.report_floor = self.last_report_mtime;
        let Some(writer) = writer else {
            return Ok(None);
        };
        writer.write(None)?;
        self.pending = Some(PendingRequest {
            expected: None,
            deadline: now + WAYPOINT_REPORT_GRACE,
        });
        Ok(Some(writer.via()))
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
            self.route = None;
            return true;
        }
        false
    }

    /// `None` = no valid route file read this tick; `Some(None)` = route cleared;
    /// `Some(Some(route))` = active route.
    pub fn observe_route(&mut self, observed: Option<Option<LiveRoute>>) -> bool {
        match observed {
            None => false,
            Some(None) => self.route.take().is_some(),
            Some(Some(route)) => {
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
    use std::cell::RefCell;

    struct MemoryWriter {
        writes: RefCell<Vec<Option<(f64, f64)>>>,
    }

    impl MemoryWriter {
        fn new() -> Self {
            Self {
                writes: RefCell::new(Vec::new()),
            }
        }

        fn writes(&self) -> Vec<Option<(f64, f64)>> {
            self.writes.borrow().clone()
        }
    }

    impl WaypointSink for MemoryWriter {
        fn write(&self, pin: Option<(f64, f64)>) -> Result<(), String> {
            self.writes.borrow_mut().push(pin);
            Ok(())
        }

        fn via(&self) -> &'static str {
            "memory"
        }
    }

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
        let writer = MemoryWriter::new();
        let now = Instant::now();
        let mut ex = WaypointExchange::new(None);
        assert_eq!(ex.request((20.0, 20.0), now, &writer).unwrap(), "memory");
        assert_eq!(writer.writes(), vec![Some((20.0, 20.0))]);
        assert_eq!(ex.waypoint(), Some((20.0, 20.0)));

        assert!(!ex.observe_report(fresh(Some((10.0, 10.0))), now + Duration::from_millis(50)));
        assert_eq!(ex.waypoint(), Some((20.0, 20.0)));

        // Rounded match resolves the pending request without changing the pin.
        assert!(!ex.observe_report(fresh(Some((20.4, 19.8))), now + Duration::from_millis(100)));
        assert_eq!(ex.waypoint(), Some((20.0, 20.0)));

        // Pending is gone, so a different report before the deadline is adopted.
        assert!(ex.observe_report(fresh(Some((11.5, 19.8))), now + Duration::from_millis(150)));
        assert_eq!(ex.waypoint(), Some((11.5, 19.8)));
    }

    #[test]
    fn unchanged_pre_request_report_is_suppressed_until_rewritten() {
        let writer = MemoryWriter::new();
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

        ex.request((20.0, 20.0), now, &writer).unwrap();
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
        let writer = MemoryWriter::new();
        let now = Instant::now();
        let mut ex = WaypointExchange::new(None);
        ex.request((30.0, 30.0), now, &writer).unwrap();
        let deadline = now + Duration::from_secs(3);
        assert!(!ex.observe_report(fresh(Some((40.0, 40.0))), deadline - Duration::from_millis(1)));
        assert_eq!(ex.waypoint(), Some((30.0, 30.0)));
        assert!(ex.observe_report(fresh(Some((40.0, 40.0))), deadline));
        assert_eq!(ex.waypoint(), Some((40.0, 40.0)));
    }

    #[test]
    fn clear_clears_route_and_waits_for_cleared_report() {
        let writer = MemoryWriter::new();
        let now = Instant::now();
        let mut ex = WaypointExchange::new(None);
        ex.request((1.0, 2.0), now, &writer).unwrap();
        assert!(ex.observe_route(Some(Some(route((1.0, 2.0))))));
        assert!(ex.route().is_some());

        assert_eq!(ex.clear(now + Duration::from_millis(10), Some(&writer)).unwrap(), Some("memory"));
        assert_eq!(ex.waypoint(), None);
        assert!(ex.route().is_none());
        assert_eq!(writer.writes(), vec![Some((1.0, 2.0)), None]);

        // Stale active report inside grace is ignored; a cleared report resolves it.
        assert!(!ex.observe_report(fresh(Some((1.0, 2.0))), now + Duration::from_millis(20)));
        assert_eq!(ex.waypoint(), None);
        assert!(!ex.observe_report(fresh(None), now + Duration::from_millis(30)));
        // A later active report before the deadline is unsolicited and adopted.
        assert!(ex.observe_report(fresh(Some((7.0, 8.0))), now + Duration::from_millis(40)));
        assert_eq!(ex.waypoint(), Some((7.0, 8.0)));
    }

    #[test]
    fn unsolicited_in_game_pin_is_adopted_and_none_invalidates_route() {
        let mut ex = WaypointExchange::new(None);
        let now = Instant::now();
        assert!(ex.observe_report(fresh(Some((7.0, 8.0))), now));
        assert_eq!(ex.waypoint(), Some((7.0, 8.0)));
        assert!(!ex.observe_report(fresh(Some((7.4, 7.6))), now));
        assert!(ex.observe_route(Some(Some(route((7.0, 8.0))))));
        assert!(!ex.observe_route(Some(Some(route((7.0, 8.0))))));
        assert!(ex.observe_report(fresh(None), now));
        assert_eq!(ex.waypoint(), None);
        assert!(ex.route().is_none());
        assert!(ex.observe_route(Some(Some(route((9.0, 9.0))))));
        assert!(ex.observe_route(Some(None)));
        assert!(ex.route().is_none());
        assert!(!ex.observe_route(None));

        // Moving the waypoint clears any route drawn for the previous pin.
        let writer = MemoryWriter::new();
        ex.request((1.0, 1.0), now, &writer).unwrap();
        assert!(ex.observe_route(Some(Some(route((1.0, 1.0))))));
        ex.request((500.0, 500.0), now + Duration::from_secs(1), &writer).unwrap();
        assert!(ex.route().is_none());
        assert!(ex.observe_route(Some(Some(route((500.0, 500.0))))));
        let newer = WaypointReport {
            mtime: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(102)),
            ..fresh(Some((900.0, 900.0)))
        };
        assert!(ex.observe_report(newer, now + Duration::from_secs(10)));
        assert!(ex.route().is_none());
    }

    #[test]
    fn stale_session_report_is_ignored() {
        let writer = MemoryWriter::new();
        let now = Instant::now();
        let mut ex = WaypointExchange::new(Some((1.0, 1.0)));
        ex.request((20.0, 20.0), now, &writer).unwrap();
        ex.observe_route(Some(Some(route((20.0, 20.0)))));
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
}
