//! NVIDIA GPU control through `nvidia-smi`.
//!
//! The Precision 7670 has an RTX A4500 Laptop GPU. As on Linux, the *power limit*
//! is not settable on this part (`Requested Power Limit: N/A`), so the useful lever is
//! the graphics clock lock, which the driver does accept. The limit the card is
//! running under can be read, though, and the panel shows it.

use otter_core::model::GpuState;

use crate::util;

/// Where `nvidia-smi` lives.
const NVIDIA_SMI: &str = r"C:\Windows\System32\nvidia-smi.exe";

/// Whether the NVIDIA driver's command line is installed.
///
/// This says nothing about the card itself, and asks the driver nothing: it
/// is a look at the disk, so the card is not woken up.
pub fn installed() -> bool {
    std::path::Path::new(NVIDIA_SMI).exists()
}

/// Query the current GPU state.
pub fn query() -> Result<GpuState, String> {
    let output = util::run(
        NVIDIA_SMI,
        &[
            "--query-gpu=name,temperature.gpu,power.draw,utilization.gpu,memory.used,memory.total,power.limit,power.default_limit,power.max_limit,clocks.max.graphics,clocks.gr",
            "--format=csv,noheader,nounits",
        ],
    )?;
    if !output.ok() {
        return Err(format!("nvidia-smi failed: {}", output.stderr.trim()));
    }
    let line = output
        .stdout
        .lines()
        .find(|l| !l.trim().is_empty())
        .ok_or_else(|| "nvidia-smi returned nothing".to_string())?;

    let fields: Vec<&str> = line.split(',').map(str::trim).collect();
    if fields.len() < 11 {
        return Err(format!("unexpected nvidia-smi output: {line}"));
    }

    let mut state = GpuState {
        present: true,
        name: Some(fields[0].to_string()),
        ..GpuState::default()
    };
    state.temp_c = number(fields[1]);
    state.power_w = number(fields[2]);
    state.util_pct = number(fields[3]);
    state.vram_used_mib = number(fields[4]).map(|v| v as u32);
    state.vram_total_mib = number(fields[5]).map(|v| v as u32);
    // The power limit the card is running under.
    //
    // `--query-gpu=power.limit` reads `[N/A]` on this part, so the long form is
    // asked instead: the driver prints the limit it is enforcing there. The
    // default limit is the fallback, because it is what the card runs at when
    // nothing has changed it.
    state.power_limit_w = current_power_limit()
        .or_else(|| number(fields[6]).map(|v| v as u32))
        .or_else(|| number(fields[7]).map(|v| v as u32));
    state.power_limit_max_w = number(fields[8]).map(|v| v as u32);
    state.max_clock_mhz = number(fields[9]).map(|v| v as u32);
    state.locked_clock_mhz = number(fields[10]).map(|v| v as u32);

    // On this part the driver occasionally reports a nonsense power draw right
    // after the GPU wakes up: 751 W on a card whose limit is 125 W. Anything
    // far above the card's own limit is not a reading.
    if let (Some(draw), Some(max)) = (state.power_w, state.power_limit_max_w) {
        if draw > (max as f32) * 2.0 {
            state.power_w = None;
        }
    }

    Ok(state)
}

/// The power limit the driver is enforcing right now.
///
/// `nvidia-smi --query-gpu=power.limit` reads `[N/A]` on this part, but the
/// long form prints the limit the card is actually running under as "Current
/// Power Limit". The name appears twice (once for the card and once for the
/// module, which is always `N/A`), so the first number that parses is the one
/// that belongs to the card.
fn current_power_limit() -> Option<u32> {
    let output = util::run(NVIDIA_SMI, &["-q", "-d", "POWER"]).ok()?;
    if !output.ok() {
        return None;
    }
    for line in output.stdout.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("Current Power Limit") else {
            continue;
        };
        let Some(value) = rest.trim_start().strip_prefix(':') else {
            continue;
        };
        let Some(number) = value.trim().split_whitespace().next() else {
            continue;
        };
        let Ok(watts) = number.parse::<f32>() else {
            continue;
        };
        return Some(watts.round() as u32);
    }
    None
}

/// The graphics clocks the driver is willing to lock to, in MHz.
pub fn supported_clocks() -> Result<Vec<u32>, String> {
    let output = util::run(NVIDIA_SMI, &["-q", "-d", "SUPPORTED_CLOCKS"])?;
    if !output.ok() {
        return Err(format!("nvidia-smi failed: {}", output.stderr.trim()));
    }
    let mut clocks = Vec::new();
    for line in output.stdout.lines() {
        let trimmed = line.trim();
        // The driver prints a tree: "Memory : 7001 MHz" followed by indented
        // "Graphics : 1620 MHz" lines.
        let Some(rest) = trimmed.strip_prefix("Graphics") else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(value) = rest.strip_prefix(':') else {
            continue;
        };
        let value = value.trim();
        let Some(mhz) = value.strip_suffix(" MHz") else {
            continue;
        };
        if let Ok(mhz) = mhz.trim().parse::<u32>() {
            clocks.push(mhz);
        }
    }
    clocks.sort_unstable();
    clocks.dedup();
    Ok(clocks)
}

/// Lock the graphics clock to a specific frequency.
pub fn lock_clock(mhz: u32) -> Result<(), String> {
    let output = util::run(NVIDIA_SMI, &["-lgc", &mhz.to_string()])?;
    if !output.ok() {
        return Err(format!(
            "locking the graphics clock to {mhz} MHz failed: {}",
            output.stderr.trim()
        ));
    }
    Ok(())
}

/// Clear the graphics clock lock.
pub fn reset_clock() -> Result<(), String> {
    let output = util::run(NVIDIA_SMI, &["-rgc"])?;
    if !output.ok() {
        return Err(format!(
            "clearing the graphics clock lock failed: {}",
            output.stderr.trim()
        ));
    }
    Ok(())
}

/// Set the GPU power limit in watts.
pub fn set_power_limit(watts: u32) -> Result<(), String> {
    let output = util::run(NVIDIA_SMI, &["-pl", &watts.to_string()])?;
    if !output.ok() {
        return Err(format!(
            "setting the GPU power limit to {watts} W failed: {}",
            output.stderr.trim()
        ));
    }
    Ok(())
}

/// Restore the GPU's default power limit.
pub fn reset_power_limit() -> Result<(), String> {
    let output = util::run(NVIDIA_SMI, &["-rp"])?;
    if !output.ok() {
        return Err(format!(
            "restoring the GPU power limit failed: {}",
            output.stderr.trim()
        ));
    }
    Ok(())
}

/// Parse a numeric field, ignoring the driver's `[N/A]` markers.
fn number(field: &str) -> Option<f32> {
    let trimmed = field.trim();
    if trimmed.is_empty() || trimmed.starts_with('[') {
        return None;
    }
    trimmed.parse::<f32>().ok()
}
