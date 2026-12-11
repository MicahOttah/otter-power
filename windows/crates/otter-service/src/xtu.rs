//! Intel XTU control, through the `otter-xtu` helper.
//!
//! XTU's managed API is only shipped with the XTU install and needs to be loaded
//! from wherever XTU happens to live, so the service talks to it through a small
//! helper process that speaks one JSON object per line.
//!
//! The helper is started once and kept alive: loading XTU and opening the core
//! server takes long enough that doing it per request would be noticeable.
//!
//! Two back ends live behind the same helper:
//!
//! * the XTU tuning controls, which carry the sustained package power limit
//!   (PL1) and the burst window, the Windows equivalents of the Linux
//!   `intel-rapl-mmio` constraints; and
//! * raw model specific registers, which carry the package temperature and the
//!   RAPL energy counter, the equivalents of `coretemp` and `intel-rapl`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;

use otter_core::model::PowerLimits;

/// The XTU control that carries the sustained package power limit (PL1).
const CONTROL_PL1: u32 = 48;
/// The XTU control that carries the burst window.
const CONTROL_WINDOW: u32 = 66;
/// The XTU control that carries the short term package power limit (PL2).
const CONTROL_PL2: u32 = 47;

/// `MSR_PKG_ENERGY_STATUS`: the RAPL package energy counter.
const MSR_PACKAGE_ENERGY: u64 = 0x611;
/// `MSR_RAPL_POWER_UNIT`: the scale of the energy counters.
const MSR_RAPL_POWER_UNIT: u64 = 0x606;
/// `MSR_RAPL_POWER_LIMIT`: the package power limit register.
const MSR_RAPL_POWER_LIMIT: u64 = 0x610;

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct RawControl {
    id: u32,
    #[serde(default)]
    name: String,
    #[serde(default)]
    units: String,
    #[serde(default)]
    value: f64,
    #[serde(default)]
    min: f64,
    #[serde(default)]
    max: f64,
    #[serde(default)]
    enabled: bool,
    #[serde(default, rename = "readOnly")]
    read_only: bool,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct RawMonitor {
    id: u32,
    #[serde(default)]
    name: String,
    #[serde(default)]
    units: String,
    #[serde(default)]
    value: f64,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct RawSnapshot {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    controls: Vec<RawControl>,
    #[serde(default)]
    monitors: Vec<RawMonitor>,
    #[serde(default)]
    msrs: HashMap<String, String>,
    #[serde(default)]
    thermal: Option<RawThermal>,
    #[serde(default)]
    diag: Option<RawDiag>,
}

/// The package temperature, worked out by the helper.
///
/// The CPU reports the temperature as a margin from its own maximum, so both
/// the margin and the maximum are needed to get a reading in degrees.
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct RawThermal {
    #[serde(default)]
    tj_max: f64,
    #[serde(default)]
    package_temp: Option<f64>,
    #[serde(default)]
    margin: Option<f64>,
    /// True while the processor says it is throttling.
    #[serde(default)]
    throttling: Option<bool>,
    /// True once the processor has throttled at all. Sticky.
    #[serde(default)]
    throttle_log: Option<bool>,
}

/// What the helper says about the state of the XTU connection.
#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct RawDiag {
    #[serde(default, rename = "controlCount")]
    control_count: i64,
    #[serde(default, rename = "monitorCount")]
    monitor_count: i64,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    note: Option<String>,
}

/// What the panel can show about the CPU.
#[derive(Debug, Default, Clone)]
pub struct CpuState {
    /// The sustained limit and burst window, if XTU is there.
    pub limits: Option<PowerLimits>,
    /// The short term limit, if XTU is there.
    pub pl2_watts: Option<u32>,
    /// The package temperature, in degrees C.
    pub package_temp_c: Option<f32>,
    /// The package power draw, in watts.
    pub package_watts: Option<f32>,
    /// True when the CPU says it is thermally throttling.
    pub throttling: bool,
    /// How many times the CPU has started throttling since the service began.
    pub throttle_events: u64,
    /// Anything that went wrong while reading.
    pub notes: Vec<String>,
}

/// The helper process.
struct Helper {
    child: Child,
    stdin: ChildStdin,
    /// The lines the helper has sent, read by a thread of its own.
    answers: std::sync::mpsc::Receiver<String>,
    /// The thread that reads the helper's output.
    reader: Option<std::thread::JoinHandle<()>>,
    /// The last RAPL reading, so that the second one can give watts.
    last_energy: Option<(u64, std::time::Instant)>,
}

/// How long the helper is given to answer before it is written off.
const HELPER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// The helper is shared by every request, so it lives behind a lock.
static HELPER: Mutex<Option<Helper>> = Mutex::new(None);

/// One request at a time.
///
/// The helper speaks one line at a time, so two callers would otherwise read
/// each other's answers. The service reads the machine in the background while
/// the pipe answers a question, so the two do overlap.
static SERIAL: Mutex<()> = Mutex::new(());

/// When the helper was last dropped because its session came back empty.
///
/// The helper is dropped so that the next reading starts a fresh one, which
/// connects to a session that has finished starting. The drops are rate
/// limited, so that a machine whose XTU really has no controls does not spend
/// its time starting helpers.
static LAST_DROP: Mutex<Option<Instant>> = Mutex::new(None);

/// How long to wait between dropping a helper that came back empty.
const DROP_INTERVAL: Duration = Duration::from_secs(15);

/// Where the helper executable is.
fn helper_path() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("OTTER_XTU_HELPER") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("otter-xtu.exe"));
        }
    }
    if let Ok(program_files) = std::env::var("ProgramFiles") {
        candidates.push(
            PathBuf::from(program_files)
                .join("Otter Power")
                .join("otter-xtu.exe"),
        );
    }
    candidates.into_iter().find(|c| c.is_file())
}

