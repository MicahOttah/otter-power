//! The domain model. Mirrors the semantics of the Linux plasmoid, with the Windows
//! equivalents of each knob.

use serde::{Deserialize, Serialize};

/// Dell platform / thermal profile.
///
/// The Linux applet talks to `/sys/firmware/acpi/platform_profile` and sees
/// `cool` / `quiet` / `balanced` / `performance`. On Windows the same four policies
/// are the Dell BIOS `ThermalManagement` attribute, whose values are named differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Profile {
    Cool,
    Quiet,
    Balanced,
    Performance,
}

impl Profile {
    pub const ALL: [Profile; 4] = [
        Profile::Cool,
        Profile::Quiet,
        Profile::Balanced,
        Profile::Performance,
    ];

    /// The value written to the Dell BIOS `ThermalManagement` attribute.
    pub fn bios_value(self) -> &'static str {
        match self {
            Profile::Cool => "Cool",
            Profile::Quiet => "Quiet",
            Profile::Balanced => "Optimized",
            Profile::Performance => "UltraPerformance",
        }
    }

    /// The value Dell Optimizer's own command line expects.
    ///
    /// The BIOS attribute calls the top profile `UltraPerformance`; Dell's
    /// command line calls the same profile `Ultra`.
    pub fn optimizer_value(self) -> &'static str {
        match self {
            Profile::Cool => "Cool",
            Profile::Quiet => "Quiet",
            Profile::Balanced => "Optimized",
            Profile::Performance => "Ultra",
        }
    }

    /// Parse the value read back from the BIOS.
    ///
    /// The firmware calls the top profile `UltraPerformance`, but Dell's own
    /// command line calls the same profile `Ultra`, and which of the two comes
    /// back depends on which route set it.
    pub fn from_bios_value(value: &str) -> Option<Profile> {
        match value {
            "Cool" => Some(Profile::Cool),
            "Quiet" => Some(Profile::Quiet),
            "Optimized" => Some(Profile::Balanced),
            "UltraPerformance" | "Ultra" => Some(Profile::Performance),
            _ => None,
        }
    }

    /// The name the Linux applet used, kept for parity with the original presets.
    pub fn linux_name(self) -> &'static str {
        match self {
            Profile::Cool => "cool",
            Profile::Quiet => "quiet",
            Profile::Balanced => "balanced",
            Profile::Performance => "performance",
        }
    }

    /// Human label for the UI.
    pub fn label(self) -> &'static str {
        match self {
            Profile::Cool => "Cool",
            Profile::Quiet => "Quiet",
            Profile::Balanced => "Optimized",
            Profile::Performance => "Ultra Performance",
        }
    }

    /// The GPU power ceiling this profile imposes on the 7670.
    ///
    /// Measured on this machine on 2026-12-08, by changing the profile through
    /// the firmware and reading the limit the driver enforced with the card
    /// under load (`nvidia-smi -q -d POWER`, *Current Power Limit*). The card's
    /// own maximum is 125 W.
    ///
    /// The Linux applet had to look this up, because there the limit could not
    /// be read; the numbers it used were 55 / 55 / 110 / 122 W.
    pub fn gpu_ceiling_watts(self) -> u32 {
        match self {
            Profile::Cool | Profile::Quiet => 55,
            Profile::Balanced => 90,
            Profile::Performance => 102,
        }
    }
}

/// CPU Energy Performance Preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Epp {
    Performance,
    BalancePerformance,
    BalancePower,
    Power,
}

impl Epp {
    pub const ALL: [Epp; 4] = [
        Epp::Performance,
        Epp::BalancePerformance,
        Epp::BalancePower,
        Epp::Power,
    ];

