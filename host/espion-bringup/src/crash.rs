//! Crash reports for people: the message, the backtrace as source lines, the end of the log.
//!
//! The board sends registers and raw stack; the ELF file of the same build ([`Store`] keeps those
//! this computer sent) has the call frame information that unwinds them: `.eh_frame`, which
//! esp-hal's linker script keeps out of the image, at address 0.

use std::{fmt::Write as _, fs};

use addr2line::{
    Loader,
    gimli::{
        BaseAddresses, CfaRule, EhFrame, LittleEndian, Register, RegisterRule, UnwindContext,
        UnwindSection,
    },
};
use anyhow::{Context, Result};
use espion_ota::crash::Report;
use object::{Object, ObjectSection, SectionKind};

use crate::boards::{Store, short};

/// The registers a RISC-V function preserves, in the report's order after `pc`: `ra`, `sp`, `s0`
/// to `s11`.
const SAVED: [usize; 14] = [1, 2, 8, 9, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27];
const RA: usize = 1;
const SP: usize = 2;
/// Calls followed at most.
const DEPTH: usize = 64;

/// The report in `bytes` as text; `None` when there is none.
pub fn show(bytes: &[u8], store: &Store) -> Option<String> {
    let r = Report::decode(bytes)?;
    let mut s = format!(
        "crash report of build {}, {:.1} s after its start\n{}\n",
        short(&r.build),
        f64::from(r.uptime_ms) / 1e3,
        String::from_utf8_lossy(r.message).trim_end(),
    );
    if r.registers[0] != 0 {
        let elf = store.elf(&r.build);
        match backtrace(&elf, &r) {
            Ok(lines) => s += &lines,
            Err(_) if !elf.exists() => {
                let _ = writeln!(s, "no backtrace: {} is not here", elf.display());
            }
            Err(e) => {
                let _ = writeln!(s, "no backtrace: {e:#}");
            }
        }
    }
    if !r.log.is_empty() {
        s += "its last log lines:\n";
        for line in String::from_utf8_lossy(r.log).lines() {
            let _ = writeln!(s, "  | {line}");
        }
    }
    Some(s)
}

fn backtrace(elf: &std::path::Path, r: &Report<'_>) -> Result<String> {
    let bytes = fs::read(elf)?;
    let loader = Loader::new(elf).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut s = String::new();
    let message = String::from_utf8_lossy(r.message);
    let named = addresses(&message);
    let mut listed = false;
    for a in named {
        let mut line = String::new();
        frames(&loader, a, &mut line);
        if !line.is_empty() {
            if !listed {
                s += "code addresses in the message:\n";
                listed = true;
            }
            let _ = writeln!(s, "  {a:#010x}");
            s += &line;
        }
    }
    s += "backtrace:\n";
    for step in unwind(&bytes, r)? {
        if step.found {
            s += "  ... (a function that never returns: its caller, from the stack)\n";
        }
        frames(&loader, step.at, &mut s);
    }
    Ok(s)
}

/// Appends the function at `pc` and those inlined there, with their source lines.
fn frames(loader: &Loader, pc: u32, s: &mut String) {
    let Ok(mut it) = loader.find_frames(u64::from(pc)) else {
        return;
    };
    while let Ok(Some(f)) = it.next() {
        let name = f
            .function
            .as_ref()
            .and_then(|n| n.demangle().ok().map(|n| n.into_owned()))
            .unwrap_or_else(|| "?".into());
        let _ = write!(s, "  {name}");
        if let Some(l) = f.location {
            let _ = write!(s, "\n      {}", source(l.file.unwrap_or("?")));
            if let Some(line) = l.line {
                let _ = write!(s, ":{line}");
            }
        }
        s.push('\n');
    }
}

/// A source path from this repository or the crate it belongs to on.
fn source(path: &str) -> &str {
    for root in ["/registry/src/", "/lib/rustlib/src/rust/"] {
        if let Some((_, rest)) = path.split_once(root) {
            return match rest.split_once('/') {
                Some((_, inside)) if root.starts_with("/registry") => {
                    inside.trim_start_matches('/')
                }
                _ => rest,
            };
        }
    }
    ["/firmware/", "/crates/"]
        .iter()
        .find_map(|d| path.find(d))
        .map_or(path, |at| &path[at + 1..])
}

