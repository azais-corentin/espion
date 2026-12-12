//! Soak and ramp against the local echo responder on `[::1]`, clean and with faults.

use std::time::Duration;

use espion_bringup::{
    pattern::{HEADER_FIELDS_OFFSET, Sizes},
    ramp::{self, Stop},
    responder::{Fault, Responder},
    soak::{self, Summary},
};

fn soak(fault: Fault, duration: Duration) -> (Summary, Vec<soak::Interval>) {
    let echo = Responder::spawn(fault).unwrap();
    let cfg = soak::Config {
        addr: echo.addr(),
        duration,
        rate_mbit: 20.0,
        sizes: Sizes::new(64, 1452).unwrap(),
        drain: Duration::from_millis(200),
    };
    let mut intervals = Vec::new();
    let s = soak::run(&cfg, |iv| intervals.push(iv.clone())).unwrap();
    (s, intervals)
}

#[test]
fn clean_echo_passes() {
    let (s, intervals) = soak(Fault::None, Duration::from_millis(1100));
    assert!(s.passed(), "{:?}", s.reasons());
    assert!(s.sent > 1000, "sent {}", s.sent);
    assert_eq!((s.received, s.lost, s.corrupt), (s.sent, 0, 0));
    assert_eq!((s.duplicates, s.out_of_order), (0, 0));
    assert!(s.rtt.is_some());
    assert_eq!(intervals.len(), 1);
    let iv = &intervals[0];
    assert_eq!((iv.second, iv.lost, iv.corrupt), (1, 0, 0));
    assert!(iv.tx_datagrams > 0 && iv.rx_datagrams > 0 && iv.rtt.is_some());
    // 20 Mbit/s asked; the pacing holds it within a few percent.
    assert!((s.tx_mbit - 20.0).abs() < 2.0, "tx {} Mbit/s", s.tx_mbit);
}

#[test]
fn flipped_byte_fails_with_seq_and_offset() {
    let (s, _) = soak(
        Fault::Flip {
            every: 50,
            offset: 40,
        },
        Duration::from_millis(300),
    );
    assert!(!s.passed());
    assert!(s.sent >= 100, "sent {}", s.sent);
    assert_eq!(s.corrupt, s.sent / 50);
    assert_eq!(s.lost, 0);
    let first = s.first_corrupt.unwrap();
    // The 50th datagram is seq 49 (loopback keeps the order).
    assert_eq!((first.seq, first.offset), (Some(49), 40));
    assert!(s.reasons()[0].contains("seq 49, first differing byte 40"));
}

#[test]
fn damaged_header_is_corrupt_and_its_datagram_lost() {
    let (s, _) = soak(
        Fault::Flip {
            every: 50,
            offset: 9,
        },
        Duration::from_millis(300),
    );
    assert!(!s.passed());
    assert_eq!(s.corrupt, s.sent / 50);
    assert_eq!(s.lost, s.corrupt);
    let first = s.first_corrupt.unwrap();
    assert_eq!((first.seq, first.offset), (None, HEADER_FIELDS_OFFSET));
}

#[test]
fn dropped_datagrams_are_lost() {
    let (s, _) = soak(Fault::Drop { every: 10 }, Duration::from_millis(300));
    assert!(!s.passed());
    assert!(s.sent >= 100, "sent {}", s.sent);
    assert_eq!(s.lost, s.sent / 10);
    assert_eq!((s.corrupt, s.duplicates), (0, 0));
    assert!(s.reasons().iter().any(|r| r.contains("lost")));
}

#[test]
fn nothing_listening_is_reported() {
    // A port that was just free: nothing answers, the kernel says "port unreachable".
    let addr = Responder::spawn(Fault::None).unwrap().addr();
    let cfg = soak::Config {
        addr,
        duration: Duration::from_millis(200),
        rate_mbit: 1.0,
        sizes: Sizes::new(64, 64).unwrap(),
        drain: Duration::from_millis(100),
    };
    let s = soak::run(&cfg, |_| {}).unwrap();
    assert!(!s.passed());
    assert_eq!(s.received, 0);
    assert!(s.refused > 0);
    assert!(
        s.reasons()[0].contains("port unreachable"),
        "{:?}",
        s.reasons()
    );
}

#[test]
fn over_thirty_seconds_is_refused() {
    let echo = Responder::spawn(Fault::None).unwrap();
    let cfg = soak::Config {
        addr: echo.addr(),
        duration: Duration::from_secs(31),
        rate_mbit: 1.0,
        sizes: Sizes::default(),
        drain: soak::DRAIN,
    };
    assert!(soak::run(&cfg, |_| {}).is_err());
}

fn ramp_cfg(echo: &Responder) -> ramp::Config {
    ramp::Config {
        addr: echo.addr(),
        start_mbit: 5.0,
        step_mbit: 5.0,
        max_mbit: 15.0,
        step: Duration::from_millis(200),
        sizes: Sizes::default(),
        drain: Duration::from_millis(100),
    }
}

#[test]
fn ramp_climbs_to_the_maximum_when_clean() {
    let echo = Responder::spawn(Fault::None).unwrap();
    let mut seen = Vec::new();
    let r = ramp::run(&ramp_cfg(&echo), |s| seen.push(s.rate_mbit)).unwrap();
    assert_eq!(seen, [5.0, 10.0, 15.0]);
    assert_eq!(r.stop, Stop::Max);
    assert_eq!(r.highest_clean(), Some(15.0));
}

#[test]
fn ramp_stops_at_the_first_loss() {
    let echo = Responder::spawn(Fault::Drop { every: 20 }).unwrap();
    let r = ramp::run(&ramp_cfg(&echo), |_| {}).unwrap();
    assert_eq!(r.steps.len(), 1);
    assert_eq!(r.stop, Stop::Failed);
    assert_eq!(r.highest_clean(), None);
}
