//! Host stand-ins for the bus, the delay and the executor.

#![allow(dead_code)]

use core::{
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
};

use embedded_hal_async::{
    delay::DelayNs,
    i2c::{self, ErrorKind, ErrorType, I2c, Operation},
};

/// A bus error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusError;

impl i2c::Error for BusError {
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}

/// Register reset values from the datasheet's register map (V1.0 p.19).
pub const RESET_VALUES: [(u8, u8); 20] = [
    (0x01, 0x13),
    (0x10, 0x0F),
    (0x11, 0xDE),
    (0x22, 0x09),
    (0x23, 0x30),
    (0x24, 0x01),
    (0x28, 0x0A),
    (0x2A, 0x04),
    (0x2B, 0x0A),
    (0x2C, 0x18),
    (0x2D, 0x08),
    // Everything else listed on p.19 resets to 0x00.
    (0x00, 0x00),
    (0x0F, 0x00),
    (0x12, 0x00),
    (0x16, 0x00),
    (0x17, 0x00),
    (0x19, 0x00),
    (0x1A, 0x00),
    (0x20, 0x00),
    (0x21, 0x00),
];

/// The sensor as a register file at 7-bit 0x62: single-register writes are logged and
/// stored, reads continue at the next address. Writing 0x24 to 0x00 restores the reset values.
pub struct MockSensor {
    pub regs: [u8; 256],
    /// Fail every transaction.
    pub fail: bool,
    /// `(register, value)` in write order.
    pub writes: Vec<(u8, u8)>,
    /// `(first register, length)` of every read.
    pub reads: Vec<(u8, usize)>,
}

impl MockSensor {
    pub fn new() -> Self {
        let mut s = Self {
            regs: [0; 256],
            fail: false,
            writes: Vec::new(),
            reads: Vec::new(),
        };
        s.reset();
        s
    }

    fn reset(&mut self) {
        self.regs = [0; 256];
        for (reg, value) in RESET_VALUES {
            self.regs[reg as usize] = value;
        }
    }
}

impl ErrorType for MockSensor {
    type Error = BusError;
}

impl I2c for MockSensor {
    async fn transaction(
        &mut self,
        address: u8,
        operations: &mut [Operation<'_>],
    ) -> Result<(), BusError> {
        if self.fail || address != 0x62 {
            return Err(BusError);
        }
        let mut pointer = None;
        for op in operations {
            match op {
                Operation::Write([reg, value]) => {
                    self.writes.push((*reg, *value));
                    if *reg == 0x00 && *value == 0x24 {
                        self.reset();
                    } else {
                        self.regs[*reg as usize] = *value;
                    }
                }
                Operation::Write([reg]) => pointer = Some(*reg),
                Operation::Write(other) => panic!("unexpected write {other:02x?}"),
                Operation::Read(buf) => {
                    let start = pointer.expect("read without a register address");
                    self.reads.push((start, buf.len()));
                    for (i, b) in buf.iter_mut().enumerate() {
                        *b = self.regs[start as usize + i];
                    }
                }
            }
        }
        Ok(())
    }
}

/// Records the delays asked for.
#[derive(Default)]
pub struct MockDelay {
    pub ms: Vec<u32>,
}

impl DelayNs for MockDelay {
    async fn delay_ns(&mut self, _ns: u32) {
        panic!("the driver waits in milliseconds");
    }

    async fn delay_ms(&mut self, ms: u32) {
        self.ms.push(ms);
    }
}

/// Runs a future that never waits (the mocks complete at once).
pub fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}
