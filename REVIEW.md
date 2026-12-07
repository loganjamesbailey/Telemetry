# Review

Read against the Swift sources on this branch. Severities are `critical`,
`high`, `medium`, and `low`. Line numbers refer to the current files. The Rust
slice in `rust/telemetry-curve` reproduces the curve loop; it does not close
these items.

## high — Helper/DaemonFanController.swift:214

The watchdog builds its key list once, from every SMC key that starts with `T`
and whose value at that moment is in `(0, 110)`.

```214:223:Helper/DaemonFanController.swift
            watchdogTemperatureKeys = keys.filter { key in
                guard key.hasPrefix("T"), let (type, bytes) = try? smc.readBytes(key) else { return false }
                let value: Float?
                switch type {
                case SMCDataType.flt: value = SMCDecode.float(bytes)
                case SMCDataType.sp78: value = SMCDecode.sp78(bytes)
                default: value = nil
                }
                guard let v = value else { return false }
                return v > 0 && v < 110
            }
```

A die sensor that is already at or above 110 °C when forcing starts is left
out for the rest of the session. Later ticks only read this list
(`DaemonFanController.swift:247`). The reference machine has 111 `T*` keys
(`docs/hardware-notes.md`). Cooler keys still in range keep `hottest > 0`, so
the three-tick blind release at `DaemonFanController.swift:258` does not run,
and the 95 °C / 100 °C overrides never see the sensor that was already
critical. The HID reader drops calibration names and out-of-range samples on
purpose (`Packages/TelemetryCore/Sources/HIDSensors/HIDSensorReader.swift:16`,
`HIDSensorReader.swift:63`). The daemon does not.

## high — Helper/DaemonFanController.swift:78

A failed `setTargetRPM` disarms the lease and the watchdog without a verified
hand-back:

```73:78:Helper/DaemonFanController.swift
                lastError = "\(error)"
                Self.log.error("setTargetRPM failed: \(String(describing: error), privacy: .public)")
                // setTargetRPM rolls back its own partial state; make sure our
                // bookkeeping agrees with the hardware.
                transitionToIdle(reason: "setTargetRPM failed", restore: false)
```

`transitionToIdle(..., restore: false)` cancels the lease timer and stops the
watchdog (`DaemonFanController.swift:196`). The rollback it relies on is
best-effort `try?` inside `FanControl.setTargetRPM`
(`Packages/TelemetryCore/Sources/SMCKit/FanControl.swift:243`). If those writes
fail, the daemon is idle — no lease, no watchdog — while the fan can still be
forced until sleep or reboot. The comment on `FanControl.swift:105` says a
thrown error has already undone its writes; the `try?` calls do not check that.

## high — Packages/TelemetryCore/Sources/TelemetryShared/FanCurve.swift:77

After sorting by temperature ascending, sanitizing keeps the first eight
points and drops the rest:

```73:80:Packages/TelemetryCore/Sources/TelemetryShared/FanCurve.swift
        copy.points = copy.points
            .map { CurvePoint(tempC: min(max($0.tempC, 0), 120),
                              rpm: min(max($0.rpm, minRPM), maxRPM)) }
            .sorted { $0.tempC < $1.tempC }
        if copy.points.count > 8 { copy.points = Array(copy.points.prefix(8)) }
        while copy.points.count < 2 {
            copy.points.append(CurvePoint(tempC: 90, rpm: maxRPM))
        }
```

The dropped points are the hot end. Above the new last point,
`CurveMath.targetRPM` holds that mid-curve RPM (`FanCurve.swift:101`).
`FanControlStore.apply` is what runs `sanitized`
(`App/Stores/FanControlStore.swift:186`). The editor refuses a ninth point
(`App/Dashboard/CurveEditorView.swift:265`), but presets are whatever JSON
decoded (`App/Stores/PresetStore.swift:66`). A nine-point preset loses its top
step the moment the curve is applied.

The same loop appends the pad point `(90 °C, maxRPM)` after the sort and does
not sort again (`FanCurve.swift:78`). One stored point above 90 °C leaves an
unsorted array. `targetRPM` assumes sorted points (`FanCurve.swift:97`), so
temperatures between those two points take the wrong segment.

## medium — Packages/TelemetryCore/Sources/TelemetryShared/FanCurve.swift:83

`sanitized` documents that hybrid thresholds sit below the first curve point
(`FanCurve.swift:68`). The body only clamps release into `0...110` and raises
reacquire to at least release + 2 °C. Reacquire has no upper bound, and neither
threshold is compared to `points[0]`.

```83:88:Packages/TelemetryCore/Sources/TelemetryShared/FanCurve.swift
        if var hybrid = copy.hybridAuto {
            hybrid.releaseBelowC = min(max(hybrid.releaseBelowC, 0), 110)
            hybrid.reacquireAboveC = max(hybrid.reacquireAboveC, hybrid.releaseBelowC + 2)
            hybrid.releaseDelaySeconds = max(5, hybrid.releaseDelaySeconds)
            copy.hybridAuto = hybrid
        }
```

