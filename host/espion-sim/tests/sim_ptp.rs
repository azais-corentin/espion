//! A grandmaster failover: the others hold over and drift within their rate errors, elect
//! the next board, and lock to it through an unlocked period; the old grandmaster comes back
//! as a slave; the states say so.

use espion_proto::cam::{Message, PtpPort, Reply};
use espion_sim::sim::{
    Config,
    config::{FailoverConfig, MarkersConfig, PtpConfig, SceneConfig},
    ptp::PtpEvent,
    run,
    truth::Delivery,
};

#[test]
fn a_failover_unlocks_the_boards_for_a_while_and_their_exposures_drift_within_bounds() {
    let ptp = PtpConfig {
        failovers: vec![FailoverConfig {
            at_s: 5.0,
            outage_s: 5.0,
        }],
        ..PtpConfig::default()
    };
    let cfg = Config {
        duration_s: 20.0,
        scene: SceneConfig {
            markers: MarkersConfig {
                count: 3,
                ..MarkersConfig::default()
            },
            ..SceneConfig::default()
        },
        ptp: ptp.clone(),
        ..Config::default()
    };
    let r = run(cfg).unwrap();
    let truth = &r.truth;
    assert_eq!(
        truth.ptp,
        vec![
            PtpEvent::Failover {
                at_s: 5.0,
                board: 0
            },
            PtpEvent::Elected {
                at_s: 8.0,
                board: 1
            }
        ]
    );
    let n = truth.rig.len();
    let mut unlocked = vec![0u32; n];
    let mut link_down = vec![0u32; n];
    let mut at_failover = vec![0.0; n];
    let mut worst_drift: f64 = 0.0;
    let mut worst_locked_spread: f64 = 0.0;
    for f in &truth.frames {
        let t = f.capture_ns as f64 * 1e-9;
        let gm_error = f.boards[1].clock_error_ns;
        for (b, tb) in f.boards.iter().enumerate() {
            // The true exposure is the nominal one less the clock's error.
            assert!((f.capture_ns as f64 - tb.clock_error_ns - tb.exposure_ns).abs() < 1e-3);
            unlocked[b] += u32::from(!tb.locked);
            link_down[b] += u32::from(tb.delivery == Delivery::LinkDown);
            if t < 5.0 {
                assert!(tb.locked);
                assert!(tb.clock_error_ns.abs() < 100.0, "{}", tb.clock_error_ns);
                at_failover[b] = tb.clock_error_ns;
            } else if t < 8.0 && b != 0 {
                // Holding over: still locked, drifting at its rate error.
                assert!(tb.locked);
                let drift = (tb.clock_error_ns - at_failover[b]).abs();
                let bound =
                    5.0 * ptp.holdover_ppb * (t - 5.0) + 6.0 * (ptp.jitter_ns + ptp.wander_ns);
                assert!(drift <= bound, "board {b} drifted {drift} ns at {t} s");
                worst_drift = worst_drift.max(drift);
            } else if t > 13.1 {
                assert!(tb.locked, "board {b} at {t}");
                worst_locked_spread = worst_locked_spread.max((tb.clock_error_ns - gm_error).abs());
            }
        }
    }
    let frames = |s: f64| (s * 120.0).round() as u32;
    // The new grandmaster never unlocks; the others relock for 2 s after the election; the
    // old one is down 5 s, then listens 1 s and relocks 2 s.
    assert_eq!(unlocked[1], 0);
    for (b, &u) in unlocked.iter().enumerate().skip(2) {
        assert!(u.abs_diff(frames(ptp.relock_s)) <= 1, "board {b}: {u}");
    }
    assert!(
        unlocked[0].abs_diff(frames(5.0 + 1.0 + 2.0)) <= 2,
        "{}",
        unlocked[0]
    );
    assert!(link_down[0].abs_diff(frames(5.0)) <= 1);
    assert!(worst_locked_spread < 6.0 * (ptp.jitter_ns + ptp.wander_ns));
    eprintln!(
        "unlocked frames per board {unlocked:?}; worst holdover drift {worst_drift:.0} ns over 3 s; \
         after relock every board within {worst_locked_spread:.0} ns of the new grandmaster"
    );

    // The states follow: the new grandmaster is master, the others name it.
    let gm_id = {
        let m = truth.rig[1].mac.0;
        [m[0], m[1], m[2], 0xff, 0xfe, m[3], m[4], m[5]]
    };
    let mut checked = 0;
    for e in &r.events {
        let t = truth.host.true_ns(e.arrival_ns) * 1e-9;
        if !(9.0..10.0).contains(&t) && t < 14.0 {
            continue;
        }
        if let Message::Response(resp) = Message::decode(&e.bytes).unwrap()
            && let Reply::State(s) = resp.reply
        {
            let p = s.ptp.unwrap();
            if s.mac == truth.rig[1].mac.0 {
                assert_eq!(p.port, PtpPort::Master);
            } else if t >= 14.0 || s.mac != truth.rig[0].mac.0 {
                assert_eq!(p.grandmaster, gm_id);
                let want = if t < 10.0 {
                    PtpPort::Uncalibrated
                } else {
                    PtpPort::Slave
                };
                assert_eq!(p.port, want, "at {t}");
                assert!(p.offset_ns.is_some());
            }
            checked += 1;
        }
    }
    assert!(checked > 30, "{checked}");
}
