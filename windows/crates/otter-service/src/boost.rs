//! The processor's turbo boost, through the Windows power plan.
//!
//! The processor subgroup of the active power scheme carries a "Processor
//! performance boost mode" setting. Its value 0 switches the boost off; the
//! other values leave it on, and say how eagerly the processor uses it.
//!
//! This is the Windows equivalent of switching the burst off in the Linux
//! applet: with the boost disabled the processor stays at the sustained
//! limit instead of running above it for a short while.

use otter_core::model::BoostMode;

use crate::powrprof;

/// "Processor performance boost mode".
const PERF_BOOST_MODE: &str = "be337238-0d82-4146-a960-4f3749d470c7";

/// How eagerly the processor uses its boost.
///
/// `Ok(None)` means the scheme does not carry the setting at all, or carries
/// a value that is not one of the seven Windows has.
pub fn mode() -> Result<Option<BoostMode>, String> {
    Ok(raw()?.and_then(BoostMode::from_value))
}

/// Whether the processor's boost is on.
///
/// A scheme that does not carry the setting at all leaves the processor
/// boosting, which is what Windows asks it to do by default.
pub fn is_on(mode: Option<BoostMode>) -> bool {
    mode.is_none_or(|mode| mode.is_on())
}

/// The raw value of the setting, as it applies on mains.
///
/// `Ok(None)` means the scheme does not carry the setting at all, in which
/// case the processor behaves as Windows asks it to by default, which is with
/// the boost on.
pub fn raw() -> Result<Option<u32>, String> {
    powrprof::read(PERF_BOOST_MODE)
}

/// Set how eagerly the processor uses its boost.
///
/// Writing the mode also switches the boost on, because every mode but the
/// first one leaves it on.
pub fn write_mode(mode: BoostMode) -> Result<(), String> {
    let current = raw()?;
    let Some(target) = target_for(mode, current) else {
        return Ok(());
    };
    powrprof::write(PERF_BOOST_MODE, target)
}

/// The value to write, or `None` when nothing needs writing.
///
/// `current` is what the scheme says now: `None` when the scheme does not
/// carry the setting at all.
fn target_for(mode: BoostMode, current: Option<u32>) -> Option<u32> {
    let target = mode.value();
    match current {
        // The machine is already in the mode that was asked for.
        Some(value) if value == target => None,
        // The scheme does not carry the setting, so the mode is written
        // rather than left to whatever Windows happens to do.
        _ => Some(target),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Switching the boost off has to write the value that switches it off.
    #[test]
    fn switching_the_boost_off_writes_zero() {
        assert_eq!(
            target_for(BoostMode::Disabled, Some(BoostMode::Aggressive.value())),
            Some(0)
        );
        assert_eq!(target_for(BoostMode::Disabled, None), Some(0));
    }

    /// Every mode has to be written as the number Windows uses for it.
    #[test]
    fn every_mode_is_written_as_its_own_number() {
        for mode in BoostMode::ALL {
            // The machine is in some other mode at the moment.
            let other = BoostMode::ALL
                .iter()
                .find(|candidate| candidate.value() != mode.value())
                .expect("there is more than one mode");
            assert_eq!(
                target_for(mode, Some(other.value())),
                Some(mode.value())
            );
        }
    }

    /// A machine that is already in the wanted mode is left alone.
    #[test]
    fn a_machine_that_is_already_right_is_left_alone() {
        for mode in BoostMode::ALL {
            assert_eq!(target_for(mode, Some(mode.value())), None);
        }
    }

    /// A scheme that does not carry the setting is written to, because the
    /// mode that was asked for is not the one Windows would pick.
    #[test]
    fn a_scheme_without_the_setting_is_written_to() {
        for mode in BoostMode::ALL {
            assert_eq!(target_for(mode, None), Some(mode.value()));
        }
    }

    /// The reading has to agree with what the writing does.
    #[test]
    fn the_reading_agrees_with_the_writing() {
        assert!(!is_on(Some(BoostMode::Disabled)));
        assert!(is_on(Some(BoostMode::Aggressive)));
        // A scheme without the setting leaves the processor boosting.
        assert!(is_on(None));
    }
}
