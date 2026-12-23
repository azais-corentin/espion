//! Updates and logs against simulated boards on `[::1]`: the firmware's own update logic behind
//! the management service, with lossy links and failing images.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use espion_bringup::{
    boards::{Board, Pick, Place, search},
    client::{Client, Fault, PATIENCE},
    fake::{Behaviour, Config, FIRST, Fake, Interrupt, image},
    follow::{Event, follow},
    update::{Image, Outcome, Timing, restart, update, update_all},
};
use espion_ota::crash::Report;
use espion_proto::mgmt::{ImageState, Op, Refusal, Reply};

const FAST: Timing = Timing {
    back: Duration::from_secs(6),
    poll: Duration::from_millis(20),
    booting: Duration::from_secs(2),
};

fn hello(f: &Fake) -> Board {
    Client::open(f.addr()).unwrap().hello(PATIENCE).unwrap()
}

fn new(build: u8) -> Image {
    Image::new(image(build, 20_000)).unwrap()
}

fn quiet(_: &str) {}

/// The build it runs, for good.
fn runs(f: &Fake) -> u8 {
    let b = hello(f);
    assert_eq!(b.state, ImageState::Confirmed);
    b.build[0]
}

#[test]
fn update_is_confirmed_and_the_next_one_goes_back_to_the_first_slot() {
    let f = Fake::spawn(Config::new(1)).unwrap();
    for (build, slot) in [(2, 1), (3, 0), (4, 1)] {
        let out = update(&hello(&f), &new(build), &FAST, &quiet);
        let Outcome::Good { failed } = out else {
            panic!("{out:?}");
        };
        assert_eq!(failed, ["camera"]);
        assert_eq!((runs(&f), hello(&f).slot), (build, slot));
    }
}

#[test]
fn lost_and_repeated_datagrams_do_not_matter() {
    for (lose, repeat) in [(3, 0), (0, 2), (4, 3), (7, 5)] {
        let mut config = Config::new(1);
        (config.lose, config.repeat) = (lose, repeat);
        let f = Fake::spawn(config).unwrap();
        let out = update(&hello(&f), &new(2), &FAST, &quiet);
        assert!(out.is_good(), "lose {lose}, repeat {repeat}: {out:?}");
        assert_eq!(runs(&f), 2);
    }
}

#[test]
fn bad_images_roll_back_with_their_report() {
    for (what, message) in [
        (Behaviour::Panics, "panicked at src/fake.rs:1:1"),
        (Behaviour::Mute, "not confirmed"),
    ] {
        let mut config = Config::new(1);
        config.builds = vec![(9, what)];
        let f = Fake::spawn(config).unwrap();
        let out = update(&hello(&f), &new(9), &FAST, &quiet);
        let Outcome::RolledBack {
            crash: Some(crash), ..
        } = &out
        else {
            panic!("{what:?}: {out:?}");
        };
        let r = Report::decode(crash).unwrap();
        assert_eq!((r.build[0], r.message), (9, message.as_bytes()));
        assert_eq!(runs(&f), FIRST);
        assert!(update(&hello(&f), &new(3), &FAST, &quiet).is_good());
    }
}

#[test]
fn image_that_could_not_be_replaced_is_given_up() {
    for what in [Behaviour::WrongLayout, Behaviour::WrongTable] {
        let mut config = Config::new(1);
        config.builds = vec![(9, what)];
        let f = Fake::spawn(config).unwrap();
        let out = update(&hello(&f), &new(9), &FAST, &quiet);
        assert!(
            matches!(out, Outcome::RolledBack { why: Some(_), .. }),
            "{what:?}: {out:?}"
        );
        assert_eq!(runs(&f), FIRST);
    }
}

