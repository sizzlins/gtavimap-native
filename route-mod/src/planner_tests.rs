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
            points: Some(vec![(0.0, 0.0), (end.x, end.y)].into()),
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

    #[test]
    fn trial_offsets_cover_both_rings_opposite_first() {
        let (x0, y0) = trial_offset(0);
        let (x1, y1) = trial_offset(1);
        assert!((x0 - 14.0).abs() < 1e-3 && y0.abs() < 1e-3);
        assert!((x1 + 14.0).abs() < 1e-3 && y1.abs() < 1e-3);
        let (x8, y8) = trial_offset(8);
        assert!((x8 - 28.0).abs() < 1e-3 && y8.abs() < 1e-3);
        assert!(trial_offset(2).0.abs() < 1e-3 && (trial_offset(2).1 - 14.0).abs() < 1e-3);
        assert!(trial_offset(3).0.abs() < 1e-3 && (trial_offset(3).1 + 14.0).abs() < 1e-3);
    }

    #[test]
    fn gain_threshold_matches_distance_and_share() {
        assert!(!is_meaningful_gain(500.0, 40.0)); // 40 m < 60 m
        assert!(!is_meaningful_gain(1000.0, 70.0)); // 70 m < 10%
        assert!(is_meaningful_gain(1000.0, 110.0)); // 110 m >= 60 m and >= 10%
        assert!(is_meaningful_gain(600.0, 60.0)); // exactly both floors
    }

    #[test]
    fn effective_baseline_compensates_for_driving_during_trials() {
        assert_eq!(effective_trial_baseline(false, 4000.0, 4200.0, 4200.0), 4000.0);
        assert_eq!(effective_trial_baseline(false, 4000.0, 4200.0, 3900.0), 3700.0);
        assert_eq!(effective_trial_baseline(true, 4000.0, 4000.0, 3550.0), 3550.0);
        assert_eq!(effective_trial_baseline(false, 4000.0, 4200.0, 5000.0), 4000.0);
    }

    #[test]
    fn fastest_off_trials_compensate_for_driving_and_reject_weak_gain() {
        let mut p = Planner::new();
        let helper = setup_fastest_off_baseline(&mut p);
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(900.0, pt(900.0, 0.0)),
            trial: route_ready(820.0, pt(820.0, 0.0)),
            trial_busy: true,
            helper_present: true,
            ..base_obs(1400)
        });
        assert!(has_ask(&a, Slot::Trial, BlipRef::Helper(helper), true));
        assert!(!a.iter().any(|x| matches!(x, Action::ExportRoute { .. })));
        let mut last = Vec::new();
        for i in 1..K_TRIALS {
            last = p.step(Observation {
                job_pin: Some(pt(0.0, 0.0)),
                slot0: route_ready(900.0, pt(900.0, 0.0)),
                trial: route_ready(1000.0, pt(1000.0, 0.0)),
                trial_busy: true,
                helper_present: true,
                ..base_obs(1500 + i as u64 * 100)
            });
        }
        assert!(logs(&last)[0].starts_with("kept fastest baseline 900 m (best gain 80 m"));
        assert!(!last.iter().any(|x| matches!(x, Action::ExportRoute { .. })));
    }

    #[test]
    fn endpoint_beyond_slack_is_rejected() {
        let mut p = Planner::new();
        setup_fastest_on(&mut p, 1000.0);
        let mut last = Vec::new();
        for i in 0..K_TRIALS {
            last = p.step(Observation {
                job_pin: Some(pt(0.0, 0.0)),
                slot0: route_ready(1000.0, pt(1000.0, 0.0)),
                trial: route_ready(100.0, pt(1030.5, 0.0)),
                trial_busy: true,
                helper_present: true,
                ..base_obs(1300 + i as u64 * 100)
            });
        }
        assert!(logs(&last)[0].starts_with("kept fastest baseline 1000 m (best gain 0 m"));
        assert!(!last.iter().any(|x| matches!(x, Action::ExportRoute { .. })));
    }

    #[test]
    fn route_needs_gate_idle_and_trial_route_reads() {
        let mut p = Planner::new();
        assert_eq!(p.route_needs(1000), RouteNeeds::default());
        let helper = setup_fastest_on(&mut p, 1000.0);
        let needs = p.route_needs(1300);
        assert!(needs.slot0 && !needs.slot0_points && needs.trial && needs.trial_points);
        let a = p.step(Observation {
            job_pin: Some(pt(0.0, 0.0)),
            slot0: route_ready(1000.0, pt(1000.0, 0.0)),
            trial: route_ready(700.0, pt(700.0, 0.0)),
            trial_busy: true,
            helper_present: true,
            ..base_obs(1300)
        });
        assert!(has_ask(&a, Slot::Waypoint, BlipRef::Helper(helper), true));
        assert_eq!(p.route_needs(1400), RouteNeeds::default());
        assert!(p.route_needs(1650).slot0);
        assert!(p.route_needs(1650).slot0_points);
    }
