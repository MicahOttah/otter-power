//! The CPU energy performance preference, through the Windows power plan.
//!
//! On Linux the applet wrote `energy_performance_preference` on every core. Windows
//! has no per-core file, but the processor subgroup of the active power scheme has
//! a "Processor energy performance preference policy" setting (`PERFEPP`) which is
//! expressed as a percentage: 0 means "as little energy saving as possible", 100
//! means "as much as possible".
//!
//! The setting lives in the active scheme, so it applies machine wide, exactly
//! like the Linux applet did.

use otter_core::model::Epp;

use crate::powrprof;

/// "Processor energy performance preference policy".
const PERFEPP: &str = "36687f9e-e3a5-4dbf-b1dc-15eb381c6863";

/// Read the current preference.
pub fn read() -> Result<Epp, String> {
    let percent = read_percent()?;
    Ok(Epp::from_windows_percent(percent))
}

/// The raw percentage Windows has stored, 0 to 100.
pub fn read_percent() -> Result<u32, String> {
    let percent = match powrprof::read(PERFEPP)? {
        Some(percent) => percent,
        None => {
            return Err("the energy performance preference is not set on this scheme".to_string())
        }
    };
    Ok(percent.min(100))
}

/// Write the preference, for both mains and battery.
pub fn write(epp: Epp) -> Result<(), String> {
    powrprof::write(PERFEPP, epp.windows_percent())
}