    /// The value the Linux applet wrote to `energy_performance_preference`.
    pub fn linux_name(self) -> &'static str {
        match self {
            Epp::Performance => "performance",
            Epp::BalancePerformance => "balance_performance",
            Epp::BalancePower => "balance_power",
            Epp::Power => "power",
        }
    }

    pub fn from_linux_name(value: &str) -> Option<Epp> {
        match value {
            "performance" => Some(Epp::Performance),
            "balance_performance" => Some(Epp::BalancePerformance),
            "balance_power" => Some(Epp::BalancePower),
            "power" => Some(Epp::Power),
            _ => None,
        }
    }

    /// The Windows "Processor energy performance preference policy" percentage.
    ///
    /// Linux' `intel_pstate` driver writes the Intel HWP energy performance
    /// preference byte: `0x00` performance, `0x40` balance performance, `0x80`
    /// balance power and `0xff` power. Windows exposes the same knob as a
    /// percentage of energy saving, so the byte becomes a percentage of 255.
    pub fn windows_percent(self) -> u32 {
        match self {
            Epp::Performance => 0,
            Epp::BalancePerformance => 25,
            Epp::BalancePower => 50,
            Epp::Power => 100,
        }
    }

    /// The nearest preference for a percentage read back from Windows.
    pub fn from_windows_percent(percent: u32) -> Epp {
        const POINTS: [(u32, Epp); 4] = [
            (0, Epp::Performance),
            (25, Epp::BalancePerformance),
            (50, Epp::BalancePower),
            (100, Epp::Power),
        ];
        POINTS
            .iter()
            .min_by_key(|(value, _)| percent.abs_diff(*value))
            .map(|(_, epp)| *epp)
            .unwrap_or(Epp::BalancePower)
    }

    pub fn label(self) -> &'static str {
        match self {
            Epp::Performance => "Performance",
            Epp::BalancePerformance => "Balance performance",
            Epp::BalancePower => "Balance power",
            Epp::Power => "Power",
        }
    }
}

/// CPU sustained power limit (PL1) and burst window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerLimits {
    /// Sustained package power limit, in watts.
    pub pl1_watts: u32,
    /// Time window for the sustained limit, in seconds.
    pub window_s: u32,
    /// False when the processor's boost is switched off.
    ///
    /// The Linux applet had no such choice, so a settings file written before
    /// this one has no field for it: the burst was on then, and it is on by
    /// default now.
    #[serde(default = "burst_on")]
    pub burst: bool,
}

/// The burst is on unless the file says otherwise.
fn burst_on() -> bool {
    true
}

impl PowerLimits {
    /// The limits the Linux applet offered.
    pub const PL1_CHOICES: [u32; 4] = [55, 65, 75, 80];
    /// The burst windows the Linux applet offered.
    pub const WINDOW_CHOICES: [u32; 3] = [10, 28, 56];

    pub const DEFAULT: PowerLimits = PowerLimits {
        pl1_watts: 55,
        window_s: 28,
        burst: true,
    };
}

/// How eagerly the processor uses its turbo boost.
///
/// This is the "Processor performance boost mode" setting of the Windows power
/// scheme. The Linux applet could only switch the boost off; Windows offers
/// seven modes, from the boost being switched off to the processor using it
/// as eagerly as it can.
///
/// The value 0 switches the boost off, which is what the applet's own burst
/// switch does. The modes that say "efficient" keep the efficiency cores
/// quiet, and the ones that say "at guaranteed" only let the processor boost
/// while it is below its guaranteed clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BoostMode {
    /// The boost is switched off: the processor stays at the sustained limit.
    Disabled,
    /// The boost may be used.
    Enabled,
    /// The boost is used as eagerly as the power allows.
    Aggressive,
    /// The boost may be used, and the efficiency cores are left alone.
    EfficientEnabled,
    /// The boost is used as eagerly as the power allows, and the efficiency
    /// cores are left alone.
    EfficientAggressive,
    /// The boost is used as eagerly as the power allows, but only while the
    /// processor is below its guaranteed clock.
    AggressiveAtGuaranteed,
    /// The boost is used as eagerly as the power allows, but only while the
    /// processor is below its guaranteed clock, and the efficiency cores are
    /// left alone.
    EfficientAggressiveAtGuaranteed,
}

impl BoostMode {
    /// Every mode, in the order Windows lists them.
    pub const ALL: [BoostMode; 7] = [
        BoostMode::Disabled,
        BoostMode::Enabled,
        BoostMode::Aggressive,
        BoostMode::EfficientEnabled,
        BoostMode::EfficientAggressive,
        BoostMode::AggressiveAtGuaranteed,
        BoostMode::EfficientAggressiveAtGuaranteed,
    ];