Release is checked before the RPM update (`FanCurve.swift:179`). A release
threshold above the first point starts the hand-back timer while the curve
still commands a raised target. After the delay the fan is given back to
macOS even though the curve the user applied still wants forced airflow.

## medium — Helper/DaemonFanController.swift:155

Forced state is one fan, not a map:

```152:155:Helper/DaemonFanController.swift
    private func armLease(fan: Int, targetRPM: Double, seconds: Int) {
        let capped = min(max(seconds, 1), HelperConstants.maxLeaseSeconds)
        let deadline = Date().addingTimeInterval(TimeInterval(capped))
        state = .forced(fan: fan, targetRPM: targetRPM, leaseDeadline: deadline)
```

A second `setTargetRPM` replaces the lease and the fan index the 95 °C
override uses (`DaemonFanController.swift:279`) without releasing the previous
fan. `releaseToAuto` ignores `fanIndex` and restores every fan
(`Helper/HelperTool.swift:113`). The shipping UI only drives fan 0
(`App/Stores/FanControlStore.swift:267`) and the reference machine has one fan,
so this is latent for any other client of the protocol.

## medium — Packages/TelemetryCore/Sources/SMCKit/FanControl.swift:201

`fansStillForced` trusts a failed fan-count read as "one fan":

```200:202:Packages/TelemetryCore/Sources/SMCKit/FanControl.swift
    public func fansStillForced() -> [Int] {
        let count = (try? fanCount()) ?? 1
        return (0..<count).filter { !isUnderSystemControl(fan: $0) }
```

On a multi-fan machine a failed `FNum` read verifies only fan 0. `restoreAutomatic`
can then report success (`DaemonFanController.swift:184` only flags fans this
function returns) while another fan is still forced. A failed mode read fails
closed for the fan it did inspect (`FanControl.swift:195` returns false, so the
fan counts as stuck). The count fallback fails open for every fan past 0.

## medium — App/Engine/SensorEngine.swift:91

The app's sampler never reads SMC temperature keys. Temperatures come only
from HID, and only when `isLiveTemperature` is true:

```91:93:App/Engine/SensorEngine.swift
        if let hid {
            var seen: [String: Int] = [:]
            for r in hid.readAll() where r.isLiveTemperature {
```

`smcspike` falls back to SMC `T*` keys when HID is empty
(`Packages/TelemetryCore/Sources/smcspike/main.swift:107`). The app does not.
If the HID route is missing, curve input stays nil and
`FanControlStore.curveTick` releases after three blind ticks
(`App/Stores/FanControlStore.swift:227`), which is the safe fan outcome, but
the menu bar and the daemon watchdog are then looking at different sets. The
watchdog uses raw SMC `T*` keys (finding above). The curve uses filtered HID.
A constant SMC key in the 95–110 °C band can pin the fan at max while the UI
shows a normal die temperature.

HID itself drops any sample at or above 110 °C (`HIDSensorReader.swift:63`),
which is the same ceiling as the garbage filter. A single sensor that steps
from under 100 °C to 110 °C or more between 1 Hz polls disappears from
`VirtualSensors.systemHottest`, so the app-side 100 °C release
(`FanControlStore.swift:237`) does not see it.

## low — Packages/TelemetryCore/Sources/TelemetryShared/Models.swift:55

`FanReading.isUnderSystemControl` returns true when `modeRaw` is nil:

```54:56:Packages/TelemetryCore/Sources/TelemetryShared/Models.swift
    public var isUnderSystemControl: Bool {
        guard let modeRaw else { return true }
        return modeRaw != 1
```

`FanControl.isUnderSystemControl` returns false when the mode read fails
(`FanControl.swift:195`). The menu-bar model fails open. The daemon fails
closed. An unreadable mode key can be shown as automatic while the helper
still treats the fan as forced.

## low — App/Stores/HistoryStore.swift:81

Downsampling divides integers before converting to `Double`:

```81:81:App/Stores/HistoryStore.swift
        let bucketSize = Int((Double(visible.count) / Double(maxPoints / 2)).rounded(.up))
```

`maxPoints` of 0 or 1 makes the divisor 0. The default argument is 500, so the
charts do not hit it. The same function is the one a history port should test
first.

## low — App/Stores/FanControlStore.swift:75

On helper disconnect the store marks the UI automatic and stops keepalive, and
does not stop the curve timer:

```75:80:App/Stores/FanControlStore.swift
            if self.mode != .systemAuto {
                self.mode = .systemAuto
                self.lastResult = "Helper connection lost — fans returned to automatic"
            }
            self.stopKeepalive()
```

`curveTick` returns immediately because the mode is no longer `.curve`
(`FanControlStore.swift:220`). The timer still fires until the next `apply`.
The daemon's invalidation handler does restore
(`Helper/HelperTool.swift:74`). This is a leaked timer, not a stuck fan.

`apply` also sanitizes curves with `minRPM: 0` rather than the fan's `F0Mn`
(`FanControlStore.swift:186`). The daemon clamps the write. The runtime's
50 RPM deadband is computed on the pre-clamp target.