/// The distinct `0x` words of a CPU exception's message (`mepc`, `ra`).
fn addresses(message: &str) -> Vec<u32> {
    let mut out = Vec::new();
    for part in message.split("0x").skip(1) {
        let digits = part.bytes().take_while(u8::is_ascii_hexdigit).count();
        if digits == 8
            && let Ok(a) = u32::from_str_radix(&part[..8], 16)
            && !out.contains(&a)
            && out.len() < 3
        {
            out.push(a);
        }
    }
    out
}

/// A frame of the backtrace.
struct Step {
    /// An address in the call, for its source line.
    at: u32,
    /// Found on the stack, not from the frame below it.
    found: bool,
}

/// The frames from the crash up through its callers, as far as the saved stack goes.
///
/// A function that never returns does not save its return address. Its caller is then the
/// function called just before the next return address on the stack, which that caller saved.
fn unwind(elf: &[u8], r: &Report<'_>) -> Result<Vec<Step>> {
    let elf = object::File::parse(elf)?;
    let section = elf
        .section_by_name(".eh_frame")
        .context("the ELF file has no .eh_frame")?;
    let data = section.uncompressed_data()?;
    let mut table = EhFrame::new(&data, LittleEndian);
    table.set_address_size(4);
    let bases = BaseAddresses::default().set_eh_frame(section.address());
    let mut ctx = UnwindContext::new();
    let code = |at: u32, len: usize| {
        let mut text = elf.sections().filter(|s| s.kind() == SectionKind::Text);
        text.find_map(|s| s.data_range(at.into(), len as u64).ok().flatten())
    };

    let bottom = r.registers[2];
    let load = |at: u32| {
        let at = at.checked_sub(bottom)? as usize;
        let word = r.stack.get(at..at + 4)?;
        Some(u32::from_le_bytes(word.try_into().ok()?))
    };
    let mut regs = [0u32; 32];
    for (n, value) in SAVED.iter().zip(&r.registers[1..]) {
        regs[*n] = *value;
    }
    let mut at = r.registers[0];
    let mut steps = vec![Step { at, found: false }];
    while steps.len() < DEPTH {
        let Ok(row) = table.unwind_info_for_address(
            &bases,
            &mut ctx,
            u64::from(at),
            EhFrame::cie_from_offset,
        ) else {
            break;
        };
        let CfaRule::RegisterAndOffset { register, offset } = row.cfa() else {
            break;
        };
        let Some(base) = regs.get(usize::from(register.0)) else {
            break;
        };
        let cfa = base.wrapping_add(*offset as u32);
        for n in SAVED {
            if let Some(RegisterRule::Offset(o)) = row.register(Register(n as u16)) {
                // Beyond the stack that was saved: 0, which ends the walk where it matters.
                regs[n] = load(cfa.wrapping_add(o as u32)).unwrap_or(0);
            }
        }
        regs[SP] = cfa;
        let saved = match row.register(Register(RA as u16)) {
            Some(RegisterRule::Undefined) => break,
            Some(RegisterRule::Offset(_)) => true,
            // Still in its register, unless a call has overwritten it.
            _ => steps.len() == 1,
        };
        if saved {
            if regs[RA] == 0 {
                break;
            }
        } else {
            let above = (cfa..).step_by(4).map_while(|a| Some((a, load(a)?)));
            let next = above
                .filter_map(|(a, ret)| Some((a, ret, call_before(ret, &code)?)))
                .next();
            let Some((a, ret, target)) = next else { break };
            if let Some(at) = target {
                steps.push(Step { at, found: true });
            }
            regs[RA] = ret;
            regs[SP] = a + 4;
        }
        // A return address is the instruction after the call.
        at = regs[RA].wrapping_sub(1);
        steps.push(Step { at, found: false });
    }
    Ok(steps)
}

