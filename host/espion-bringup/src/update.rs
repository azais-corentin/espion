//! Updating boards over Ethernet: the image goes into the slot that is not running, the board
//! restarts into it, and it stays only if this computer reaches it there and confirms it.
//! Otherwise the board goes back to its previous image by itself.

use std::{
    fs,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use espion_ota::{crash::Report, image};
use espion_proto::mgmt::{ImageState, Op, OtherSlot, Refusal, Reply, SECTOR, Verdict};
use sha2::{Digest, Sha256};

use crate::{
    boards::{Board, Store, short},
    client::{Client, Fault, PATIENCE},
};

/// How long a board without an answer may hold up a transfer or its end.
const TRANSFER_PATIENCE: Duration = Duration::from_secs(10);
/// How often an update that was interrupted (the board restarted) is started.
const ATTEMPTS: usize = 3;

/// A firmware image.
pub struct Image {
    pub bytes: Vec<u8>,
    pub sha256: [u8; 32],
    pub build: [u8; 32],
}

impl Image {
    /// From the bytes of an image file.
    pub fn new(bytes: Vec<u8>) -> Result<Self> {
        let d = image::describe(&bytes).context("not an application image for the ESP32-P4")?;
        Ok(Self {
            sha256: Sha256::digest(&bytes).into(),
            build: d.build,
            bytes,
        })
    }

    /// From an ELF file (converted with `espflash`, and kept in `store` to decode its crashes) or
    /// an image file.
    pub fn load(path: &Path, store: &Store) -> Result<Self> {
        let file = fs::read(path).with_context(|| path.display().to_string())?;
        if !file.starts_with(b"\x7FELF") {
            return Self::new(file).with_context(|| path.display().to_string());
        }
        let out = std::env::temp_dir().join(format!("espion-image-{}.bin", std::process::id()));
        let run = Command::new("espflash")
            .args(["save-image", "--chip", "esp32p4", "--min-chip-rev", "3.0"])
            .args(["-s", "16mb", "-S"])
            .arg(path)
            .arg(&out)
            .output()
            .context("espflash (run from the dev shell)")?;
        let bytes = fs::read(&out);
        let _ = fs::remove_file(&out);
        if !run.status.success() {
            bail!("espflash: {}", String::from_utf8_lossy(&run.stderr).trim());
        }
        let image = Self::new(bytes?)?;
        ensure!(
            image.build[..] == Sha256::digest(&file)[..],
            "the image does not name the ELF file it was made from"
        );
        store.keep_elf(&image.build, &file)?;
        Ok(image)
    }
}

/// How long things may take. The simulated boards are faster.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// From the restart to the end of the trial and the previous image's start.
    pub back: Duration,
    /// Between two looks at a board that restarts.
    pub poll: Duration,
    /// A board still booting is waited for this long.
    pub booting: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            // The trial takes 60 s; then a boot with the link's negotiation.
            back: Duration::from_secs(100),
            poll: Duration::from_millis(200),
            booting: Duration::from_secs(15),
        }
    }
}

/// How an update or a restart ended on one board.
#[derive(Debug)]
pub enum Outcome {
    /// It runs the image meant, for good. The self-test's failed checks.
    Good { failed: Vec<String> },
    /// It went back to its previous image; the crash report of the one that failed, if it left
    /// one.
    RolledBack {
        why: Option<&'static str>,
        crash: Option<Vec<u8>>,
    },
    /// It said no: nothing changed.
    Refused(Refusal),
    /// It restarted, or dropped the transfer, before the image was selected: nothing changed.
    Interrupted,
    /// It runs this build, which is neither its previous one nor the one sent: somebody else
    /// updates it. Not confirmed.
    OtherBuild([u8; 32]),
    /// It did not answer any more.
    Lost,
    /// This computer's network failed.
    Failed(String),
}

impl Outcome {
    pub fn is_good(&self) -> bool {
        matches!(self, Self::Good { .. })
    }
}

impl From<Fault> for Outcome {
    fn from(f: Fault) -> Self {
        match f {
            Fault::Refused(why) => Self::Refused(why),
            Fault::Silent => Self::Lost,
            f => Self::Failed(f.to_string()),
        }
    }
}

