//! Direct translation of `Packages/TelemetryCore/Tests/TelemetryCoreTests/CurveTests.swift`.

use telemetry_curve::{
    target_rpm, Action, CurvePoint, CurveRuntime, FanCurve, HybridAutoConfig, Phase, SensorId,
};

fn points() -> Vec<CurvePoint> {
    vec![
        CurvePoint::new(50.0, 1200.0),
        CurvePoint::new(70.0, 3000.0),
        CurvePoint::new(90.0, 7199.0),
    ]
}

fn make_curve(hybrid: Option<HybridAutoConfig>) -> FanCurve {
    FanCurve::new(
        "test",
        SensorId::Virtual("CPU Hottest".to_string()),
        points(),
        3.0,
        8.0,
        hybrid,
    )
}

#[test]
fn interpolation_ends_and_midpoints() {
    let points = points();
    assert_eq!(target_rpm(&points, 30.0), 1200.0);
    assert_eq!(target_rpm(&points, 50.0), 1200.0);
    assert_eq!(target_rpm(&points, 60.0), 2100.0);
    assert_eq!(target_rpm(&points, 70.0), 3000.0);
    assert_eq!(target_rpm(&points, 80.0), 5099.5);
    assert_eq!(target_rpm(&points, 95.0), 7199.0);
}

#[test]
fn duplicate_temperature_steps() {
    let dup = [CurvePoint::new(60.0, 2000.0), CurvePoint::new(60.0, 4000.0)];
    assert_eq!(target_rpm(&dup, 60.0), 2000.0);
    assert_eq!(target_rpm(&dup, 60.5), 4000.0);
}

#[test]
fn sanitize_sorts_clamps_and_bounds() {
    let mut curve = make_curve(None);
    curve.points = vec![
        CurvePoint::new(90.0, 20000.0),
        CurvePoint::new(40.0, 100.0),
        CurvePoint::new(-5.0, 3000.0),
    ];
    let sanitized = curve.sanitized(1199.0, 7199.0);
    let temps: Vec<f64> = sanitized.points.iter().map(|p| p.temp_c).collect();
    assert_eq!(temps, vec![0.0, 40.0, 90.0]);
    assert_eq!(sanitized.points[0].rpm, 3000.0);
    assert_eq!(sanitized.points[1].rpm, 1199.0);
    assert_eq!(sanitized.points[2].rpm, 7199.0);
}

#[test]
fn sanitize_enforces_hybrid_gap() {
    let mut curve = make_curve(Some(HybridAutoConfig::new(55.0, 55.0, 30.0)));
    curve = curve.sanitized(1199.0, 7199.0);
    assert_eq!(curve.hybrid_auto.map(|h| h.reacquire_above_c), Some(57.0));
}

#[test]
fn first_tick_always_sends() {
    let mut runtime = CurveRuntime::new(make_curve(None));
    assert_eq!(runtime.step(60.0, 0.0), Action::Set { rpm: 2100.0 });
}

#[test]
fn small_delta_suppressed() {
    let mut runtime = CurveRuntime::new(make_curve(None));
    assert_eq!(runtime.step(60.0, 0.0), Action::Set { rpm: 2100.0 });
    // 60.4 °C → 2136 RPM: delta 36 < 50.
    assert_eq!(runtime.step(60.4, 5.0), Action::None);
}

#[test]
fn spin_up_is_prompt() {
    let mut runtime = CurveRuntime::new(make_curve(None));
    let _ = runtime.step(60.0, 0.0);
    assert_eq!(runtime.step(75.0, 3.0), Action::Set { rpm: 4049.75 });
}

#[test]
fn send_interval_floor_applies_even_to_increases() {
    let mut runtime = CurveRuntime::new(make_curve(None));
    let _ = runtime.step(60.0, 0.0);
    assert_eq!(runtime.step(75.0, 1.0), Action::None);
    assert_eq!(runtime.step(75.0, 2.5), Action::Set { rpm: 4049.75 });
}

#[test]
fn spin_down_requires_hysteresis_and_dwell() {
    let mut runtime = CurveRuntime::new(make_curve(None));
    let _ = runtime.step(75.0, 0.0);
    assert_eq!(runtime.step(73.0, 10.0), Action::None);
    assert_eq!(runtime.step(65.0, 12.0), Action::Set { rpm: 2550.0 });
    assert_eq!(runtime.step(55.0, 15.0), Action::None);
    assert_eq!(runtime.step(55.0, 21.0), Action::Set { rpm: 1650.0 });
}

#[test]
fn ping_pong_at_knee_suppressed() {
    let mut runtime = CurveRuntime::new(make_curve(None));
    let _ = runtime.step(70.0, 0.0);
    for (i, temp) in [69.0, 71.0, 69.5, 70.5, 69.0].into_iter().enumerate() {
        assert_eq!(
            runtime.step(temp, 3.0 + (i as f64) * 3.0),
            Action::None,
            "temp {temp}"
        );
    }
    assert_eq!(runtime.step(72.0, 30.0), Action::Set { rpm: 3419.9 });
}

fn hybrid_curve() -> FanCurve {
    make_curve(Some(HybridAutoConfig::new(45.0, 55.0, 30.0)))
}

#[test]
fn hybrid_releases_after_sustained_cool() {
    let mut runtime = CurveRuntime::new(hybrid_curve());
    let _ = runtime.step(60.0, 0.0);
    assert_eq!(runtime.step(40.0, 10.0), Action::Set { rpm: 1200.0 });
    assert_eq!(runtime.step(40.0, 25.0), Action::None);
    assert_eq!(runtime.step(40.0, 41.0), Action::Release);
    assert_eq!(runtime.phase(), Phase::Released);
}

#[test]
fn hybrid_blip_resets_release_timer() {
    let mut runtime = CurveRuntime::new(hybrid_curve());
    let _ = runtime.step(60.0, 0.0);
    assert_eq!(runtime.step(40.0, 10.0), Action::Set { rpm: 1200.0 });
    let _ = runtime.step(50.0, 20.0);
    assert_eq!(runtime.step(40.0, 45.0), Action::None);
    assert_eq!(runtime.step(40.0, 80.0), Action::Release);
}

#[test]
fn hybrid_reacquires() {
    let mut runtime = CurveRuntime::new(hybrid_curve());
    let _ = runtime.step(60.0, 0.0);
    let _ = runtime.step(40.0, 10.0);
    let _ = runtime.step(40.0, 50.0);
    assert_eq!(runtime.phase(), Phase::Released);
    assert_eq!(runtime.step(50.0, 60.0), Action::None);
    assert_eq!(runtime.step(56.0, 70.0), Action::Set { rpm: 1740.0 });
    assert_eq!(runtime.phase(), Phase::Controlling);
}

#[test]
fn reset_send_state_resends() {
    let mut runtime = CurveRuntime::new(make_curve(None));
    let _ = runtime.step(60.0, 0.0);
    assert_eq!(runtime.step(60.0, 5.0), Action::None);
    runtime.reset_send_state();
    assert_eq!(runtime.step(60.0, 10.0), Action::Set { rpm: 2100.0 });
}
