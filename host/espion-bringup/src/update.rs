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
use espion_proto::mgmt::{ImageState, Op, Refusal, Reply, SECTOR, Verdict};
use sha2::{Digest, Sha256};

use crate::{
    boards::{Board, Store, short},
    client::{Client, Fault, PATIENCE},
};

/// How long a board without an answer may hold up a transfer or its end.
const TRANSFER_PATIENCE: Duration = Duration::from_secs(10);
/// How often a transfer the board forgot (it restarted) starts again.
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
        let start = Instant::now();
        say(&format!(
            "sending {} KB into slot {}",
            image.bytes.len().div_ceil(1024),
            1 - board.slot
        ));
        transfer(&mut c, image, t)?;
        say(&format!(
            "sent in {:.1} s, checking and restarting",
            start.elapsed().as_secs_f64()
        ));
        let boot = board.boot;
        gone(c.order(Op::Finish { boot }, TRANSFER_PATIENCE))?;
        settle(&mut c, board, true, t, say)
    };
    run().unwrap_or_else(Outcome::from)
}

/// Restarts `board`, into the previous image if `previous`, and waits for it.
pub fn restart(board: &Board, previous: bool, t: &Timing, say: &dyn Fn(&str)) -> Outcome {
    let run = || -> Result<Outcome, Fault> {
        let mut c = Client::open(board.addr)?;
        let boot = board.boot;
        gone(c.order(Op::Reboot { boot, previous }, PATIENCE))?;
        say("restarting");
        settle(&mut c, board, previous, t, say)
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

/// The order to restart is good when its answer was lost: a repeat then finds another boot, or
/// nobody. What runs afterwards tells.
fn gone(order: Result<(), Fault>) -> Result<(), Fault> {
    match order {
        Err(Fault::Silent | Fault::Refused(Refusal::Stale)) => Ok(()),
        order => order,
    }
}

fn transfer(c: &mut Client, image: &Image, t: &Timing) -> Result<(), Fault> {
    let size = image.bytes.len() as u32;
    let sha256 = image.sha256;
    let mut attempt = 1;
    loop {
        let mut next = begin(c, size, sha256, t)?;
        while next < size {
            let at = next as usize;
            let sector = &image.bytes[at..image.bytes.len().min(at + SECTOR)];
            match c.sector(next, sector, TRANSFER_PATIENCE) {
                Ok(n) => next = n,
                // It restarted meanwhile and knows of no update.
                Err(Fault::Refused(Refusal::Order)) if attempt < ATTEMPTS => break,
                Err(e) => return Err(e),
            }
        }
        if next >= size {
            return Ok(());
        }
        attempt += 1;
    }
}

/// Starts or resumes the transfer, waiting for a board still booting: how much it has.
fn begin(c: &mut Client, size: u32, sha256: [u8; 32], t: &Timing) -> Result<u32, Fault> {
    let deadline = Instant::now() + t.booting;
    loop {
        let r = c.ask(Op::Begin { size, sha256 }, PATIENCE, |r| match r {
            Reply::Progress { next } => Some(next),
            _ => None,
        });
        match r {
            Err(Fault::Refused(Refusal::NotReady)) if Instant::now() < deadline => {
                thread::sleep(t.poll);
            }
            r => return r,
        }
    }
}

/// After a restart: waits for the board and confirms its image. `switched`: into the other slot.
fn settle(
    c: &mut Client,
    old: &Board,
    switched: bool,
    t: &Timing,
    say: &dyn Fn(&str),
) -> Result<Outcome, Fault> {
    let deadline = Instant::now() + t.back;
    let mut seen = None;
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
        if switched && b.slot == old.slot {
            let crash = if b.crash { c.crash()? } else { Vec::new() };
            let of_trial = Report::decode(&crash).is_some_and(|r| Some(r.build) != Some(b.build));
            return Ok(Outcome::RolledBack {
                why,
                crash: of_trial.then_some(crash),
            });
        }
        if let ImageState::Confirmed = b.state {
            if b.ready {
                return good(c);
            }
            continue;
        }
        let build = b.build;
        let op = if !b.updatable {
            // Confirmed, it could not be replaced over Ethernet any more.
            why = Some("the new image does not accept this board's bootloader or flash layout");
            Op::Reject { build }
        } else if b.ready {
            Op::Confirm { build }
        } else {
            continue;
        };
        match c.order(op, PATIENCE) {
            Ok(()) | Err(Fault::Silent | Fault::Refused(Refusal::NotReady | Refusal::Stale)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(Outcome::Lost)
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