/// Puts `image` on `board` and waits for how it ends. `say` gets the steps.
pub fn update(board: &Board, image: &Image, t: &Timing, say: &dyn Fn(&str)) -> Outcome {
    let run = || -> Result<Outcome, Fault> {
        let mut c = Client::open(board.addr)?;
        if board.build == image.build && board.state == ImageState::Confirmed {
            say("runs this build already");
            return good(&mut c);
        }
        let mut now = board.clone();
        for attempt in 1.. {
            let out = send(&mut c, &now, image, t, say)?;
            if !matches!(out, Outcome::Interrupted) || attempt == ATTEMPTS {
                return Ok(out);
            }
            say("interrupted before the end, starting again");
            now = c.hello(TRANSFER_PATIENCE)?;
        }
        unreachable!("the last attempt returns")
    };
    run().unwrap_or_else(Outcome::from)
}

/// One attempt at an update of a board in the state `old`.
fn send(
    c: &mut Client,
    old: &Board,
    image: &Image,
    t: &Timing,
    say: &dyn Fn(&str),
) -> Result<Outcome, Fault> {
    let start = Instant::now();
    say(&format!(
        "sending {} KB into slot {}",
        image.bytes.len().div_ceil(1024),
        1 - old.slot
    ));
    let boot = old.boot;
    let sent = transfer(c, image, t).and_then(|()| {
        say(&format!(
            "sent in {:.1} s, checking and restarting",
            start.elapsed().as_secs_f64()
        ));
        taken(c.order(Op::Finish { boot }, TRANSFER_PATIENCE))
    });
    let goal = Goal {
        old,
        switch: true,
        build: Some(image.build),
        taken: match sent {
            Ok(taken) => taken,
            // It knows of no update: it restarted meanwhile.
            Err(Fault::Refused(Refusal::Order)) => return Ok(Outcome::Interrupted),
            Err(e) => return Err(e),
        },
    };
    settle(c, &goal, t, say)
}

/// Restarts `board`, into the previous image if `previous`, and waits for it.
pub fn restart(board: &Board, previous: bool, t: &Timing, say: &dyn Fn(&str)) -> Outcome {
    let run = || -> Result<Outcome, Fault> {
        let mut c = Client::open(board.addr)?;
        let boot = board.boot;
        let taken = taken(c.order(Op::Reboot { boot, previous }, PATIENCE))?;
        say("restarting");
        let goal = Goal {
            old: board,
            switch: previous,
            build: None,
            taken,
        };
        settle(&mut c, &goal, t, say)
    };
    run().unwrap_or_else(Outcome::from)
}

/// [`update`] on every board at once, each on its own.
pub fn update_all(
    boards: &[Board],
    image: &Image,
    t: &Timing,
    say: &(dyn Fn(&Board, &str) + Sync),
) -> Vec<Outcome> {
    each(boards, |b| update(b, image, t, &|text| say(b, text)))
}

/// Runs `f` for every board at once.
pub fn each<T: Send>(boards: &[Board], f: impl Fn(&Board) -> T + Sync) -> Vec<T> {
    thread::scope(|s| {
        let threads: Vec<_> = boards.iter().map(|b| s.spawn(|| f(b))).collect();
        threads
            .into_iter()
            .map(|t| t.join().expect("a board's thread panicked"))
            .collect()
    })
}

/// Whether the board took an order to restart. `false`: unknown. Its answer may have been lost, and
/// a repeat then finds another boot, or nobody; or it had restarted before.
fn taken(order: Result<(), Fault>) -> Result<bool, Fault> {
    match order {
        Ok(()) => Ok(true),
        Err(Fault::Silent | Fault::Refused(Refusal::Stale)) => Ok(false),
        Err(e) => Err(e),
    }
}

fn transfer(c: &mut Client, image: &Image, t: &Timing) -> Result<(), Fault> {
    let size = image.bytes.len();
    let mut next = begin(c, size as u32, image.sha256, t)? as usize;
    while next < size {
        let sector = &image.bytes[next..size.min(next + SECTOR)];
        next = c.sector(next as u32, sector, TRANSFER_PATIENCE)? as usize;
    }
    Ok(())
}

