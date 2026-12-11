//! Saved settings.
//!
//! The Linux applet kept its choices in `~/.config/powerctl/` as one file per knob and
//! re-applied them from a user service at logon and after resume.
//!
//! Here the machine-wide choices (the platform profile, the energy performance
//! preference and the CPU power limits) live in one JSON file under
//! `%ProgramData%\OtterPower\settings.json`. They belong to the machine rather than to a
//! person: the helper service runs as LocalSystem and applies them at boot and after a
//! resume, before anybody has logged on.
//!
//! The one genuinely per-person choice, what the tray icon shows, is kept separately in
//! `%LOCALAPPDATA%\OtterPower\panel.json` so that the unprivileged applet can own it.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::model::{BoostMode, Epp, PowerLimits, Profile};

/// What the panel shows on the tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelText {
    Off,
    CpuTemp,
    PackagePower,
    Both,
}

impl Default for PanelText {
    fn default() -> Self {
        PanelText::Off
    }
}

impl PanelText {
    /// Where the per-person choices live.
    pub fn path() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join(crate::APP_DIR).join("panel.json")
    }

    /// Read the choice, falling back to "off".
    pub fn load() -> PanelText {
        let Ok(text) = fs::read_to_string(PanelText::path()) else {
            return PanelText::default();
        };
        #[derive(Deserialize)]
        struct Wrapper {
            #[serde(default)]
            panel_text: Option<PanelText>,
        }
        serde_json::from_str::<Wrapper>(&text)
            .ok()
            .and_then(|wrapper| wrapper.panel_text)
            .unwrap_or_default()
    }

    /// Remember the choice.
    pub fn save(&self) -> std::io::Result<()> {
        let path = PanelText::path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        #[derive(Serialize)]
        struct Wrapper {
            panel_text: PanelText,
        }
        let text = serde_json::to_string_pretty(&Wrapper {
            panel_text: *self,
        })
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(path, text)
    }
}

/// The saved machine-wide choices. Every field is optional so a partially configured
/// machine still loads, and so the Linux behaviour of "only re-apply what was explicitly
/// chosen" is preserved.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Settings {
    pub profile: Option<Profile>,
    pub epp: Option<Epp>,
    pub limits: Option<PowerLimits>,
    /// How eagerly the processor uses its boost.
    ///
    /// This is the mode the boost goes back to when it is switched on again,
    /// so it is remembered even while the burst is off.
    pub boost_mode: Option<BoostMode>,
}

impl Settings {
    /// Where the settings file lives.
    ///
    /// The helper service writes it as LocalSystem, so it has to live somewhere the
    /// unprivileged applet does not need to touch.
    pub fn path() -> PathBuf {
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
            .unwrap_or_else(std::env::temp_dir);
        base.join(crate::APP_DIR).join("settings.json")
    }

    /// Load the settings, returning defaults if the file is missing or unreadable.
    pub fn load() -> Settings {
        let Ok(text) = fs::read_to_string(Settings::path()) else {
            return Settings::default();
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    /// Write the settings, creating the folder if needed.
    pub fn save(&self) -> std::io::Result<()> {
        let path = Settings::path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(path, text)
    }
}
