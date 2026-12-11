//! Battery and mains information.
//!
//! `root\wmi\BatteryStatus` carries the live numbers (voltage, charge and discharge
//! rates, remaining capacity) and `Win32_Battery` carries the summary. The charge and
//! discharge rates are powers in milliwatts. The USB-C PD ratings the Linux applet
//! read from `ucsi-source-psy-*` have no Windows equivalent, so the panel shows the
//! AC state instead.

use otter_core::model::PowerSource;

use crate::wmi::Value;

/// Read the power source.
pub fn read() -> PowerSource {
    let mut source = PowerSource::default();

    if let Ok(wmi) = crate::wmi::Wmi::connect(r"root\wmi") {
        if let Ok(rows) = wmi.query(
            "SELECT * FROM BatteryStatus",
            &[
                "PowerOnline",
                "Charging",
                "Discharging",
                "ChargeRate",
                "DischargeRate",
                "RemainingCapacity",
            ],
        ) {
            if let Some(row) = rows.first() {
                source.on_mains = row
                    .get("PowerOnline")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let charging = row.get("Charging").and_then(Value::as_bool).unwrap_or(false);
                let discharging = row
                    .get("Discharging")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                source.battery_status = Some(
                    match (source.on_mains, charging, discharging) {
                        (true, true, _) => "Charging",
                        (true, false, _) => "AC",
                        (false, _, true) => "Discharging",
                        _ => "Unknown",
                    }
                    .to_string(),
                );

                // `ChargeRate` and `DischargeRate` are the power the battery is
                // moving, in milliwatts. They are not currents: multiplying them
                // by the voltage again gives a number many times too large, which
                // is how the panel came to claim that the machine was drawing
                // fifteen hundred watts from a battery that cannot do that.
                //
                // The reading was checked against the battery itself: the
                // remaining capacity fell by 1328 mWh in ninety seconds, which
                // is 53 W, and the reported rate was 56.8 W.
                let rate = if charging {
                    row.get("ChargeRate").and_then(Value::as_f64)
                } else if discharging {
                    row.get("DischargeRate").and_then(Value::as_f64)
                } else {
                    None
                };
                if let Some(rate) = rate {
                    let watts = rate / 1000.0;
                    // A battery of this size cannot deliver hundreds of watts,
                    // so a reading that says it can is not a reading.
                    if (0.0..=250.0).contains(&watts) {
                        source.battery_w = Some(watts as f32);
                    }
                }
            }
        }
    }

    if let Ok(wmi) = crate::wmi::Wmi::connect(r"root\cimv2") {
        if let Ok(rows) = wmi.query(
            "SELECT EstimatedChargeRemaining, BatteryStatus FROM Win32_Battery",
            &["EstimatedChargeRemaining", "BatteryStatus"],
        ) {
            if let Some(row) = rows.first() {
                source.charge_pct = row
                    .get("EstimatedChargeRemaining")
                    .and_then(Value::as_f64)
                    .map(|v| v as u32);
                // Win32_Battery reports 2 when running on mains.
                if row.get("BatteryStatus").and_then(Value::as_f64) == Some(2.0) {
                    source.on_mains = true;
                }
            }
        }
    }

    source.inputs = vec![if source.on_mains {
        "AC".to_string()
    } else {
        "Battery".to_string()
    }];
    source
}
