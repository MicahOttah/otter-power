//! The request/response protocol spoken over the named pipe.
//!
//! One JSON request per connection, one JSON response back. The UI process is
//! unprivileged; the helper service does everything that needs Administrator rights.

use serde::{Deserialize, Serialize};

use crate::model::{BoostMode, Epp, PowerLimits, Profile, Snapshot};
use crate::settings::PanelText;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    /// Liveness check.
    Ping,
    /// Everything the panel displays.
    ///
    /// `gpu` asks for the GPU's readings as well. They are not read unless
    /// they are wanted: the card spends most of its time asleep, and waking
    /// it up for readings nobody looks at is what stops it sleeping.
    ///
    /// `force` asks for the GPU's readings even when the driver says the
    /// card is asleep. It is what the panel's own refresh button does: the
    /// user has asked for the readings, so the card is woken up for them.
    Snapshot {
        #[serde(default)]
        gpu: bool,
        #[serde(default)]
        force: bool,
    },
    /// Which backends are usable on this machine.
    Capabilities,
    /// Switch the Dell platform profile.
    SetProfile { profile: Profile },
    /// Set the CPU energy performance preference.
    SetEpp { epp: Epp },
    /// Set the sustained power limit and burst window.
    SetPowerLimits { limits: PowerLimits },
    /// Set how eagerly the processor uses its boost.
    SetBoostMode { mode: BoostMode },
    /// Lock the GPU graphics clock. `None` clears the lock.
    SetGpuClock { mhz: Option<u32> },
    /// Set the GPU power limit in watts. `None` restores the default.
    SetGpuPowerLimit { watts: Option<u32> },
    /// Choose what the tray icon shows.
    SetPanelText { mode: PanelText },
    /// Re-apply the saved settings (used at logon and after resume).
    Reapply,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    Pong,
    Snapshot(Box<Snapshot>),
    Capabilities(Box<Capabilities>),
    Ok,
    Error { message: String },
}

impl Response {
    pub fn error(message: impl Into<String>) -> Response {
        Response::Error {
            message: message.into(),
        }
    }
}

/// What this machine can actually do, so the panel can grey out what is unavailable.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Capabilities {
    /// The Dell BIOS `ThermalManagement` attribute is readable and writable.
    pub platform_profile: bool,
    /// The CPU power backend is usable (IPF client API or XTU).
    pub cpu_limits: bool,
    /// Which backend answered for the CPU limits.
    pub cpu_backend: Option<String>,
    /// EPP is settable.
    pub epp: bool,
    /// The processor's turbo boost can be switched off, and its mode chosen,
    /// through the power scheme.
    pub boost: bool,
    /// GPU clock locking via `nvidia-smi -lgc` works.
    pub gpu_clock_lock: bool,
    /// `nvidia-smi -pl` is accepted.
    pub gpu_power_limit: bool,
    /// Fan RPM is readable.
    pub fan_rpm: bool,
    /// DIMM temperature is readable.
    pub dimm_temp: bool,
    /// CPU package temperature is readable.
    pub cpu_temp: bool,
    /// The currently installed IPF client proxy DLL, if it was found.
    pub ipf_proxy: Option<String>,
    /// The currently installed XTU service, if it was found.
    pub xtu: Option<String>,
    /// Free-form notes for the panel.
    pub notes: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every boost mode has to survive the trip over the pipe, or a mode
    /// could not be chosen at all.
    #[test]
    fn a_boost_mode_request_survives_the_trip_over_the_pipe() {
        for mode in BoostMode::ALL {
            let text = serde_json::to_string(&Request::SetBoostMode { mode }).unwrap();
            match serde_json::from_str::<Request>(&text).unwrap() {
                Request::SetBoostMode { mode: back } => assert_eq!(back, mode),
                other => panic!("the wrong request came back: {other:?}"),
            }
        }
    }

    /// The mode the machine is in has to survive the trip over the pipe as
    /// well, or the panel could not show it.
    #[test]
    fn the_boost_mode_survives_the_trip_over_the_pipe() {
        for mode in BoostMode::ALL {
            let snapshot = Snapshot {
                boost_mode: Some(mode),
                ..Snapshot::default()
            };
            let text = serde_json::to_string(&Response::Snapshot(Box::new(snapshot))).unwrap();
            match serde_json::from_str::<Response>(&text).unwrap() {
                Response::Snapshot(snapshot) => assert_eq!(snapshot.boost_mode, Some(mode)),
                other => panic!("the wrong response came back: {other:?}"),
            }
        }
    }
}