/// Whether a call ends at `ret`, and its target if the instruction names it.
fn call_before<'a>(
    ret: u32,
    code: &impl Fn(u32, usize) -> Option<&'a [u8]>,
) -> Option<Option<u32>> {
    let word = |at: u32| Some(u32::from_le_bytes(code(at, 4)?.try_into().ok()?));
    if !ret.is_multiple_of(2) || ret < 8 {
        return None;
    }
    let i = word(ret - 4)?;
    if i & 0xFFF == 0x0EF {
        // jal ra
        let offset = (((i as i32) >> 31) << 20) as u32
            | (i & 0xF_F000)
            | (((i >> 20) & 1) << 11)
            | (((i >> 21) & 0x3FF) << 1);
        return Some(Some((ret - 4).wrapping_add(offset)));
    }
    if i & 0x7FFF == 0x0E7 {
        // jalr ra, of the address an auipc made just before
        let from = (i >> 15) & 31;
        let high = word(ret - 8).filter(|h| h & 0xFFF == (from << 7) | 0x17);
        return Some(high.map(|h| {
            (ret - 8)
                .wrapping_add(h & 0xFFFF_F000)
                .wrapping_add(((i as i32) >> 20) as u32)
        }));
    }
    let half = i >> 16;
    // c.jalr
    (half & 0xF07F == 0x9002 && (half >> 7) & 31 != 0).then_some(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_are_told_from_other_code_and_give_their_target() {
        // At 0x4000_0100: `words`, the last of them ending at the return address.
        let find = |words: &[u32]| {
            let text: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let base = 0x4000_0100u32;
            let code = |at: u32, len: usize| {
                let at = at.checked_sub(base)? as usize;
                text.get(at..at + len)
            };
            call_before(base + text.len() as u32, &code)
        };
        assert_eq!(
            find(&[0x13, 0x0080_00EF]),
            Some(Some(0x4000_010C)),
            "jal +8"
        );
        assert_eq!(
            find(&[0x13, 0xFFDF_F0EF]),
            Some(Some(0x4000_0100)),
            "jal -4"
        );
        let far = [0x0000_1097, 0xFFC0_80E7];
        assert_eq!(find(&far), Some(Some(0x4000_10FC)), "auipc, jalr");
        assert_eq!(find(&[0x13, 0x0007_80E7]), Some(None), "jalr a5");
        assert_eq!(find(&[0x13, 0x9782_0001]), Some(None), "c.jalr a5");
        assert_eq!(find(&[0x13, 0x13]), None, "nop");
        assert_eq!(find(&[0x13, 0x8082_0001]), None, "ret");
    }
    #[test]
    fn addresses_of_an_exception_are_found_once() {
        let m = "[ProCpu] Exception 'Load access fault (5)' mepc=0x40012345, mtval=0x00000000\n\
                 TrapFrame { ra: 0x40012345, t0: 0x4ff40000 }";
        assert_eq!(addresses(m), [0x4001_2345, 0, 0x4FF4_0000]);
        assert!(addresses("panicked at 0x12, 0xzz").is_empty());
    }

    #[test]
    fn paths_start_at_the_crate() {
        assert_eq!(
            source("/home/u/.cargo/registry/src/index.crates.io-1/esp-hal-1.2.2/src/lib.rs"),
            "esp-hal-1.2.2/src/lib.rs"
        );
        assert_eq!(
            source("/home/u/espion/firmware/cam-p4/src/main.rs"),
            "firmware/cam-p4/src/main.rs"
        );
        assert_eq!(source("src/main.rs"), "src/main.rs");
    }

    #[test]
    fn report_without_its_elf_still_shows() {
        let mut buf = [0; 1024];
        let report = Report {
            build: [7; 32],
            uptime_ms: 1500,
            registers: [0x4000_1000; 15],
            message: b"panicked at src/main.rs:1:2",
            log: b"INFO - one\n",
            stack: &[],
        };
        let n = report.encode(&mut buf).unwrap();
        let store = Store::at("/nonexistent".into());
        let s = show(&buf[..n], &store).unwrap();
        assert!(s.contains("build 07070707, 1.5 s"), "{s}");
        assert!(s.contains("panicked at src/main.rs:1:2"), "{s}");
        assert!(s.contains("no backtrace"), "{s}");
        assert!(s.contains("  | INFO - one"), "{s}");
        assert_eq!(show(&[], &store), None);
    }
}