#[test]
fn update_starts_again_after_the_board_restarted_in_it() {
    for when in [Interrupt::Data(0), Interrupt::Data(8192), Interrupt::Finish] {
        let mut config = Config::new(1);
        config.interrupt = Some((when, 2));
        let f = Fake::spawn(config).unwrap();
        let out = update(&hello(&f), &new(2), &FAST, &quiet);
        assert!(out.is_good(), "{when:?}: {out:?}");
        assert_eq!(runs(&f), 2);

        let mut config = Config::new(1);
        config.interrupt = Some((when, u32::MAX));
        let f = Fake::spawn(config).unwrap();
        let out = update(&hello(&f), &new(2), &FAST, &quiet);
        assert!(matches!(out, Outcome::Interrupted), "{when:?}: {out:?}");
        assert_eq!(runs(&f), FIRST);
    }
}

#[test]
fn crash_report_of_an_earlier_image_is_not_shown_for_this_one() {
    let mut config = Config::new(1);
    config.builds = vec![(9, Behaviour::Panics)];
    let f = Fake::spawn(config).unwrap();
    assert!(!update(&hello(&f), &new(9), &FAST, &quiet).is_good());
    assert!(hello(&f).crash);
    // Damaged before it was sent: the bootloader skips it, and it leaves no report.
    let mut damaged = image(2, 20_000);
    damaged[10_000] ^= 1;
    let out = update(&hello(&f), &Image::new(damaged).unwrap(), &FAST, &quiet);
    assert!(
        matches!(out, Outcome::RolledBack { crash: None, .. }),
        "{out:?}"
    );
}

#[test]
fn build_that_was_not_sent_is_not_confirmed() {
    let mut config = Config::new(1);
    config.builds = vec![(2, Behaviour::OtherBuild)];
    let f = Fake::spawn(config).unwrap();
    let out = update(&hello(&f), &new(2), &FAST, &quiet);
    assert!(
        matches!(out, Outcome::OtherBuild(b) if b == [0xEE; 32]),
        "{out:?}"
    );
    assert_ne!(hello(&f).state, ImageState::Confirmed);
}

#[test]
fn second_update_from_the_same_computer_waits() {
    let f = Fake::spawn(Config::new(1)).unwrap();
    let old = hello(&f);
    let (a, b) = (new(2), new(3));
    let begin = |i: &Image| Op::Begin {
        size: i.bytes.len() as u32,
        sha256: i.sha256,
    };
    let mut first = Client::open(f.addr()).unwrap();
    let mut second = Client::open(f.addr()).unwrap();
    first.ask(begin(&a), PATIENCE, |_| Some(())).unwrap();
    let r = second.ask(begin(&b), PATIENCE, |_| Some(()));
    assert!(matches!(r, Err(Fault::Refused(Refusal::Busy))), "{r:?}");
    let r = second.order(Op::Finish { boot: old.boot }, PATIENCE);
    assert!(matches!(r, Err(Fault::Refused(Refusal::Order))), "{r:?}");
    // The first one stops: the second goes on once the board has dropped it.
    assert!(update(&old, &b, &FAST, &quiet).is_good());
    assert_eq!(runs(&f), 3);
}

#[test]
fn changed_or_foreign_image_is_refused() {
    let f = Fake::spawn(Config::new(1)).unwrap();
    let mut changed = new(2);
    changed.bytes[10_000] ^= 1;
    let out = update(&hello(&f), &changed, &FAST, &quiet);
    assert!(matches!(out, Outcome::Refused(Refusal::Hash)), "{out:?}");

    let foreign = espion_ota::sim::image("poc-p4-eth", 2, 9000);
    let out = update(&hello(&f), &Image::new(foreign).unwrap(), &FAST, &quiet);
    assert!(matches!(out, Outcome::Refused(Refusal::Image)), "{out:?}");
    assert_eq!(runs(&f), FIRST);
}

#[test]
fn image_that_arrived_damaged_can_be_sent_again_at_once() {
    let f = Fake::spawn(Config::new(1)).unwrap();
    let old = hello(&f);
    let image = new(2);
    let mut damaged = image.bytes.clone();
    damaged[10_000] ^= 1;
    let mut c = Client::open(f.addr()).unwrap();
    for (bytes, good) in [(&damaged, false), (&image.bytes, true)] {
        let begin = Op::Begin {
            size: bytes.len() as u32,
            sha256: image.sha256,
        };
        let next = c.ask(begin, PATIENCE, |r| match r {
            Reply::Progress { next } => Some(next),
            _ => None,
        });
        assert_eq!(next.unwrap(), 0);
        for (i, sector) in bytes.chunks(4096).enumerate() {
            c.sector(i as u32 * 4096, sector, PATIENCE).unwrap();
        }
        let r = c.order(Op::Finish { boot: old.boot }, PATIENCE);
        assert_eq!(r.is_ok(), good, "{r:?}");
    }
}

