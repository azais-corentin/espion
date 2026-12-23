//! Finding the boards by their management service and choosing among them, and what this computer
//! remembers of them: the boards seen and the firmware sent ([`Store`]).
//!
//! A board is its MAC: one reached through two interfaces counts once, by cable if it can. The
//! boards are asked for by multicast; a firewall may drop answers to that, so the nodes that
//! answer an ICMPv6 echo and the boards seen before (their address follows from the MAC) are each
//! asked on their own address too.

use std::{
    fs,
    io::{self, ErrorKind},
    net::{Ipv6Addr, SocketAddr, SocketAddrV6, UdpSocket},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use espion_proto::{
    cam::{DISCOVERY_GROUP, link_local},
    mgmt::{Hello, ImageState, MAX_DATAGRAM, Op, PORT, Reply, Request, ToHost},
};
use espion_server::link::{addr as link_addr, find::Finder};

use crate::addr::show_mac;

/// The longest a search takes.
pub const SEARCH: Duration = Duration::from_secs(3);
/// How long a search goes on at least while more boards than those found may exist.
const SETTLE: Duration = Duration::from_millis(800);
/// The question is repeated this often.
const REPEAT: Duration = Duration::from_millis(300);
/// How long a receive waits before the ICMPv6 answers are looked at again.
const POLL: Duration = Duration::from_millis(20);
/// ELF files kept for decoding crash reports.
const ELFS_KEPT: usize = 40;

pub type Mac = [u8; 6];

/// A board that answered, and what it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Board {
    /// Its management service.
    pub addr: SocketAddr,
    pub mac: Mac,
    pub build: [u8; 32],
    pub version: String,
    pub slot: u8,
    pub state: ImageState,
    pub boot: u32,
    pub uptime_ms: u32,
    pub ready: bool,
    pub updatable: bool,
    pub slot_size: u32,
    pub crash: bool,
}

impl Board {
    pub fn new(addr: SocketAddr, h: &Hello<'_>) -> Self {
        Self {
            addr,
            mac: h.mac,
            build: h.build,
            version: h.version.to_owned(),
            slot: h.slot,
            state: h.state,
            boot: h.boot,
            uptime_ms: h.uptime_ms,
            ready: h.ready,
            updatable: h.updatable,
            slot_size: h.slot_size,
            crash: h.crash,
        }
    }

    /// The end of its MAC, `78:74`: how it is named.
    pub fn tag(&self) -> String {
        tag(self.mac)
    }
}

/// The end of a MAC, `78:74`.
pub fn tag(mac: Mac) -> String {
    show_mac(mac)[12..].to_owned()
}

/// The first four bytes of a build, as the firmware logs them.
pub fn short(build: &[u8; 32]) -> String {
    hex(&build[..4])
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Which boards a command is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// Every board found, and those known but missing.
    All,
    /// By the end of the MAC, hexadecimal digits without separators.
    Endings(Vec<String>),
    /// The only board there is.
    Only,
}

impl Pick {
    /// From the `--board` arguments, else from `ESPION_BOARDS` (separated by spaces or commas).
    pub fn new(args: &[String], env: Option<&str>) -> Result<Self> {
        let names: Vec<&str> = if args.is_empty() {
            env.unwrap_or("")
                .split([' ', ','])
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            args.iter().map(String::as_str).collect()
        };
        if names.is_empty() {
            return Ok(Self::Only);
        }
        if names.contains(&"all") {
            return Ok(Self::All);
        }
        names
            .into_iter()
            .map(ending)
            .collect::<Result<_>>()
            .map(Self::Endings)
    }

    /// Whether the search may end: nothing it could still find would change the choice.
    fn settled(&self, found: &[Board], known: &[Mac], elapsed: Duration) -> bool {
        let is_found = |m: &Mac| found.iter().any(|b| b.mac == *m);
        match self {
            Self::Endings(e) => e.iter().all(|e| {
                // One known board that a full `78:74` names needs no waiting; else a second one
                // that fits may still answer.
                let mut fit = known.iter().filter(|m| ends(**m, e));
                let named =
                    e.len() >= 4 && fit.next().is_some_and(is_found) && fit.next().is_none();
                named || (elapsed >= SETTLE && found.iter().any(|b| ends(b.mac, e)))
            }),
            Self::All | Self::Only => {
                !found.is_empty() && known.iter().all(is_found) && elapsed >= SETTLE
            }
        }
    }

