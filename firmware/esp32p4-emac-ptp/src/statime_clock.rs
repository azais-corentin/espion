//! `statime::Clock` for [`Clock`] (feature `statime`).

use statime::config::TimePropertiesDS;
use statime::time::{Duration, Time};

use crate::{Clock, Error};

fn to_time(t: crate::Timestamp) -> Time {
    Time::from_nanos(t.as_nanos())
}

impl statime::Clock for Clock {
    type Error = Error;

    fn now(&self) -> Time {
        to_time(Clock::now(self))
    }

    fn step_clock(&mut self, offset: Duration) -> Result<Time, Error> {
        let ns = i64::try_from(offset.nanos_rounded()).map_err(|_| Error::Range)?;
        Ok(to_time(self.step(ns)?))
    }

    fn set_frequency(&mut self, ppm: f64) -> Result<Time, Error> {
        if !ppm.is_finite() {
            return Err(Error::Rate);
        }
        // ppm → parts per trillion; `as` saturates, and `addend_at` refuses what does not fit.
        self.set_frequency_ppt((ppm * 1e6) as i64)?;
        Ok(to_time(Clock::now(self)))
    }

    fn set_properties(&mut self, _: &TimePropertiesDS) -> Result<(), Error> {
        // The clock keeps PTP time (TAI); the UTC offset and leap flags are statime's to
        // carry.
        Ok(())
    }
}
