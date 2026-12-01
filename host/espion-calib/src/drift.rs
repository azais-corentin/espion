//! Calibration drift while tracking: per camera, an exponentially weighted mean of the squared
//! reprojection error of its tracked markers, against the camera's baseline after
//! calibration. A camera is flagged when that RMS reaches twice its baseline or exceeds an
//! absolute limit (0.3 px), and at once when its board's bump counter changes (the
//! accelerometer felt a knock: the camera may have moved).
//!
//! The errors to feed: each camera's pixel error against the marker triangulated by the
//! other cameras (leave one out), so a camera's own blob doesn't pull the point towards
//! itself and hide its error.

/// The drift monitor's settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DriftOptions {
    /// Weight of each new error in the mean (an effective window of about `1 / alpha`
    /// errors).
    pub alpha: f64,
    /// Flag at this multiple of the baseline RMS.
    pub ratio: f64,
    /// Flag above this RMS, pixels, whatever the baseline.
    pub limit_px: f64,
    /// Errors needed after a (re)start before the RMS can flag.
    pub warm_up: u32,
}

impl Default for DriftOptions {
    fn default() -> Self {
        Self {
            alpha: 0.01,
            ratio: 2.0,
            limit_px: 0.3,
            warm_up: 50,
        }
    }
}

/// A camera's state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Status {
    Ok,
    /// The error's RMS crossed the threshold (pixels).
    Drift {
        rms_px: f64,
    },
    /// The bump counter changed.
    Bumped,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CameraDrift {
    baseline: f64,
    mean_sq: f64,
    count: u32,
    bumps: Option<u32>,
    status: Status,
}

/// The drift monitor of a rig.
#[derive(Debug, Clone, PartialEq)]
pub struct Drift {
    opts: DriftOptions,
    cameras: Vec<CameraDrift>,
}

impl Drift {
    /// A monitor for cameras of baseline RMS `baselines` (pixels, after calibration).
    pub fn new(baselines: &[f64], opts: DriftOptions) -> Self {
        Self {
            opts,
            cameras: baselines
                .iter()
                .map(|&b| CameraDrift {
                    baseline: b,
                    mean_sq: b * b,
                    count: 0,
                    bumps: None,
                    status: Status::Ok,
                })
                .collect(),
        }
    }

    /// One reprojection error (pixels) of camera `cam`; its status after it.
    pub fn observe(&mut self, cam: usize, error_px: f64) -> Status {
        let o = self.opts;
        let c = &mut self.cameras[cam];
        c.mean_sq += o.alpha * (error_px * error_px - c.mean_sq);
        c.count = c.count.saturating_add(1);
        if c.status == Status::Ok && c.count >= o.warm_up {
            let rms = c.mean_sq.sqrt();
            if rms >= o.ratio * c.baseline || rms > o.limit_px {
                c.status = Status::Drift { rms_px: rms };
            }
        }
        c.status
    }

    /// Camera `cam`'s board reports `bumps`; a change from the last report flags it.
    pub fn bumps(&mut self, cam: usize, bumps: u32) -> Status {
        let c = &mut self.cameras[cam];
        if c.bumps.is_some_and(|b| b != bumps) {
            c.status = Status::Bumped;
        }
        c.bumps = Some(bumps);
        c.status
    }

    /// Camera `cam`'s status.
    pub fn status(&self, cam: usize) -> Status {
        self.cameras[cam].status
    }

    /// Camera `cam`'s current RMS estimate, pixels.
    pub fn rms(&self, cam: usize) -> f64 {
        self.cameras[cam].mean_sq.sqrt()
    }

    /// Camera `cam`'s RMS over its baseline. One moved camera skews the points triangulated
    /// with it, so the others' errors rise too (less): the camera with the largest ratio is
    /// the suspect, and [`crate::refine`] tells how far each one moved.
    pub fn ratio(&self, cam: usize) -> f64 {
        let c = &self.cameras[cam];
        c.mean_sq.sqrt() / c.baseline.max(f64::MIN_POSITIVE)
    }

    /// Camera `cam` was recalibrated (or refined): a new baseline, the flag cleared.
    pub fn rebaseline(&mut self, cam: usize, baseline: f64) {
        let c = &mut self.cameras[cam];
        c.baseline = baseline;
        c.mean_sq = baseline * baseline;
        c.count = 0;
        c.status = Status::Ok;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_at_the_baseline_stay_ok_and_double_ones_flag() {
        let mut d = Drift::new(&[0.07, 0.07], DriftOptions::default());
        for _ in 0..2000 {
            assert_eq!(d.observe(0, 0.07), Status::Ok);
        }
        let mut n = 0;
        while d.observe(1, 0.2) == Status::Ok {
            n += 1;
            assert!(n < 1000);
        }
        assert!(matches!(d.status(1), Status::Drift { .. }));
        d.rebaseline(1, 0.07);
        assert_eq!(d.status(1), Status::Ok);
    }

    #[test]
    fn a_bump_counter_change_flags_at_once() {
        let mut d = Drift::new(&[0.07], DriftOptions::default());
        assert_eq!(d.bumps(0, 5), Status::Ok);
        assert_eq!(d.bumps(0, 5), Status::Ok);
        assert_eq!(d.bumps(0, 6), Status::Bumped);
    }
}
