//! The ramp: short soaks at rising rates until one loses or corrupts a datagram, so the soak's
//! rate is chosen from a measurement. The whole ramp stays within [`MAX_TOTAL`].

use std::{
    io::{self, ErrorKind},
    net::SocketAddr,
    time::{Duration, Instant},
};

use crate::{
    pattern::Sizes,
    soak::{self, Summary},
};

/// Longest ramp, every step and its drain included.
pub const MAX_TOTAL: Duration = Duration::from_secs(30);

/// One ramp.
#[derive(Debug, Clone)]
pub struct Config {
    pub addr: SocketAddr,
    /// First rate, Mbit/s.
    pub start_mbit: f64,
    /// Added after each clean step, Mbit/s.
    pub step_mbit: f64,
    /// Last rate tried, Mbit/s.
    pub max_mbit: f64,
    /// Sending time of each step.
    pub step: Duration,
    pub sizes: Sizes,
    /// Each step's drain ([`soak::Config::drain`]).
    pub drain: Duration,
}

/// Why the ramp stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// A step lost or corrupted a datagram.
    Failed,
    /// Every rate up to the maximum was clean.
    Max,
    /// The next step would have gone past [`MAX_TOTAL`].
    TimeCap,
}

/// The steps run.
#[derive(Debug, Clone)]
pub struct Ramp {
    pub steps: Vec<Summary>,
    pub stop: Stop,
}

impl Ramp {
    /// The highest rate asked for whose step was clean, Mbit/s.
    pub fn highest_clean(&self) -> Option<f64> {
        self.steps
            .iter()
            .filter(|s| s.passed())
            .map(|s| s.rate_mbit)
            .reduce(f64::max)
    }
}

/// Runs the ramp, calling `on_step` after each step.
pub fn run(cfg: &Config, mut on_step: impl FnMut(&Summary)) -> io::Result<Ramp> {
    let positive = |v: f64| v.is_finite() && v > 0.0;
    if !(positive(cfg.start_mbit) && positive(cfg.step_mbit) && cfg.max_mbit >= cfg.start_mbit) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "the rates must be above 0 Mbit/s and the maximum at least the start",
        ));
    }
    let per_step = cfg.step + cfg.drain;
    if per_step > MAX_TOTAL {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("one step takes longer than {} s", MAX_TOTAL.as_secs()),
        ));
    }
    let start = Instant::now();
    let mut steps = Vec::new();
    for i in 0u32.. {
        let rate_mbit = cfg.start_mbit + f64::from(i) * cfg.step_mbit;
        // Tolerates the rounding of repeated steps (0.1 + 0.2 …).
        if rate_mbit > cfg.max_mbit * (1.0 + 1e-9) {
            return Ok(Ramp {
                steps,
                stop: Stop::Max,
            });
        }
        if start.elapsed() + per_step > MAX_TOTAL {
            return Ok(Ramp {
                steps,
                stop: Stop::TimeCap,
            });
        }
        let summary = soak::run(
            &soak::Config {
                addr: cfg.addr,
                duration: cfg.step,
                rate_mbit,
                sizes: cfg.sizes,
                drain: cfg.drain,
            },
            |_| {},
        )?;
        on_step(&summary);
        let passed = summary.passed();
        steps.push(summary);
        if !passed {
            break;
        }
    }
    Ok(Ramp {
        steps,
        stop: Stop::Failed,
    })
}