    /// The modes that leave the boost on.
    ///
    /// The applet offers these; switching the boost off is the burst switch's
    /// own business, so that there is one place to do it.
    pub const ON: [BoostMode; 6] = [
        BoostMode::Enabled,
        BoostMode::Aggressive,
        BoostMode::EfficientEnabled,
        BoostMode::EfficientAggressive,
        BoostMode::AggressiveAtGuaranteed,
        BoostMode::EfficientAggressiveAtGuaranteed,
    ];

    /// The mode the machine is found in, and the one the burst goes back to.
    pub const DEFAULT: BoostMode = BoostMode::Aggressive;

    /// The value the power scheme carries.
    pub fn value(self) -> u32 {
        match self {
            BoostMode::Disabled => 0,
            BoostMode::Enabled => 1,
            BoostMode::Aggressive => 2,
            BoostMode::EfficientEnabled => 3,
            BoostMode::EfficientAggressive => 4,
            BoostMode::AggressiveAtGuaranteed => 5,
            BoostMode::EfficientAggressiveAtGuaranteed => 6,
        }
    }

    /// The mode a value of the setting stands for.
    ///
    /// `None` for a value that is not one of the seven, which Windows has not
    /// been known to write but might in time.
    pub fn from_value(value: u32) -> Option<BoostMode> {
        BoostMode::ALL.iter().copied().find(|mode| mode.value() == value)
    }

    /// True when the boost is on in this mode.
    pub fn is_on(self) -> bool {
        self != BoostMode::Disabled
    }

    /// The short name on the chip.
    ///
    /// The names are shortened because seven of them have to fit on one card.
    /// The full name is shown beside the title of the card, so that the
    /// shortened ones can still be told apart.
    pub fn label(self) -> &'static str {
        match self {
            BoostMode::Disabled => "Off",
            BoostMode::Enabled => "Enabled",
            BoostMode::Aggressive => "Aggressive",
            BoostMode::EfficientEnabled => "Efficient",
            BoostMode::EfficientAggressive => "Efficient+",
            BoostMode::AggressiveAtGuaranteed => "Guaranteed",
            BoostMode::EfficientAggressiveAtGuaranteed => "Eff. guar.",
        }
    }

    /// The full name, as Windows calls it.
    pub fn full_name(self) -> &'static str {
        match self {
            BoostMode::Disabled => "Disabled",
            BoostMode::Enabled => "Enabled",
            BoostMode::Aggressive => "Aggressive",
            BoostMode::EfficientEnabled => "Efficient Enabled",
            BoostMode::EfficientAggressive => "Efficient Aggressive",
            BoostMode::AggressiveAtGuaranteed => "Aggressive At Guaranteed",
            BoostMode::EfficientAggressiveAtGuaranteed => "Efficient Aggressive At Guaranteed",
        }
    }
}

/// Warning thresholds in degrees C. Amber is a warning, red is serious.
/// Same numbers as the Linux applet.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct TemperatureLimits {
    pub cpu_amber: f32,
    pub cpu_red: f32,
    pub gpu_amber: f32,
    pub gpu_red: f32,
    pub nvme_amber: f32,
    pub nvme_red: f32,
    pub dimm_amber: f32,
    pub dimm_red: f32,
}

impl Default for TemperatureLimits {
    fn default() -> Self {
        TemperatureLimits {
            cpu_amber: 90.0,
            cpu_red: 97.0,
            gpu_amber: 85.0,
            gpu_red: 92.0,
            nvme_amber: 70.0,
            nvme_red: 80.0,
            dimm_amber: 55.0,
            dimm_red: 70.0,
        }
    }
}

/// Temperatures, in degrees C. `None` means "not available on this machine".
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Temperatures {
    pub cpu: Option<f32>,
    pub gpu: Option<f32>,
    pub nvme: Option<f32>,
    pub dimm: Option<f32>,
}

/// GPU state as reported by `nvidia-smi`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GpuState {
    pub present: bool,
    /// True when the dGPU is runtime-suspended and must not be woken.
    pub asleep: bool,
    pub name: Option<String>,
    pub temp_c: Option<f32>,
    pub power_w: Option<f32>,
    pub util_pct: Option<f32>,
    pub vram_used_mib: Option<u32>,
    pub vram_total_mib: Option<u32>,
    pub power_limit_w: Option<u32>,
    pub power_limit_max_w: Option<u32>,
    pub max_clock_mhz: Option<u32>,
    pub locked_clock_mhz: Option<u32>,
}