#[test]
fn restart_of_an_unconfirmed_image_is_told_as_a_rollback() {
    let mut config = Config::new(1);
    // The host leaves it unconfirmed.
    config.builds = vec![(2, Behaviour::OtherBuild)];
    let f = Fake::spawn(config).unwrap();
    update(&hello(&f), &new(2), &FAST, &quiet);
    let out = restart(&hello(&f), false, &FAST, &quiet);
    assert!(
        matches!(out, Outcome::RolledBack { why: Some(_), .. }),
        "{out:?}"
    );
    assert_eq!(runs(&f), FIRST);
}

#[test]
fn refused_log_is_told_once() {
    let mut config = Config::new(1);
    config.log_busy = true;
    let f = Fake::spawn(config).unwrap();
    let stop = AtomicBool::new(false);
    let seen = Mutex::new(Vec::new());
    thread::scope(|s| {
        s.spawn(|| {
            follow(f.addr(), &stop, |e| {
                seen.lock().unwrap().push(format!("{e:?}"))
            })
            .unwrap();
        });
        thread::sleep(Duration::from_millis(2500));
        stop.store(true, Ordering::Relaxed);
    });
    assert_eq!(*seen.lock().unwrap(), ["Refused(Busy)"]);
}

#[test]
fn ambiguous_ending_is_refused() {
    let fakes = [0x64, 0x74].map(|mac| Fake::spawn(Config::new(mac)).unwrap());
    let at = Place::At(fakes.iter().map(Fake::addr).collect());
    let pick = Pick::new(&["4".into()], None).unwrap();
    let found = search(&at, &pick, &[]).unwrap();
    assert!(pick.choose(&found, &[]).is_err());
}

#[test]
fn unconfirmed_image_takes_no_update_and_goes_back_when_nobody_confirms() {
    let f = Fake::spawn(Config::new(1)).unwrap();
    let old = hello(&f);
    let image = new(2);
    let mut c = Client::open(f.addr()).unwrap();
    let begin = Op::Begin {
        size: image.bytes.len() as u32,
        sha256: image.sha256,
    };
    c.ask(begin, PATIENCE, |_| Some(())).unwrap();
    let mut at = 0;
    while at < image.bytes.len() {
        let end = image.bytes.len().min(at + 4096);
        at = c
            .sector(at as u32, &image.bytes[at..end], PATIENCE)
            .unwrap() as usize;
    }
    c.order(Op::Finish { boot: old.boot }, PATIENCE).unwrap();
    // This host stops here, as if it was killed. Another one tries its own image.
    let start = Instant::now();
    while hello(&f).boot == old.boot {
        assert!(start.elapsed() < FAST.back);
    }
    let b = hello(&f);
    assert_eq!(b.build[0], 2);
    let out = update(&b, &new(3), &FAST, &quiet);
    assert!(
        matches!(out, Outcome::Refused(Refusal::Unconfirmed)),
        "{out:?}"
    );
    while hello(&f).build[0] == 2 {
        assert!(start.elapsed() < FAST.back);
        thread::sleep(FAST.poll);
    }
    assert_eq!(runs(&f), FIRST);
}

#[test]
fn restart_into_the_previous_image_and_back() {
    let f = Fake::spawn(Config::new(1)).unwrap();
    let out = restart(&hello(&f), true, &FAST, &quiet);
    assert!(
        matches!(out, Outcome::Refused(Refusal::NoPrevious)),
        "{out:?}"
    );
    assert!(update(&hello(&f), &new(2), &FAST, &quiet).is_good());
    assert!(restart(&hello(&f), true, &FAST, &quiet).is_good());
    assert_eq!(runs(&f), FIRST);
    assert!(restart(&hello(&f), true, &FAST, &quiet).is_good());
    assert_eq!(runs(&f), 2);
    assert!(restart(&hello(&f), false, &FAST, &quiet).is_good());
    assert_eq!(runs(&f), 2);
}