/// Starts or resumes the transfer: how much the board has. Waits for one still booting, and for
/// the end of another sender's update that stopped (this computer's own, killed, among them) or
/// that restarts the board.
fn begin(c: &mut Client, size: u32, sha256: [u8; 32], t: &Timing) -> Result<u32, Fault> {
    let deadline = Instant::now() + t.booting;
    loop {
        let r = c.ask(Op::Begin { size, sha256 }, PATIENCE, |r| match r {
            Reply::Progress { next } => Some(next),
            _ => None,
        });
        match r {
            Err(Fault::Silent | Fault::Refused(Refusal::NotReady | Refusal::Busy))
                if Instant::now() < deadline =>
            {
                thread::sleep(t.poll);
            }
            r => return r,
        }
    }
}

/// What a restart is meant to lead to.
struct Goal<'a> {
    /// The board before it.
    old: &'a Board,
    /// Into the other slot.
    switch: bool,
    /// The build expected there, when known.
    build: Option<[u8; 32]>,
    /// The board said it would.
    taken: bool,
}

/// After a restart: waits for the board and confirms its image.
fn settle(
    c: &mut Client,
    goal: &Goal<'_>,
    t: &Timing,
    say: &dyn Fn(&str),
) -> Result<Outcome, Fault> {
    let old = goal.old;
    let deadline = Instant::now() + t.back;
    let mut seen = None;
    // The build that ran in the other slot, and why it was given up.
    let mut tried = goal.build;
    let mut ran = false;
    let mut why = None;
    while Instant::now() < deadline {
        thread::sleep(t.poll);
        let b = match c.hello(t.poll.max(Duration::from_millis(100))) {
            Ok(b) if b.boot != old.boot => b,
            Ok(_) | Err(Fault::Silent) => continue,
            Err(e) => return Err(e),
        };
        if seen != Some(b.boot) {
            seen = Some(b.boot);
            say(&format!(
                "back in slot {}, build {} ({})",
                b.slot,
                short(&b.build),
                b.version
            ));
        }
        // An image built for another flash layout may not know its slot.
        let moved = b.slot != old.slot || (goal.build == Some(b.build) && b.build != old.build);
        if moved != goal.switch {
            if !goal.switch {
                tried = Some(old.build);
                why = Some("the firmware that ran was not confirmed yet, or kept crashing");
            } else if !(goal.taken || ran || dropped(c)?) {
                return Ok(Outcome::Interrupted);
            }
            let crash = if b.crash { c.crash()? } else { Vec::new() };
            // One from an earlier image says nothing about this one.
            let its = Report::decode(&crash).is_some_and(|r| match tried {
                Some(build) => r.build == build,
                None => r.build != b.build,
            });
            return Ok(Outcome::RolledBack {
                why,
                crash: its.then_some(crash),
            });
        }
        if goal.build.is_some_and(|build| build != b.build) {
            return Ok(Outcome::OtherBuild(b.build));
        }
        if goal.switch {
            ran = true;
            tried = Some(b.build);
        }
        if goal.switch && !b.updatable {
            // Kept, it could not be replaced over Ethernet any more. It may not find its own
            // record to give up: a restart then does it.
            why = Some("the new image does not accept this board's bootloader or flash layout");
            let build = b.build;
            if let Err(Fault::Refused(_)) = c.order(Op::Reject { build }, PATIENCE) {
                let (boot, previous) = (b.boot, false);
                taken(c.order(Op::Reboot { boot, previous }, PATIENCE))?;
            }
        } else if b.ready && b.state == ImageState::Confirmed {
            return good(c);
        } else if b.ready {
            let build = b.build;
            match c.order(Op::Confirm { build }, PATIENCE) {
                Ok(())
                | Err(Fault::Silent | Fault::Refused(Refusal::NotReady | Refusal::Stale)) => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(Outcome::Lost)
}

/// Whether the other slot's image was selected and given up. `true` if the board can't tell.
fn dropped(c: &mut Client) -> Result<bool, Fault> {
    let other = c.ask(Op::Status, PATIENCE, |r| match r {
        Reply::Status(s) => Some(s.other),
        _ => None,
    });
    match other {
        Ok(other) => Ok(other == OtherSlot::Dropped),
        Err(Fault::Refused(_)) => Ok(true),
        Err(e) => Err(e),
    }
}

/// The image stays: which checks of its self-test failed.
fn good(c: &mut Client) -> Result<Outcome, Fault> {
    let failed = c
        .checks()?
        .into_iter()
        .filter(|(_, v)| *v == Verdict::Fail)
        .map(|(id, _)| id)
        .collect();
    Ok(Outcome::Good { failed })
}