/// Where the machine is getting its power from.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PowerSource {
    /// True when the firmware is running the machine from mains.
    pub on_mains: bool,
    /// "Discharging", "Charging", "AC" or "Unknown".
    pub battery_status: Option<String>,
    /// Battery flow in watts, as a magnitude; the panel shows the direction
    /// with an arrow.
    pub battery_w: Option<f32>,
    pub charge_pct: Option<u32>,
    /// Human readable list of live inputs, e.g. "DC jack".
    pub inputs: Vec<String>,
    /// The adapter's rated output, in watts.
    ///
    /// Windows does not expose this anywhere standard, so it comes from the
    /// machine's own firmware through one of Dell's WMI methods. It is `None`
    /// when the firmware does not answer.
    pub adapter_watts: Option<u32>,
}

/// Everything the panel shows in one refresh.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub profile: Option<Profile>,
    pub epp: Option<Epp>,
    pub limits: Option<PowerLimits>,
    /// How eagerly the processor uses its boost.
    pub boost_mode: Option<BoostMode>,
    pub temps: Temperatures,
    pub gpu: GpuState,
    pub power: PowerSource,
    pub package_watts: Option<f32>,
    pub max_clock_mhz: Option<u32>,
    pub throttle_events: Option<u64>,
    pub fan_rpm: Vec<u32>,
    /// True when the CPU power backend (IPF or XTU) is usable on this machine.
    pub cpu_control_available: bool,
    /// Notes about anything the backend could not do, shown in the panel.
    pub notes: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A settings file written before the burst switch existed has no field
    /// for it, and the burst was on then.
    #[test]
    fn limits_written_before_the_burst_switch_still_burst() {
        let limits: PowerLimits =
            serde_json::from_str(r#"{"pl1_watts":55,"window_s":28}"#).unwrap();
        assert_eq!(limits.pl1_watts, 55);
        assert_eq!(limits.window_s, 28);
        assert!(limits.burst);
    }

    /// A file that does say the burst is off is honoured.
    #[test]
    fn limits_that_say_the_burst_is_off_are_honoured() {
        let limits: PowerLimits =
            serde_json::from_str(r#"{"pl1_watts":55,"window_s":28,"burst":false}"#).unwrap();
        assert!(!limits.burst);
    }

    /// Every mode has to survive the round trip through the power scheme's
    /// own number, or a mode could not be read back after it was written.
    #[test]
    fn every_boost_mode_survives_the_round_trip() {
        for mode in BoostMode::ALL {
            assert_eq!(BoostMode::from_value(mode.value()), Some(mode));
        }
    }

    /// The numbers Windows uses are the ones the modes carry.
    #[test]
    fn the_boost_modes_carry_the_numbers_windows_uses() {
        assert_eq!(BoostMode::Disabled.value(), 0);
        assert_eq!(BoostMode::Enabled.value(), 1);
        assert_eq!(BoostMode::Aggressive.value(), 2);
        assert_eq!(BoostMode::EfficientEnabled.value(), 3);
        assert_eq!(BoostMode::EfficientAggressive.value(), 4);
        assert_eq!(BoostMode::AggressiveAtGuaranteed.value(), 5);
        assert_eq!(BoostMode::EfficientAggressiveAtGuaranteed.value(), 6);
    }

    /// A number Windows has not written before is not a mode.
    #[test]
    fn an_unknown_boost_mode_is_not_one_of_ours() {
        assert_eq!(BoostMode::from_value(7), None);
        assert_eq!(BoostMode::from_value(99), None);
    }

    /// Only the first mode has the boost off.
    #[test]
    fn only_the_first_boost_mode_has_the_boost_off() {
        assert!(!BoostMode::Disabled.is_on());
        for mode in BoostMode::ON {
            assert!(mode.is_on());
        }
    }

    /// Two modes must not end up with the same chip label, or one of them
    /// could not be picked out.
    #[test]
    fn the_boost_mode_labels_are_all_different() {
        for (index, mode) in BoostMode::ALL.iter().enumerate() {
            for other in &BoostMode::ALL[index + 1..] {
                assert_ne!(mode.label(), other.label());
            }
        }
    }
}