#[test]
fn late_repeat_of_a_restart_order_does_nothing() {
    let f = Fake::spawn(Config::new(1)).unwrap();
    let old = hello(&f);
    assert!(restart(&old, false, &FAST, &quiet).is_good());
    let boot = hello(&f).boot;
    let again = Op::Reboot {
        boot: old.boot,
        previous: false,
    };
    let r = Client::open(f.addr()).unwrap().order(again, PATIENCE);
    assert!(matches!(r, Err(Fault::Refused(Refusal::Stale))), "{r:?}");
    assert_eq!(hello(&f).boot, boot);
}

#[test]
fn boards_are_updated_together_each_on_its_own() {
    for bad in 0..3 {
        let fakes: Vec<Fake> = (0..3)
            .map(|i| {
                let mut config = Config::new(0x60 + i);
                if i == bad {
                    config.builds = vec![(2, Behaviour::Panics)];
                }
                config.lose = 9;
                Fake::spawn(config).unwrap()
            })
            .collect();
        // One more address where nobody answers, of a board seen before.
        let mut at: Vec<_> = fakes.iter().map(Fake::addr).collect();
        at.push("[::1]:9".parse().unwrap());
        let gone = [2, 0, 0, 0, 0, 0x99];
        let mut known: Vec<_> = (0..3).map(|i| [2, 0, 0, 0, 0, 0x60 + i]).collect();
        known.push(gone);
        let found = search(&Place::At(at), &Pick::All, &known).unwrap();
        let chosen = Pick::All.choose(&found, &known).unwrap();
        assert_eq!(chosen.missing, ["00:99"]);
        assert_eq!(chosen.boards.len(), 3);

        let out = update_all(&chosen.boards, &new(2), &FAST, &|_, _| {});
        for (i, (f, o)) in fakes.iter().zip(&out).enumerate() {
            let good = i != usize::from(bad);
            assert_eq!(o.is_good(), good, "board {i}, bad {bad}: {o:?}");
            assert_eq!(runs(f), if good { 2 } else { FIRST });
        }
    }
}

#[test]
fn log_is_whole_over_a_lossy_link_and_across_a_restart() {
    let mut config = Config::new(1);
    (config.lose, config.repeat) = (6, 3);
    let f = Fake::spawn(config).unwrap();
    // Its boot starts the log anew.
    hello(&f);
    for i in 0..20 {
        f.log(&format!("line {i}"));
    }
    let seen = Mutex::new(Vec::new());
    let stop = AtomicBool::new(false);
    let wait = |n: usize| {
        let start = Instant::now();
        while seen.lock().unwrap().len() < n && start.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(10));
        }
    };
    thread::scope(|s| {
        s.spawn(|| {
            follow(f.addr(), &stop, |e| {
                let text = match e {
                    Event::Boot(_) => "boot".to_owned(),
                    Event::Line(r) => r.text.to_owned(),
                    Event::Lost(n) => format!("lost {n}"),
                    Event::Silent | Event::Back | Event::Refused(_) => return,
                };
                seen.lock().unwrap().push(text);
            })
            .unwrap();
        });
        wait(22);
        let out = restart(&hello(&f), false, &FAST, &quiet);
        f.log("after");
        wait(25);
        // Before any check: a failed one would leave the thread running.
        stop.store(true, Ordering::Relaxed);
        assert!(out.is_good(), "{out:?}");
    });
    let mut want = vec!["boot".to_owned(), "build 1 starts".to_owned()];
    want.extend((0..20).map(|i| format!("line {i}")));
    want.extend(["boot", "build 1 starts", "after"].map(str::to_owned));
    assert_eq!(*seen.lock().unwrap(), want);
}
