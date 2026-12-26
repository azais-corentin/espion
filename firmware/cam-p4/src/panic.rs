//! The panic handler, exceptions included (esp-hal turns them into panics): LEDs and boost off,
//! the report saved for the next start ([`keep`]) and printed over USB, then a restart. Until
//! the image is confirmed, that restart drops it ([`crate::update`]).

use core::arch::asm;
use core::fmt::{self, Write as _};
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, Ordering};

use esp_println::{print, println};
use espion_ota::crash::REGISTERS;

use crate::{keep, logs, power};

/// Bytes of stack kept: `espflash monitor --elf` and `espion-bringup` unwind it.
const STACK_MAX: usize = 8 * 1024;

/// A text cut at its buffer's end.
struct Text {
    buf: [u8; 1024],
    len: usize,
}

impl fmt::Write for Text {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let n = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..][..n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

/// `pc`, `ra`, `sp` and `s0` to `s11` here.
#[inline(always)]
fn registers() -> [u32; REGISTERS] {
    let mut r = [0u32; REGISTERS];
    // SAFETY: stores registers into `r`, 60 bytes; changes `t0` only.
    unsafe {
        asm!(
            "auipc t0, 0",
            "sw t0, 0({r})",
            "sw ra, 4({r})",
            "sw sp, 8({r})",
            "sw s0, 12({r})",
            "sw s1, 16({r})",
            "sw s2, 20({r})",
            "sw s3, 24({r})",
            "sw s4, 28({r})",
            "sw s5, 32({r})",
            "sw s6, 36({r})",
            "sw s7, 40({r})",
            "sw s8, 44({r})",
            "sw s9, 48({r})",
            "sw s10, 52({r})",
            "sw s11, 56({r})",
            r = in(reg) r.as_mut_ptr(),
            out("t0") _,
            options(nostack),
        );
    }
    r
}

#[allow(
    clippy::large_stack_frames,
    reason = "the last function to run, 1.2 KB; the main stack, 64 KiB at least, is used to about 29 KB"
)]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    static ENTERED: AtomicBool = AtomicBool::new(false);
    let registers = registers();
    power::force_off();
    // A panic in here: the watchdog or this restart ends it.
    if ENTERED.swap(true, Ordering::Relaxed) {
        esp_hal::system::software_reset()
    }
    unsafe extern "C" {
        static _stack_start: u32;
    }
    let sp = registers[2] as usize;
    let top = (&raw const _stack_start) as usize;
    let len = top.saturating_sub(sp).min(STACK_MAX);
    // SAFETY: the stack in use, from this frame up to its top at most; nothing else runs that
    // could change it but this function, whose locals may differ from what is saved.
    let stack = unsafe { core::slice::from_raw_parts(sp as *const u8, len) };
    let mut text = Text {
        buf: [0; _],
        len: 0,
    };
    let _ = write!(text, "{info}");
    let message = &text.buf[..text.len];
    keep::panicked(message, &registers, stack);

    logs::flush_usb();
    println!("\n====================== PANIC ======================");
    println!("{}", core::str::from_utf8(message).unwrap_or("?"));
    // The form `espflash monitor --elf` decodes.
    print!("STACKDUMP: {:08x} ", registers[0]);
    for b in stack {
        print!("{b:02x}");
    }
    println!("\n");
    esp_hal::system::software_reset()
}
