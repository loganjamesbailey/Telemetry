//! Piecewise-linear fan curve and the pure control loop that drives it.
//!
//! Behavior matches the Swift implementation, including the sanitize gaps
//! called out in `REVIEW.md`. This crate does not "fix" those; it reproduces
//! the loop the app actually runs.

/// One point on a fan curve: at `temp_c`, run the fan at `rpm`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurvePoint {
    pub temp_c: f64,
    pub rpm: f64,
}

impl CurvePoint {
    pub fn new(temp_c: f64, rpm: f64) -> Self {
        Self { temp_c, rpm }
    }
}

/// Zero-RPM hybrid mode. Below `release_below_c` (sustained for
/// `release_delay_seconds`) the curve releases the fan back to automatic
/// control. At `reacquire_above_c` the curve takes control back.
///
/// The gap between the two thresholds is the anti-flap margin. `sanitized`
/// enforces a minimum of 2 °C.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HybridAutoConfig {
    pub release_below_c: f64,
    pub reacquire_above_c: f64,
    pub release_delay_seconds: f64,
}

impl HybridAutoConfig {
    pub fn new(release_below_c: f64, reacquire_above_c: f64, release_delay_seconds: f64) -> Self {
        Self {
            release_below_c,
            reacquire_above_c,
            release_delay_seconds,
        }
    }
}

/// Stable identity for the sensor driving a curve.
///
/// Only the virtual case is exercised by this slice. SMC and HID identities
/// are carried so a later sensor crate can bind curves without changing the
/// curve type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SensorId {
    Smc(String),
    Hid { name: String, ordinal: i32 },
    Virtual(String),
}

/// A user-editable fan curve. Evaluation is [`target_rpm`]; the state machine
/// is [`CurveRuntime`].
#[derive(Clone, Debug, PartialEq)]
pub struct FanCurve {
    pub name: String,
    pub input: SensorId,
    pub points: Vec<CurvePoint>,
    pub hysteresis_c: f64,
    pub min_dwell_seconds: f64,
    pub hybrid_auto: Option<HybridAutoConfig>,
}

impl FanCurve {
    pub fn new(
        name: impl Into<String>,
        input: SensorId,
        points: Vec<CurvePoint>,
        hysteresis_c: f64,
        min_dwell_seconds: f64,
        hybrid_auto: Option<HybridAutoConfig>,
    ) -> Self {
        Self {
            name: name.into(),
            input,
            points,
            hysteresis_c,
            min_dwell_seconds,
            hybrid_auto,
        }
    }

    /// Copy with the invariants the Swift `sanitized(minRPM:maxRPM:)` enforces:
    /// temperatures clamped to 0..=120, RPM clamped to the fan range, points
    /// sorted and truncated to 8, at least two points, non-negative hysteresis
    /// and dwell, hybrid release in 0..=110, reacquire at least 2 °C above
    /// release, and release delay at least 5 s.
    ///
    /// `min_rpm` must be <= `max_rpm`. See `REVIEW.md` for the two gaps this
    /// function still has (hot-end truncation, unsorted pad point).
    pub fn sanitized(&self, min_rpm: f64, max_rpm: f64) -> Self {
        let mut copy = self.clone();
        copy.points = copy
            .points
            .iter()
            .map(|point| CurvePoint {
                temp_c: point.temp_c.clamp(0.0, 120.0),
                rpm: point.rpm.clamp(min_rpm, max_rpm),
            })
            .collect();
        copy.points.sort_by(|a, b| a.temp_c.total_cmp(&b.temp_c));
        if copy.points.len() > 8 {
            copy.points.truncate(8);
        }
        while copy.points.len() < 2 {
            copy.points.push(CurvePoint {
                temp_c: 90.0,
                rpm: max_rpm,
            });
        }
        copy.hysteresis_c = copy.hysteresis_c.max(0.0);
        copy.min_dwell_seconds = copy.min_dwell_seconds.max(0.0);
        if let Some(hybrid) = copy.hybrid_auto.as_mut() {
            hybrid.release_below_c = hybrid.release_below_c.clamp(0.0, 110.0);
            hybrid.reacquire_above_c = hybrid.reacquire_above_c.max(hybrid.release_below_c + 2.0);
            hybrid.release_delay_seconds = hybrid.release_delay_seconds.max(5.0);
        }
        copy
    }
}

/// Piecewise-linear interpolation.
///
/// Below the first point, returns the first RPM. Above the last point, returns
/// the last RPM. Assumes points sorted by temperature (see [`FanCurve::sanitized`]).
/// A segment whose endpoints are within 0.0001 °C steps to the later RPM.
pub fn target_rpm(points: &[CurvePoint], temp_c: f64) -> f64 {
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return 0.0;
    };
    if temp_c <= first.temp_c {
        return first.rpm;
    }
    if temp_c >= last.temp_c {
        return last.rpm;
    }
    for i in 1..points.len() {
        let a = &points[i - 1];
        let b = &points[i];
        if temp_c <= b.temp_c {
            let span = b.temp_c - a.temp_c;
            if span <= 0.0001 {
                return b.rpm;
            }
            let fraction = (temp_c - a.temp_c) / span;
            return a.rpm + fraction * (b.rpm - a.rpm);
        }
    }
    last.rpm
}

