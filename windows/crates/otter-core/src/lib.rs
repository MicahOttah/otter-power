//! Shared domain types, settings persistence and the pipe protocol.

pub mod model;
pub mod proto;
pub mod settings;

pub use model::{
    BoostMode, Epp, GpuState, PowerLimits, PowerSource, Profile, Snapshot, Temperatures,
};
pub use proto::{Request, Response};
pub use settings::Settings;

/// Name of the named pipe the privileged helper listens on.
pub const PIPE_NAME: &str = r"\\.\pipe\otter-power";

/// Folder under `%LOCALAPPDATA%` holding the saved settings.
pub const APP_DIR: &str = "OtterPower";