/// Start the helper if it is not running yet.
fn ensure_helper() -> Result<(), String> {
    let mut guard = HELPER.lock().map_err(|_| "the XTU helper lock is poisoned")?;
    if guard.is_some() {
        return Ok(());
    }
    let path = helper_path().ok_or_else(|| {
        "the otter-xtu helper was not found next to the service".to_string()
    })?;
    let mut child = Command::new(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", path.display()))?;
    let stdin = child.stdin.take().ok_or("the helper has no stdin")?;
    let stdout = child.stdout.take().ok_or("the helper has no stdout")?;

    // The helper's output is read by a thread of its own, so that a helper
    // which stops answering cannot hold up the whole service.
    let (sender, answers) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        // The bytes are read by hand rather than with `lines()`, because that
        // one gives up on the whole answer when a single byte is not valid
        // UTF-8, and XTU's own strings carry characters that do not survive
        // the trip through the console code page.
        let mut stdout = BufReader::new(stdout);
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            match stdout.read_until(b'\n', &mut buffer) {
                Ok(0) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buffer).into_owned();
                    if sender.send(line).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    *guard = Some(Helper {
        child,
        stdin,
        answers,
        reader: Some(reader),
        last_energy: None,
    });
    Ok(())
}

/// Whether the helper's session has come back without the controls the panel
/// needs.
///
/// There are two ways for that to happen. XTU can say that it has no tuning
/// controls at all. Or it can answer without the controls that were asked
/// for, which is what a helper looks like when the XTU service has been
/// restarted underneath it: the session is still connected, but the list of
/// controls never reaches it.
fn session_is_stale(control_count: i64, limits_found: bool) -> bool {
    control_count == 0 || !limits_found
}

/// Whether the helper may be dropped again.
///
/// The drops are rate limited, so that a machine whose XTU really has no
/// controls does not spend its time starting helpers.
fn may_drop(last: Option<Instant>, now: Instant) -> bool {
    match last {
        None => true,
        Some(when) => now.duration_since(when) >= DROP_INTERVAL,
    }
}

/// Drop the helper so that the next call starts a fresh one.
fn drop_helper() {
    if let Ok(mut guard) = HELPER.lock() {
        if let Some(mut helper) = guard.take() {
            let _ = helper.stdin.write_all(b"quit\n");
            let _ = helper.stdin.flush();
            let _ = helper.child.kill();
            let _ = helper.child.wait();
            if let Some(reader) = helper.reader.take() {
                let _ = reader.join();
            }
        }
    }
}

/// Drop the helper when its session has come back without any controls.
///
/// XTU builds its list of controls while it is still starting up, and a
/// client that connects in the same moment is told that there are none, and
/// is not told otherwise. The same thing happens to a client that is still
/// connected to an XTU service that has been restarted underneath it. Neither
/// session recovers on its own, so the helper is dropped and started again,
/// and the new one connects to a session that has finished starting.
///
/// The drops are rate limited: a machine whose XTU has no controls at all
/// should not spend its time starting helpers.
fn heal_stale_session() {
    let mut last = LAST_DROP.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = Instant::now();
    if !may_drop(*last, now) {
        return;
    }
    *last = Some(now);
    drop_helper();
}

/// Send one command and read one JSON line back.
///
/// The helper is asked through a channel that a thread of its own fills, so
/// that a helper which has got stuck inside XTU cannot hold up the service.
fn request(command: &str) -> Result<RawSnapshot, String> {
    // The helper is a one line at a time conversation, so the requests are
    // taken one at a time.
    let _serialised = SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    ensure_helper()?;

    // The command goes out with the lock held, but the lock is let go again
    // before the answer is waited for, so that a stuck helper can be dropped.
    let written = {
        let mut guard = HELPER.lock().map_err(|_| "the XTU helper lock is poisoned")?;
        let helper = guard
            .as_mut()
            .ok_or_else(|| "the XTU helper is not running".to_string())?;
        helper
            .stdin
            .write_all(format!("{command}\n").as_bytes())
            .and_then(|_| helper.stdin.flush())
    };
    if let Err(e) = written {
        drop_helper();
        return Err(format!("could not talk to the XTU helper: {e}"));
    }

    let deadline = std::time::Instant::now() + HELPER_TIMEOUT;
    let line = loop {
        let answer = {
            let guard = HELPER.lock().map_err(|_| "the XTU helper lock is poisoned")?;
            let helper = guard
                .as_ref()
                .ok_or_else(|| "the XTU helper is not running".to_string())?;
            helper.answers.recv_timeout(std::time::Duration::from_millis(250))
        };
        match answer {
            Ok(line) => break line,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if std::time::Instant::now() >= deadline {
                    drop_helper();
                    return Err("the XTU helper stopped answering".to_string());
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                drop_helper();
                return Err("the XTU helper closed the connection".to_string());
            }
        }
    };

    match serde_json::from_str::<RawSnapshot>(line.trim()) {
        Ok(snapshot) => {
            if snapshot.ok {
                Ok(snapshot)
            } else {
                Err(snapshot
                    .error
                    .unwrap_or_else(|| "the XTU helper reported a failure".to_string()))
            }
        }
        Err(e) => Err(format!("could not read the XTU helper's answer: {e}")),
    }
}

/// Read everything the panel shows about the CPU.
pub fn read() -> Result<CpuState, String> {
    // The short form of the snapshot: only the three controls the panel needs
    // and the registers behind them. The full form walks every control and
    // every monitor, which takes seconds and is of no use here.
    let snapshot = request("quick")?;
    let mut state = CpuState::default();

    let mut pl1: Option<(u32, &str)> = None;
    let mut window: Option<(u32, &str)> = None;
    let mut pl2: Option<(u32, &str)> = None;

    for control in &snapshot.controls {
        // Match on the control id, but fall back to the name so that a future
        // XTU that renumbers the controls still works.
        if control.id == CONTROL_PL1 || control.name == "Turbo Boost Power Max" {
            pl1 = Some((control.value.round() as u32, &control.units));
        } else if control.id == CONTROL_WINDOW || control.name == "Turbo Boost Power Time Window" {
            window = Some((control.value.round() as u32, &control.units));
        } else if control.id == CONTROL_PL2 || control.name == "Turbo Boost Short Power Max" {
            pl2 = Some((control.value.round() as u32, &control.units));
        }
    }

    let msrs = msr_values(&snapshot);

    // The sustained limit is taken from the register rather than from XTU's
    // own report of it. XTU has been seen holding a proposed value that the
    // processor was not enforcing (the register said 85 W while XTU said
    // 77 W), and the register is what the processor actually obeys.
    let pl1_from_register = msrs.as_ref().and_then(pl1_from_msr);

    if let (Some((watts, units)), Some((seconds, _))) = (pl1, window) {
        if units == "W" {
            let watts = pl1_from_register.unwrap_or(watts);
            state.limits = Some(PowerLimits {
                pl1_watts: watts,
                window_s: seconds,
                // Whether the burst is on is a power scheme setting rather
                // than one of XTU's controls, so the service fills it in from
                // there.
                burst: true,
            });
        }
    }
    if let Some((watts, _)) = pl2 {
        state.pl2_watts = Some(watts);
    }

    if let Some(thermal) = &snapshot.thermal {
        if let Some(temp) = thermal.package_temp {
            // The register is read from whichever core the driver happens to be
            // on, so the reading jumps about, and it can jump a long way when
            // one core is much hotter than another. That is what the reading
            // is, so it is shown as it is.
            if (0.0..=150.0).contains(&temp) {
                state.package_temp_c = Some(temp as f32);
            }
        }
        // The processor's own thermal status bit says whether it is throttling
        // at this moment. XTU's "Thermal Throttling" monitor cannot be used
        // for this: it reads 1 on an idle machine.
        if let Some(throttling) = thermal.throttling {
            state.throttling = throttling;
        }
        if let Some(log) = thermal.throttle_log {
            state.throttle_events = count_throttle_event(log);
        }
    }

    if let Some(msrs) = &msrs {
        state.package_watts = package_watts(msrs);
    }

    // Say why the CPU part of the panel may be empty.
    //
    // The helper can come back without the controls the panel needs in two
    // ways: XTU says it has none at all, or it answers without the controls
    // that were asked for. The second one is what a helper looks like when the
    // XTU service has been restarted underneath it, and it is the one that
    // used to hide the CPU card without saying anything.
    let control_count = snapshot.diag.as_ref().map(|d| d.control_count).unwrap_or(-1);
    if session_is_stale(control_count, state.limits.is_some()) {
        let mode = snapshot.diag.as_ref().map(|d| d.mode.as_str()).unwrap_or("");
        if control_count == 0 {
            state.notes.push(
                snapshot
                    .diag
                    .as_ref()
                    .and_then(|d| d.note.clone())
                    .unwrap_or_else(|| "Intel XTU returned no tuning controls".to_string()),
            );
            if mode != "direct" {
                // The helper fell back to the XTU service because it could not
                // open the driver itself, and the service does not hand out
                // the tuning controls to a client that is not the one running
                // the session.
                state.notes.push(
                    "the XTU helper needs to run as the helper service (Administrator)".to_string(),
                );
            }
        } else {
            state.notes.push(
                "Intel XTU gave the helper none of the controls the panel needs; the helper is being started again"
                    .to_string(),
            );
        }
        heal_stale_session();
    }
    if let Some(error) = snapshot.msrs.get("error") {
        if !error.is_empty() {
            state.notes.push(format!("CPU registers unavailable: {error}"));
        }
    }

    Ok(state)
}

/// Set the sustained power limit and the burst window.
///
/// XTU refuses a proposal whose value is already in effect, so only the values
/// that really change are written. The limits are read back afterwards,
/// because a proposal that XTU accepts is not always a limit the processor
/// ends up enforcing, and because a refusal has to be reported rather than
/// quietly leaving the machine on the old setting.
///
/// The burst window is only written when the burst is on: with the boost
/// switched off there is no burst for the window to describe, and the switch
/// itself is a power scheme setting that the service writes.
pub fn set_limits(limits: PowerLimits) -> Result<(), String> {
    let current = read()
        .ok()
        .and_then(|state| state.limits)
        .unwrap_or(PowerLimits::DEFAULT);

    // The window is written first: XTU clamps the limit to the window length,
    // so a longer window after a short one would be the safer order anyway.
    if limits.burst && current.window_s != limits.window_s {
        request(&format!("set {CONTROL_WINDOW} {}", limits.window_s))?;
    }
    if current.pl1_watts != limits.pl1_watts {
        request(&format!("set {CONTROL_PL1} {}", limits.pl1_watts))?;
    }

    // Read the limits back. XTU applies the change through the driver, which
    // takes a moment to show up, so this is tried a few times.
    let mut after = current;
    for _ in 0..5 {
        after = match read().ok().and_then(|state| state.limits) {
            Some(limits) => limits,
            None => {
                return Err("the CPU limits could not be read back after the change".to_string())
            }
        };
        let window_agrees = !limits.burst || after.window_s == limits.window_s;
        if after.pl1_watts == limits.pl1_watts && window_agrees {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }

    let mut complaints = Vec::new();
    if after.pl1_watts != limits.pl1_watts {
        complaints.push(format!(
            "the sustained limit is still {} W rather than {} W",
            after.pl1_watts, limits.pl1_watts
        ));
    }
    if limits.burst && after.window_s != limits.window_s {
        complaints.push(format!(
            "the burst window is still {} s rather than {} s",
            after.window_s, limits.window_s
        ));
    }
    Err(complaints.join("; "))
}

/// The sustained package power limit, read from the power limit register.
///
/// The limit is held in units of one over two to the n watts, where n comes
/// from the power limit unit register, and it only counts when its enable bit
/// is set. On this machine n is 3, so the field is in eighths of a watt.
fn pl1_from_msr(msrs: &HashMap<u64, u64>) -> Option<u32> {
    let limit = *msrs.get(&MSR_RAPL_POWER_LIMIT)?;
    let unit = *msrs.get(&MSR_RAPL_POWER_UNIT)?;
    let shift = (unit & 0xF) as u32;
    if shift > 15 {
        return None;
    }
    // Bit 15 is the enable for the sustained limit; without it the field is
    // not a limit at all.
    if limit & (1 << 15) == 0 {
        return None;
    }
    let watts = (limit & 0x7FFF) >> shift;
    if watts == 0 || watts > 4095 {
        return None;
    }
    Some(watts as u32)
}

/// The last value of the sticky throttle log, and how many times it has been
/// seen to change.
static THROTTLE_LOG: Mutex<Option<bool>> = Mutex::new(None);
static THROTTLE_EVENTS: Mutex<u64> = Mutex::new(0);

/// Count the times the processor has begun throttling.
///
/// The log bit in the thermal status register is sticky and cannot be cleared
/// from here, so the change from clear to set is what counts as an event. The
/// first reading only sets the starting point.
fn count_throttle_event(log: bool) -> u64 {
    let Ok(mut previous) = THROTTLE_LOG.lock() else {
        return 0;
    };
    let events = THROTTLE_EVENTS.lock().map(|mut e| {
        if *previous == Some(false) && log {
            *e += 1;
        }
        *e
    });
    *previous = Some(log);
    events.unwrap_or(0)
}

/// Parse the register map out of a snapshot.
fn msr_values(snapshot: &RawSnapshot) -> Option<HashMap<u64, u64>> {
    let mut out = HashMap::new();
    for (key, value) in &snapshot.msrs {
        let Some(key) = key.strip_prefix("0x") else {
            continue;
        };
        let Ok(address) = u64::from_str_radix(key, 16) else {
            continue;
        };
        let Ok(value) = u64::from_str_radix(value.trim(), 16) else {
            continue;
        };
        out.insert(address, value);
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// The package power draw, from two readings of the RAPL energy counter.
///
/// The counter is read in ticks, and one tick is worth `1 / 2^ESU` joules, where
/// ESU is the field in bits 12:8 of `MSR_RAPL_POWER_UNIT`. Measured on this
/// machine: the counter moves at about 180 000 ticks a second while idle and
/// about 680 000 a second with the CPU busy, which works out at roughly 11 W
/// and 42 W.
fn package_watts(msrs: &HashMap<u64, u64>) -> Option<f32> {
    let ticks = *msrs.get(&MSR_PACKAGE_ENERGY)? & 0xFFFF_FFFF;
    let unit = *msrs.get(&MSR_RAPL_POWER_UNIT)?;
    let esu = ((unit >> 8) & 0x1F) as u32;
    if esu == 0 || esu > 31 {
        return None;
    }

    let now = std::time::Instant::now();
    let previous = {
        let mut guard = HELPER.lock().ok()?;
        guard.as_mut()?.last_energy.replace((ticks, now))
    };
    let Some((previous_ticks, previous_time)) = previous else {
        return None;
    };
    let seconds = now.duration_since(previous_time).as_secs_f64();
    if seconds < 0.05 {
        return None;
    }

    // The counter is 32 bits wide and wraps, so the difference is taken modulo
    // the width rather than by subtraction.
    let delta = ticks.wrapping_sub(previous_ticks) & 0xFFFF_FFFF;
    let joules = delta as f64 / 2f64.powi(esu as i32);
    let watts = joules / seconds;
    if !watts.is_finite() || watts < 0.0 || watts > 500.0 {
        return None;
    }
    Some(watts as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A healthy answer: XTU has its controls, and the limits were found in
    /// them. Nothing is wrong, so the helper is left alone.
    #[test]
    fn a_healthy_session_is_left_alone() {
        assert!(!session_is_stale(185, true));
    }

    /// XTU says it has no tuning controls at all. That is the session that
    /// never gets its list, and the helper has to be started again.
    #[test]
    fn a_session_without_controls_is_stale() {
        assert!(session_is_stale(0, false));
    }

    /// The helper answers, and says it has controls, but the controls the
    /// panel needs are not among them. That is what a helper looks like when
    /// the XTU service has been restarted underneath it: the session is still
    /// connected, and the list of controls never reaches it.
    #[test]
    fn a_session_without_the_needed_controls_is_stale() {
        assert!(session_is_stale(185, false));
    }

    /// A helper that says nothing about how many controls it has is judged
    /// on the controls that were found.
    #[test]
    fn a_helper_that_says_nothing_is_judged_on_the_controls() {
        assert!(!session_is_stale(-1, true));
        assert!(session_is_stale(-1, false));
    }

    /// The first stale answer drops the helper straight away.
    #[test]
    fn the_first_stale_answer_drops_the_helper() {
        assert!(may_drop(None, Instant::now()));
    }

    /// The drops are rate limited, so that a machine whose XTU really has no
    /// controls does not spend its time starting helpers.
    #[test]
    fn the_drops_are_rate_limited() {
        let now = Instant::now();
        let just_now = Some(now - Duration::from_secs(1));
        assert!(!may_drop(just_now, now));
        assert!(may_drop(Some(now - DROP_INTERVAL), now));
        assert!(may_drop(Some(now - DROP_INTERVAL - Duration::from_secs(1)), now));
    }
}
