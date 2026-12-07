//! Fan-curve evaluation and the hybrid-auto control loop.
//!
//! Faithful port of `Packages/TelemetryCore/Sources/TelemetryShared/FanCurve.swift`.
//! Time is a second count on an arbitrary clock (`f64`), the same instants the
//! Swift tests build with `Date(timeIntervalSinceReferenceDate:)`.

mod curve;

pub use curve::{
    target_rpm, Action, CurvePoint, CurveRuntime, FanCurve, HybridAutoConfig, Phase, SensorId,
};
