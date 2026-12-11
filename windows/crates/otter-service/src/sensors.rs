//! Processor, storage and thermal sensors.
//!
//! What this machine exposes:
//!
//! * CPU name, core count and clock: `Win32_Processor`.
//! * Performance limit flags (the throttle indicator):
//!   `Win32_PerfFormattedData_Counters_ProcessorInformation`.
//! * NVMe temperature: `Get-StorageReliabilityCounter`.
//! * CPU package temperature: **not** available through any standard Windows
//!   interface on this machine: the ACPI thermal-zone driver reports "Not supported"
//!   and there are no thermal zone instances at all. It needs the Intel IPF stack,
//!   see [`crate::ipf`].

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::util;
use crate::wmi::Value;
/// How long a cached NVMe reading stays fresh.
const NVME_CACHE: Duration = Duration::from_secs(15);

static NVME_CACHE_STATE: Mutex<Option<(Instant, Option<f32>)>> = Mutex::new(None);

/// Processor facts.
#[derive(Debug, Clone, Default)]
pub struct Processor {
    pub name: String,
    pub cores: u32,
    pub logical: u32,
    pub max_clock_mhz: u32,
    pub current_clock_mhz: u32,
    /// Bit field of the performance limit reasons; zero means no throttling.
    pub limit_flags: u32,
    /// Percentage of the nominal clock the processor is running at.
    pub performance_pct: f32,
}

impl Processor {
    /// Human readable throttle explanation.
    pub fn throttle_reason(&self) -> Option<&'static str> {
        // Bit 0: power limit (PL1/PL2 or the platform limit).
        // Bit 1: thermal limit.
        // Bit 2: domain limit.
        // Bit 3: reliability limit.
        match self.limit_flags {
            0 => None,
            flags if flags & 0x1 != 0 => Some("power limit"),
            flags if flags & 0x2 != 0 => Some("thermal limit"),
            flags if flags & 0x4 != 0 => Some("domain limit"),
            flags if flags & 0x8 != 0 => Some("reliability limit"),
            _ => Some("limited"),
        }
    }
}

/// Read the processor counters.
pub fn processor() -> Processor {
    let mut info = Processor::default();
    let Ok(wmi) = crate::wmi::Wmi::connect(r"root\cimv2") else {
        return info;
    };

    if let Ok(rows) = wmi.query(
        "SELECT Name, NumberOfCores, NumberOfLogicalProcessors, MaxClockSpeed, CurrentClockSpeed FROM Win32_Processor",
        &[
            "Name",
            "NumberOfCores",
            "NumberOfLogicalProcessors",
            "MaxClockSpeed",
            "CurrentClockSpeed",
        ],
    ) {
        if let Some(row) = rows.first() {
            info.name = row
                .get("Name")
                .and_then(Value::as_text)
                .unwrap_or("")
                .to_string();
            info.cores = row
                .get("NumberOfCores")
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as u32;
            info.logical = row
                .get("NumberOfLogicalProcessors")
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as u32;
            info.max_clock_mhz = row
                .get("MaxClockSpeed")
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as u32;
            info.current_clock_mhz = row
                .get("CurrentClockSpeed")
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as u32;
        }
    }

    if let Ok(rows) = wmi.query(
        "SELECT PerformanceLimitFlags, PercentProcessorPerformance FROM Win32_PerfFormattedData_Counters_ProcessorInformation",
        &["PerformanceLimitFlags", "PercentProcessorPerformance"],
    ) {
        // The first instance is the total; per-core instances follow.
        if let Some(row) = rows.first() {
            info.limit_flags = row
                .get("PerformanceLimitFlags")
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as u32;
            info.performance_pct = row
                .get("PercentProcessorPerformance")
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as f32;
        }
    }

    info
}

/// The temperature of the hottest NVMe drive, in degrees C.
pub fn nvme_temperature() -> Option<f32> {
    let mut cache = NVME_CACHE_STATE.lock().ok()?;
    if let Some((when, value)) = cache.as_ref() {
        if when.elapsed() < NVME_CACHE {
            return *value;
        }
    }

    let script = "$ErrorActionPreference = 'SilentlyContinue'\n\
$values = @()\n\
$values += Get-PhysicalDisk | Get-StorageReliabilityCounter | \
ForEach-Object { $_.Temperature } | Where-Object { $_ -ne $null }\n\
$values += Get-CimInstance -Namespace 'root\\Microsoft\\Windows\\Storage' \
-ClassName MSFT_StorageReliabilityCounter | \
ForEach-Object { $_.Temperature } | Where-Object { $_ -ne $null }\n\
if ($values) { ($values | Measure-Object -Maximum).Maximum }";
    let value = util::powershell(script)
        .ok()
        .filter(|output| output.ok())
        .and_then(|output| output.stdout.trim().parse::<f32>().ok())
        // The counter is an unsigned number of degrees; anything silly is not a
        // reading.
        .filter(|value| *value > 0.0 && *value < 150.0);

    *cache = Some((Instant::now(), value));
    value
}