    /// The boards meant, and the names of those that did not answer.
    pub fn choose(&self, found: &[Board], known: &[Mac]) -> Result<Chosen> {
        match self {
            Self::All => Ok(Chosen {
                boards: found.to_vec(),
                missing: known
                    .iter()
                    .filter(|m| !found.iter().any(|b| b.mac == **m))
                    .map(|m| tag(*m))
                    .collect(),
            }),
            Self::Only => match found {
                [] => bail!("no board answered"),
                [board] => Ok(Chosen {
                    boards: vec![board.clone()],
                    missing: Vec::new(),
                }),
                many => bail!(
                    "several boards answered: {}. Choose with --board (repeatable, or `all`) or \
                     ESPION_BOARDS",
                    many.iter().map(Board::tag).collect::<Vec<_>>().join(", ")
                ),
            },
            Self::Endings(endings) => {
                let mut chosen = Chosen::default();
                for e in endings {
                    // Known boards count too: one that is slow to answer could be the one meant.
                    let mut fit: Vec<Mac> = found.iter().map(|b| b.mac).collect();
                    fit.extend(
                        known
                            .iter()
                            .filter(|m| !fit.contains(m))
                            .collect::<Vec<_>>(),
                    );
                    fit.retain(|m| ends(*m, e));
                    if let [a, b, ..] = fit[..] {
                        bail!("{e} fits both {} and {}", show_mac(a), show_mac(b));
                    }
                    match found.iter().find(|b| ends(b.mac, e)) {
                        None => chosen.missing.push(e.clone()),
                        Some(b) if !chosen.boards.contains(b) => chosen.boards.push(b.clone()),
                        Some(_) => {}
                    }
                }
                Ok(chosen)
            }
        }
    }
}

/// `78:74` → `7874`.
fn ending(s: &str) -> Result<String> {
    let e: String = s
        .chars()
        .filter(|c| !matches!(c, ':' | '-'))
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if e.is_empty() || e.len() > 12 || !e.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("{s:?} is not the end of a MAC (78:74) or `all`");
    }
    Ok(e)
}

fn ends(mac: Mac, ending: &str) -> bool {
    hex(&mac).ends_with(ending)
}

/// The boards a command is for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chosen {
    pub boards: Vec<Board>,
    /// Named or known, but no answer.
    pub missing: Vec<String>,
}

/// Where boards are looked for.
#[derive(Debug, Clone)]
pub enum Place {
    /// On these interfaces (indices).
    Link(Vec<u32>),
    /// At these addresses only.
    At(Vec<SocketAddr>),
}

/// Looks for boards until `pick` can't change, [`SEARCH`] at most. Sorted by MAC.
pub fn search(place: &Place, pick: &Pick, known: &[Mac]) -> io::Result<Vec<Board>> {
    let sock = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0))?;
    sock.set_read_timeout(Some(POLL))?;
    sock.set_multicast_loop_v6(false)?;
    let mut finder = None;
    let mut ask: Vec<SocketAddr> = match place {
        Place::At(addrs) => addrs.clone(),
        Place::Link(scopes) => {
            finder = Finder::new().ok();
            let on = |ip: [u8; 16], scope: u32| {
                SocketAddrV6::new(Ipv6Addr::from(ip), PORT, 0, scope).into()
            };
            scopes
                .iter()
                .flat_map(|&s| {
                    let known = known.iter().map(move |m| on(link_local(*m), s));
                    std::iter::once(on(DISCOVERY_GROUP, s)).chain(known)
                })
                .collect()
        }
    };
    let mut buf = [0; MAX_DATAGRAM];
    let hello = Request {
        seq: 0,
        op: Op::Hello,
    };
    let hello = hello.encode(&mut buf).expect("fits a datagram").to_vec();

    let start = Instant::now();
    let mut next = start;
    let mut found: Vec<Board> = Vec::new();
    while start.elapsed() < SEARCH && !pick.settled(&found, known, start.elapsed()) {
        if Instant::now() >= next {
            next += REPEAT;
            if let Some(f) = &mut finder {
                f.ping();
            }
            // An interface that is down or has no route is skipped.
            for to in &ask {
                let _ = sock.send_to(&hello, to);
            }
        }
        if let (Some(f), Place::Link(scopes)) = (&mut finder, place) {
            for node in f.answers() {
                let SocketAddr::V6(node) = node else { continue };
                let to = SocketAddrV6::new(*node.ip(), PORT, 0, node.scope_id()).into();
                if scopes.contains(&node.scope_id()) && !ask.contains(&to) {
                    let _ = sock.send_to(&hello, to);
                    ask.push(to);
                }
            }
        }
        match sock.recv_from(&mut buf) {
            Ok((n, from)) => {
                if let Ok(ToHost::Response(r)) = ToHost::decode(&buf[..n])
                    && let Reply::Hello(h) = r.reply
                {
                    add(&mut found, Board::new(from, &h));
                }
            }
            // A "port unreachable" from a node without the service is queued on the socket.
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock
                        | ErrorKind::TimedOut
                        | ErrorKind::Interrupted
                        | ErrorKind::ConnectionRefused
                ) => {}
            Err(e) => return Err(e),
        }
    }
    found.sort_by_key(|b| b.mac);
    Ok(found)
}