/// What the caller should do after one tick. The runtime never touches hardware.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    /// Send this target to the fan controller.
    Set {
        rpm: f64,
    },
    /// Hand the fan back to automatic control (hybrid zone entered).
    Release,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Controlling,
    /// Hybrid-auto released; automatic control owns the fan until reacquire.
    Released,
}

/// The curve state machine. Time is an argument; effects are returned as [`Action`].
pub struct CurveRuntime {
    phase: Phase,
    curve: FanCurve,
    last_sent_rpm: Option<f64>,
    temp_at_last_send: Option<f64>,
    last_decrease_at: Option<f64>,
    below_since: Option<f64>,
    last_send_at: Option<f64>,
}

impl CurveRuntime {
    /// RPM changes smaller than this are noise. Every write is a privileged call
    /// in the Swift app, so the same floor is kept here.
    pub const MINIMUM_DELTA_RPM: f64 = 50.0;
    /// Floor between any two sends, including increases.
    pub const MINIMUM_SEND_INTERVAL: f64 = 2.0;
    /// Increases also require the temperature itself to have risen this much
    /// since the last send, so sensor jitter on a steep segment cannot ratchet
    /// the fan upward.
    pub const UP_DEADBAND_C: f64 = 1.5;

    pub fn new(curve: FanCurve) -> Self {
        Self {
            phase: Phase::Controlling,
            curve,
            last_sent_rpm: None,
            temp_at_last_send: None,
            last_decrease_at: None,
            below_since: None,
            last_send_at: None,
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Advance one tick. `now` is seconds on the same clock as previous calls.
    pub fn step(&mut self, temp_c: f64, now: f64) -> Action {
        if let Some(hybrid) = self.curve.hybrid_auto {
            match self.phase {
                Phase::Released => {
                    if temp_c >= hybrid.reacquire_above_c {
                        self.phase = Phase::Controlling;
                        self.below_since = None;
                        let target = target_rpm(&self.curve.points, temp_c);
                        self.record_send(target, temp_c, now);
                        return Action::Set { rpm: target };
                    }
                    return Action::None;
                }
                Phase::Controlling => {
                    if temp_c < hybrid.release_below_c {
                        if let Some(since) = self.below_since {
                            if now - since >= hybrid.release_delay_seconds {
                                self.phase = Phase::Released;
                                self.below_since = None;
                                self.last_sent_rpm = None;
                                self.temp_at_last_send = None;
                                return Action::Release;
                            }
                        } else {
                            self.below_since = Some(now);
                        }
                    } else {
                        self.below_since = None;
                    }
                }
            }
        }

        let target = target_rpm(&self.curve.points, temp_c);

        let Some(last) = self.last_sent_rpm else {
            self.record_send(target, temp_c, now);
            return Action::Set { rpm: target };
        };

        let delta = target - last;
        if delta.abs() < Self::MINIMUM_DELTA_RPM {
            return Action::None;
        }

        if let Some(last_send) = self.last_send_at {
            if now - last_send < Self::MINIMUM_SEND_INTERVAL {
                return Action::None;
            }
        }

        if delta > 0.0 {
            if let Some(anchor) = self.temp_at_last_send {
                if temp_c - anchor < Self::UP_DEADBAND_C {
                    return Action::None;
                }
            }
            self.record_send(target, temp_c, now);
            return Action::Set { rpm: target };
        }

        if let Some(anchor) = self.temp_at_last_send {
            if anchor - temp_c < self.curve.hysteresis_c {
                return Action::None;
            }
        }
        if let Some(last_decrease) = self.last_decrease_at {
            if now - last_decrease < self.curve.min_dwell_seconds {
                return Action::None;
            }
        }
        self.last_decrease_at = Some(now);
        self.record_send(target, temp_c, now);
        Action::Set { rpm: target }
    }

    /// Forget send history so the next tick re-sends. Used after the controller
    /// reports it released (lease lapse, sleep). A runtime that is already
    /// [`Phase::Released`] stays released.
    pub fn reset_send_state(&mut self) {
        self.last_sent_rpm = None;
        self.temp_at_last_send = None;
        self.last_decrease_at = None;
        self.last_send_at = None;
        if self.phase == Phase::Released {
            return;
        }
        self.phase = Phase::Controlling;
    }

    fn record_send(&mut self, rpm: f64, temp_c: f64, now: f64) {
        self.last_sent_rpm = Some(rpm);
        self.temp_at_last_send = Some(temp_c);
        self.last_send_at = Some(now);
    }
}
