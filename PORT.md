# Porting Telemetry to Rust

This branch is a slice, not a rewrite. `main` is unchanged. The Swift app, the
root helper, and the widget stay where they are. The one behavior ported here
is the fan-curve control loop: piecewise-linear RPM, sanitizing a curve, and
the hybrid-auto state machine that decides when to send a target, hold, or
hand the fan back to automatic control.

That loop is the product. It is pure (time in, action out), it already has a
full XCTest suite, and it does not need IOKit, XPC, or a Mac. The Rust tests
are that suite, translated assertion for assertion.

## What runs today

```sh
cargo test
```

from the repository root. The workspace member is `rust/telemetry-curve`
(`telemetry-curve`). No native dependencies. `cargo test` does not build the
Swift package and does not need the `.build-release` tree.

| Swift | Rust |
| --- | --- |
| `FanCurve.swift` `CurvePoint`, `HybridAutoConfig`, `FanCurve.sanitized` | `curve.rs` |
| `CurveMath.targetRPM` | `target_rpm` |
| `CurveRuntime.step` / `resetSendState` | `CurveRuntime::step` / `reset_send_state` |
| `CurveTests.swift` | `rust/telemetry-curve/tests/curve.rs` |

Time is an `f64` second count. The Swift tests use
`Date(timeIntervalSinceReferenceDate:)`, which is the same number. Sensor
identity is the `SensorId` enum so a later sampler can bind a curve without
changing this type. UUID preset identity, JSON persistence, and the menu-bar
copy are not in this slice.

The port matches the Swift implementation, including the sanitize gaps in
`REVIEW.md` (dropping the hot end of a curve longer than eight points, and
appending the pad point without sorting again). Do not treat this crate as a
fix for those. Change Swift and Rust together, and extend both test files, when
those are closed.

## What is not ported

Roughly in the order a continuation should take them. Each row is a crate-sized
piece. None of them belong in `telemetry-curve`.

### 1. SMC codecs (`telemetry-smc-codec`)

`Packages/TelemetryCore/Sources/SMCKit/SMCTypes.swift` (`SMCDecode`, four-character
keys, the `flt ` / `sp78` / `fpe2` / `ui*` codecs). `SMCKitTests.swift` is the
spec: 80-byte `SMCParamStruct` layout, `"FNum" = 0x464E756D`, little-endian
`flt `, big-endian integers, signed `sp78`, `fpe2`. This is portable and should
be the next slice. Do not pull IOKit into it.

### 2. SMC client (`telemetry-smc`, macOS only)

`SMCClient.swift` and `FanControl.swift`. `IOServiceOpen` on `AppleSMC`,
selector 2, the 80-byte struct. Reads are unprivileged; writes need root.
Measured behavior on MacBookPro17,1 that the port has to keep
(`docs/hardware-notes.md`):

- mode changes land about 150 ms late, so an immediate read-back looks like a rejection
- `F%dTg` writes are ignored while the fan is automatic, so mode and target are one pair
- there is no `Ftst` key on that machine; the unlock path must tolerate a missing key
- firmware does not clamp RPM; the caller clamps to `[F%dMn, F%dMx]`
- sleep and reboot drop forced mode

`FanControl.setTargetRPM` and `restoreAutomatic` are the dangerous functions.
Port them behind a trait the curve runtime can call, and keep the rollback
(`weTookControl`, prior target) tested with a fake SMC before any real write.

### 3. HID temperatures (`telemetry-hid`, macOS only)

`HIDSensorReader.swift` via the private `IOHIDEventSystemClient` (usage page
`0xff00`, usage 5). `isLiveTemperature` drops `tcal` and `gas gauge`. The app
polls this path only (`SensorEngine.swift`); `smcspike` also reads SMC `T*`
keys and falls back to them. A Rust sampler should do both, with the spike's
fallback, and should not use the daemon's "any `T*` key" filter (see the
review).

### 4. Virtual sensors and history

`VirtualSensors.swift`: CPU hottest (`pACC` / `eACC`), SOC average (`SOC MTR`),
system hottest. Small and pure once readings exist.

`HistoryStore.swift`: 1 Hz hot tier (1 hour), 30 s long tier keeping the window
max (24 hours), then min/max bucket downsample for charts. Pure. Watch the
integer division at `HistoryStore.swift:81`.

### 5. Helper safety state machine (`telemetry-helper-logic`, then a macOS daemon)

`DaemonFanController.swift`, `HelperTool.swift`, `PowerMonitor.swift`,
`HelperProtocol.swift`. The protocol is fan-only on purpose (the comment names
CVE-2025-21606). Port the lease, the watchdog thresholds (95 °C override,
100 °C or three blind ticks release), and the single-fan state as a pure
machine with tests before reimplementing XPC.

The macOS daemon still has to:

- listen on `com.jamesbailey.telemetry.helper.xpc`
- require the peer to be `com.jamesbailey.telemetry` signed by the same team
- restore on the last connection drop, on sleep, and on SIGTERM / SIGINT / SIGHUP / SIGQUIT
- exit about 60 s after it is idle and fans are back on automatic

`SMAppService` embedding (binary in `Contents/MacOS`, plist in
`Contents/Library/LaunchDaemons`) stays a packaging step. A Rust daemon does
not remove the need for the app and the daemon to share one signing identity.

### 6. App and widget

SwiftUI in `App/` and `Widget/`, plus `HelperClient`, preset JSON, and the
widget snapshot in the app-group container. Leave the UI in Swift until the
helper protocol has a Rust server and a Swift (or Rust) client that pass the
same handshake. The design rules live in `App/Design/DesignTokens.swift`:
temperature is cyan, fan speed is magenta, glow is off in light mode.

`TemperatureUnit.swift` is a few pure functions and can land in the curve crate
or a tiny `telemetry-units` module whenever the UI is ready. It is not on the
safety path.

## Explicitly out of the crate

Do not commit these into the Rust tree or as crate files:

- `.build-release/` (tracked Xcode products, module caches, dSYMs; hundreds of megabytes)
- `Telemetry-0.1.0.zip`
- `target/` (gitignored)

The curve crate is source only. Hardware access stays behind the traits above
so `cargo test` for this slice keeps passing on Linux.

## Suggested order

1. SMC codecs, driven by `SMCKitTests.swift`.
2. Fake-SMC tests for `setTargetRPM` / `restoreAutomatic` (pair write, async mode, missing `Ftst`, failed rollback).
3. Virtual sensors and history downsampling.
4. Helper lease and watchdog as a pure machine, with the review items fixed in both languages.
5. macOS daemon and XPC only after 2 and 4 are green.
6. UI last.

## License

MIT. The Rust crate is the same license as the rest of the repository
(`LICENSE`, Copyright 2026 James Bailey).