/// Adds a board, or its better path.
fn add(found: &mut Vec<Board>, board: Board) {
    match found.iter_mut().find(|b| b.mac == board.mac) {
        None => found.push(board),
        Some(b) if is_wireless(b.addr) && !is_wireless(board.addr) => *b = board,
        Some(_) => {}
    }
}

/// Whether `addr` is reached through Wi-Fi.
fn is_wireless(addr: SocketAddr) -> bool {
    let SocketAddr::V6(a) = addr else {
        return false;
    };
    link_addr::interface_name(a.scope_id()).is_some_and(|n| {
        Path::new("/sys/class/net")
            .join(n)
            .join("wireless")
            .exists()
    })
}

/// What this computer remembers, in `$XDG_STATE_HOME/espion`.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn open() -> Result<Self> {
        let state = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/state")))
            .context("neither XDG_STATE_HOME nor HOME is set")?;
        Ok(Self::at(state.join("espion")))
    }

    pub fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn list(&self) -> PathBuf {
        self.dir.join("boards")
    }

    /// The boards seen before.
    pub fn known(&self) -> Vec<Mac> {
        fs::read_to_string(self.list())
            .unwrap_or_default()
            .lines()
            .filter_map(mac)
            .collect()
    }

    /// Adds the boards found.
    pub fn remember(&self, boards: &[Board]) -> Result<()> {
        let mut known = self.known();
        let before = known.len();
        for b in boards {
            if !known.contains(&b.mac) {
                known.push(b.mac);
            }
        }
        if known.len() > before {
            self.save(&known)?;
        }
        Ok(())
    }

    /// Forgets the board whose MAC ends so.
    pub fn forget(&self, name: &str) -> Result<Mac> {
        let e = ending(name)?;
        let known = self.known();
        let fit: Vec<Mac> = known.iter().copied().filter(|m| ends(*m, &e)).collect();
        let [gone] = fit[..] else {
            bail!("{} known boards end in {name}", fit.len());
        };
        let rest: Vec<Mac> = known.into_iter().filter(|m| *m != gone).collect();
        self.save(&rest)?;
        Ok(gone)
    }

    fn save(&self, known: &[Mac]) -> Result<()> {
        let text: String = known.iter().map(|m| show_mac(*m) + "\n").collect();
        fs::create_dir_all(&self.dir)
            .and_then(|()| fs::write(self.list(), text))
            .with_context(|| self.list().display().to_string())
    }

    /// Where the ELF file of `build` is, or would be.
    pub fn elf(&self, build: &[u8; 32]) -> PathBuf {
        self.dir.join("firmware").join(hex(build) + ".elf")
    }

    /// Keeps an ELF file to decode the crash reports of its image; the oldest make room.
    pub fn keep_elf(&self, build: &[u8; 32], bytes: &[u8]) -> Result<()> {
        let to = self.elf(build);
        let dir = to.parent().expect("a file in a directory");
        fs::create_dir_all(dir)?;
        fs::write(&to, bytes).with_context(|| to.display().to_string())?;
        let mut kept: Vec<_> = fs::read_dir(dir)?
            .flatten()
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        kept.sort();
        for (_, old) in kept.iter().rev().skip(ELFS_KEPT) {
            let _ = fs::remove_file(old);
        }
        Ok(())
    }
}

