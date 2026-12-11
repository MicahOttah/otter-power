//! Intel IPF and Intel XTU discovery.
//!
//! The Precision 7670 already runs Intel's Innovation Platform Framework stack
//! (`ipfsvc` plus the `dptftcs` telemetry service) and that stack carries exactly the
//! primitives the Linux applet used: `SET_RAPL_POWER_LIMIT`,
//! `SET_RAPL_POWER_LIMIT_TIME_WINDOW`, `SET_POWER_CTL` (the EPP) and `SET_TURBO_RATIO`.
//!
//! The IPF shell CLI cannot be used here: the service is started without client
//! support, so every `ipf_uf.exe client` call fails with "Unable to connect to
//! server", and restarting it with client support would take Intel DTT down.
//!
//! The way in is the undocumented IPF Client API COM object exported by
//! `ClientApiProxy.dll`. This module finds that DLL; the actual protocol work lives in
//! [`crate::ipf_client`].

use std::path::{Path, PathBuf};

/// Where the IPF binaries were found.
#[derive(Debug, Clone, Default)]
pub struct IpfLocation {
    /// The IPF client proxy DLL.
    pub client_proxy: Option<PathBuf>,
    /// The IPF core proxy DLL.
    pub core_proxy: Option<PathBuf>,
    /// The driver store folder holding them.
    #[allow(dead_code)]
    pub driver_store: Option<PathBuf>,
    /// Intel XTU's install folder, if XTU is installed.
    pub xtu: Option<PathBuf>,
    /// Intel XTU's managed client folder, where `XtuCoreClient.dll` lives.
    #[allow(dead_code)]
    pub xtu_client: Option<PathBuf>,
}

/// Find the IPF client API DLL and Intel XTU.
///
/// The path is discovered rather than hardcoded so the app keeps working if the
/// driver package version changes.
pub fn locate() -> IpfLocation {
    let xtu = find_xtu();
    IpfLocation {
        client_proxy: find_in_driver_store("ClientApiProxy.dll"),
        core_proxy: find_in_driver_store("CoreApiProxy.dll"),
        driver_store: driver_store_folder(),
        xtu_client: xtu.as_ref().map(|root| root.join("Client")),
        xtu,
    }
}

/// The `ipf_cpu.inf_*` folder in the driver store.
fn driver_store_folder() -> Option<PathBuf> {
    let root = Path::new(r"C:\Windows\System32\DriverStore\FileRepository");
    let mut best: Option<PathBuf> = None;
    for entry in std::fs::read_dir(root).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("ipf_cpu.inf_amd64_") {
            continue;
        }
        // Prefer the folder that actually contains the client proxy.
        if entry.path().join("ClientApiProxy.dll").is_file() {
            return Some(entry.path());
        }
        best = Some(entry.path());
    }
    best
}

/// Find a file inside the IPF driver store folder.
fn find_in_driver_store(file: &str) -> Option<PathBuf> {
    let folder = driver_store_folder()?;
    let path = folder.join(file);
    if path.is_file() {
        Some(path)
    } else {
        None
    }
}

/// Find Intel XTU, if it is installed.
///
/// XTU 7 installs to `Intel(R) Extreme Tuning Utility`; older builds used a
/// different folder name, so those are tried too.
fn find_xtu() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    for key in ["ProgramFiles", "ProgramW6432"] {
        if let Ok(root) = std::env::var(key) {
            candidates.push(
                PathBuf::from(&root)
                    .join("Intel")
                    .join("Intel(R) Extreme Tuning Utility"),
            );
            candidates.push(PathBuf::from(&root).join("Intel").join("XTU"));
            candidates.push(
                PathBuf::from(&root)
                    .join("Intel")
                    .join("Extreme Tuning Utility"),
            );
        }
    }
    for candidate in candidates {
        // The managed client is what the helper loads, so look for that.
        if candidate.join("Client").join("XtuCoreClient.dll").is_file() {
            return Some(candidate);
        }
    }
    None
}