/// `aa:bb:cc:dd:ee:ff`.
fn mac(s: &str) -> Option<Mac> {
    let mut mac = [0; 6];
    let mut parts = s.trim().split(':');
    for b in &mut mac {
        *b = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    parts.next().is_none().then_some(mac)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board(end: u8) -> Board {
        Board {
            addr: "[::1]:5011".parse().unwrap(),
            mac: [0xE8, 0xF6, 0x0A, 0xEB, 0x78, end],
            build: [0; 32],
            version: String::new(),
            slot: 0,
            state: ImageState::Confirmed,
            boot: 1,
            uptime_ms: 0,
            ready: true,
            updatable: true,
            slot_size: 0,
            crash: false,
        }
    }

    fn pick(args: &[&str], env: Option<&str>) -> Pick {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        Pick::new(&args, env).unwrap()
    }

    #[test]
    fn arguments_come_before_the_environment() {
        let one = Pick::Endings(vec!["7874".into()]);
        assert_eq!(pick(&["78:74"], Some("all")), one);
        assert_eq!(pick(&[], Some("78:74")), one);
        assert_eq!(pick(&[], Some("all")), Pick::All);
        assert_eq!(
            pick(&[], Some("78:74, 78:62")),
            Pick::Endings(vec!["7874".into(), "7862".into()])
        );
        assert_eq!(pick(&[], Some("")), Pick::Only);
        assert_eq!(pick(&[], None), Pick::Only);
        assert!(Pick::new(&["left".into()], None).is_err());
    }

    #[test]
    fn never_guesses_between_boards() {
        let two = [board(0x62), board(0x74)];
        let e = Pick::Only.choose(&two, &[]).unwrap_err().to_string();
        assert!(e.contains("78:62, 78:74"), "{e}");
        assert_eq!(Pick::Only.choose(&two[..1], &[]).unwrap().boards.len(), 1);
        assert!(Pick::Only.choose(&[], &[]).is_err());
        assert!(pick(&["78"], None).choose(&[board(0x78)], &[]).is_ok());
        assert!(
            pick(&["4"], None)
                .choose(&[board(0x74), board(0x64)], &[])
                .is_err()
        );
    }

    #[test]
    fn missing_boards_are_named() {
        let known = [board(0x62).mac, board(0x65).mac, board(0x74).mac];
        let found = [board(0x62), board(0x74)];
        assert_eq!(Pick::All.choose(&found, &known).unwrap().missing, ["78:65"]);
        let c = pick(&["78:65", "78:74"], None)
            .choose(&found, &known)
            .unwrap();
        assert_eq!(
            (c.boards, c.missing),
            (vec![board(0x74)], vec!["7865".into()])
        );
    }

    #[test]
    fn search_goes_on_while_a_known_board_is_missing() {
        let known = [board(0x62).mac, board(0x74).mac];
        let late = Duration::from_secs(1);
        assert!(!Pick::All.settled(&[board(0x62)], &known, late));
        assert!(Pick::All.settled(&[board(0x62), board(0x74)], &known, late));
        assert!(!Pick::All.settled(&[board(0x62)], &known[..1], Duration::ZERO));
        let one = pick(&["78:62"], None);
        assert!(one.settled(&[board(0x62)], &known, Duration::ZERO));
        assert!(!one.settled(&[board(0x62)], &[], Duration::ZERO));
        assert!(one.settled(&[board(0x62)], &[], late));
    }

    #[test]
    fn ending_that_fits_two_boards_is_refused_whoever_answers_first() {
        let known = [board(0x64).mac, board(0x74).mac];
        let four = pick(&["4"], None);
        assert!(!four.settled(&[board(0x74)], &known, Duration::ZERO));
        assert!(four.choose(&[board(0x74)], &known).is_err());
        assert!(four.choose(&[board(0x74), board(0x64)], &[]).is_err());
        assert!(four.choose(&[board(0x74)], &known[1..]).is_ok());
    }

    #[test]
    fn boards_are_remembered_once_and_forgotten() {
        let dir = std::env::temp_dir().join(format!("espion-store-{}", std::process::id()));
        let store = Store::at(dir.clone());
        store.remember(&[board(0x62), board(0x74)]).unwrap();
        store.remember(&[board(0x74)]).unwrap();
        assert_eq!(store.known(), [board(0x62).mac, board(0x74).mac]);
        assert!(store.forget("78:65").is_err());
        assert_eq!(store.forget("78:62").unwrap(), board(0x62).mac);
        assert_eq!(store.known(), [board(0x74).mac]);
        fs::remove_dir_all(dir).unwrap();
    }
}
