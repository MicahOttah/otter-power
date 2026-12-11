//! The back end: everything the panel can show or change, in one place.

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use otter_core::model::{
    BoostMode, Epp, GpuState, PowerLimits, PowerSource, Profile, Snapshot, Temperatures,
};
use otter_core::proto::Capabilities;

use crate::{boost, dcm, epp, gpu, ipf, power, psu, rtd3, sensors, xtu};

/// A reading and the moment it was taken.
#[derive(Clone)]
struct Cached<T> {
    value: T,
    at: Instant,
}

/// The last snapshot, so that the panel does not wait for the slow backends.
///
/// Reading the CPU through XTU and the BIOS through WMI takes time. The panel
/// refreshes every couple of seconds, so the readings are taken in the
/// background and the pipe hands out the last one straight away.
static SNAPSHOT: Mutex<Option<Cached<Snapshot>>> = Mutex::new(None);

/// The last set of capabilities. These hardly ever change.
static CAPABILITIES: Mutex<Option<Cached<Capabilities>>> = Mutex::new(None);

/// Set once the first snapshot has been taken, so that the pipe can wait for
/// it rather than take one itself.
static SNAPSHOT_READY: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// Set once the first set of capabilities has been taken.
static CAPABILITIES_READY: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// The individual readings the snapshot is built from.
///
/// Each of these costs something (a `nvidia-smi` call, a WMI query, a power
/// scheme query), and none of them change quickly, so each is kept for a
/// little while. The CPU is the exception: its temperature and its power
/// draw move all the time, so that one is read afresh every second.
static PROFILE: Mutex<Option<Cached<Result<Option<String>, String>>>> = Mutex::new(None);
static EPP: Mutex<Option<Cached<Result<Epp, String>>>> = Mutex::new(None);
static BOOST: Mutex<Option<Cached<Result<Option<BoostMode>, String>>>> = Mutex::new(None);
static GPU: Mutex<Option<Cached<Result<GpuState, String>>>> = Mutex::new(None);
static PROCESSOR: Mutex<Option<Cached<Result<sensors::Processor, String>>>> = Mutex::new(None);
static POWER: Mutex<Option<Cached<Result<PowerSource, String>>>> = Mutex::new(None);
static ADAPTER: Mutex<Option<Cached<Result<Option<u32>, String>>>> = Mutex::new(None);
static CPU: Mutex<Option<Cached<Result<xtu::CpuState, String>>>> = Mutex::new(None);

/// Whether the platform profile can be changed on this machine.
///
/// The attribute can be read on a machine where it cannot be written: the
/// firmware refuses the change unless the BIOS administrator password is
/// supplied with it, and that password is not ours to give. So this is
/// answered by what happened when the profile was last written, and it starts
/// out true, so that a machine that has not been asked yet keeps the
/// control.
static PROFILE_WRITABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// What the firmware said the last time the platform profile was written.
static PROFILE_WRITE_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// Whether the platform profile can be changed.
fn profile_writable() -> bool {
    PROFILE_WRITABLE.load(std::sync::atomic::Ordering::Relaxed)
}

/// What the firmware said the last time the platform profile was written.
fn profile_write_error() -> Option<String> {
    PROFILE_WRITE_ERROR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Note what happened when the platform profile was written.
///
/// The answer is kept, because the firmware does not change its mind: a
/// machine that has refused the change will refuse it again, and the control
/// is better taken away than left to fail.
fn told_profile_write(outcome: &Result<(), String>) {
    PROFILE_WRITABLE.store(outcome.is_ok(), std::sync::atomic::Ordering::Relaxed);
    let message = outcome.as_ref().err().cloned();
    if let Ok(mut error) = PROFILE_WRITE_ERROR.lock() {
        *error = message;
    }
}

/// How long the platform profile is kept before it is read again.
const PROFILE_FRESH: Duration = Duration::from_secs(10);

/// How long the energy performance preference is kept.
const EPP_FRESH: Duration = Duration::from_secs(10);

/// How long the processor's boost mode is kept.
///
/// The boost mode only changes when the user asks for it, so it is read far
/// less often than the CPU's temperature.
const BOOST_FRESH: Duration = Duration::from_secs(10);

/// How long the GPU state is kept. The clock lock is worth watching closely.
///
/// The card is only read when the panel asks for it, so this is how long a
/// reading is good for once it has been taken.
const GPU_FRESH: Duration = Duration::from_secs(2);

/// How long the processor facts are kept.
const PROCESSOR_FRESH: Duration = Duration::from_secs(10);

/// How long the power source is kept.
const POWER_FRESH: Duration = Duration::from_secs(10);

/// How long the adapter's rating is kept.
///
/// The rating is a property of the machine rather than of the moment, and
/// asking the firmware for it is slow, so it is asked for rarely.
const ADAPTER_FRESH: Duration = Duration::from_secs(3600);

/// How long the CPU reading is kept. The temperature and the power draw move
/// quickly, so this one is short.
const CPU_FRESH: Duration = Duration::from_millis(900);

/// How long the capabilities are kept before they are taken again.
const CAPABILITIES_FRESH: Duration = Duration::from_secs(30);

/// How long the pipe waits for the background thread to produce a reading
/// before it gives up and answers with what it has.
const PATIENCE: Duration = Duration::from_secs(15);

/// What the panel was last told, and when.
///
/// The background thread rebuilds the snapshot about once a second. A change
/// made while a rebuild is under way can be undone by that rebuild, which
/// finishes with the value it read before the change and puts the old one
/// back on the panel. These hold what was asked for, so that a rebuild
/// finishing late cannot take back a change the user has already seen.
struct Told {
    profile: Option<(Profile, Instant)>,
    epp: Option<(Epp, Instant)>,
    limits: Option<(PowerLimits, Instant)>,
    boost_mode: Option<(BoostMode, Instant)>,
}

impl Told {
    const fn new() -> Told {
        Told {
            profile: None,
            epp: None,
            limits: None,
            boost_mode: None,
        }
    }
}

/// How long a change is believed before the machine is asked again.
const TOLD_FOR: Duration = Duration::from_secs(20);

static TOLD: Mutex<Told> = Mutex::new(Told::new());

/// The four things the user can choose.
#[derive(Clone, Copy)]
enum Choice {
    Profile,
    Epp,
    Limits,
    BoostMode,
}

/// When the user last chose each of the three things.
///
/// The service puts the saved choices back when it starts and when the machine
/// wakes up. The profile write takes several seconds, and the other two are
/// written after it, from the settings as they were when the restore began;
/// so a choice made by the user while the restore is still running would be
/// written over by the value the restore started with. These moments let the
/// restore leave alone anything the user has touched since.
struct Changed {
    profile: Option<Instant>,
    epp: Option<Instant>,
    limits: Option<Instant>,
    boost_mode: Option<Instant>,
}

impl Changed {
    const fn new() -> Changed {
        Changed {
            profile: None,
            epp: None,
            limits: None,
            boost_mode: None,
        }
    }
}

static CHANGED: Mutex<Changed> = Mutex::new(Changed::new());

/// Note that the user has chosen something.
fn note_change(choice: Choice) {
    let Ok(mut changed) = CHANGED.lock() else {
        return;
    };
    let at = Instant::now();
    match choice {
        Choice::Profile => changed.profile = Some(at),
        Choice::Epp => changed.epp = Some(at),
        Choice::Limits => changed.limits = Some(at),
        Choice::BoostMode => changed.boost_mode = Some(at),
    }
}

/// Whether the user has chosen this since the given moment.
fn changed_since(choice: Choice, since: Instant) -> bool {
    let Ok(changed) = CHANGED.lock() else {
        return false;
    };
    let at = match choice {
        Choice::Profile => changed.profile,
        Choice::Epp => changed.epp,
        Choice::Limits => changed.limits,
        Choice::BoostMode => changed.boost_mode,
    };
    at.is_some_and(|at| at > since)
}

/// The snapshot the panel is shown.
///
/// The last reading is handed out as it is, except for the GPU: its readings
/// are only taken when the panel asks for them. The card spends most of its
/// time asleep, and waking it up for readings that nobody looks at is the
/// thing that stops it sleeping.
///
/// The readings are taken in the background, so the pipe never has to wait for
/// the machine: the panel gets an answer in a fraction of a second however
/// slow the backends are.
pub fn snapshot(include_gpu: bool, force: bool) -> Snapshot {
    let mut snapshot = match lock(&SNAPSHOT) {
        Some(cached) => cached.value.clone(),
        // There is nothing to hand out yet. The background thread is working on
        // it, so wait for it rather than doing the work a second time.
        None => match wait_for(&SNAPSHOT, &SNAPSHOT_READY) {
            Some(cached) => cached.value.clone(),
            // The background thread is not getting anywhere. Take the reading
            // here, so that the panel is not left with nothing at all.
            None => {
                let value = build_snapshot();
                store(&SNAPSHOT, value.clone());
                value
            }
        },
    };

    if include_gpu {
        let (gpu, note) = read_gpu(force);
        snapshot.gpu = gpu.clone();
        snapshot.temps.gpu = gpu.temp_c;
        if let Some(note) = note {
            snapshot.notes.push(note);
        }
        // The background thread rebuilds the snapshot about once a second, so
        // the reading has to be put back into the cache as well. Otherwise the
        // next rebuild would put the reading before this one back on the
        // panel.
        patch_snapshot(|cached| {
            cached.gpu = gpu.clone();
            cached.temps.gpu = gpu.temp_c;
        });
    }

    snapshot
}

/// The GPU's readings, if the driver says that the card is awake.
///
/// The driver is asked first whether the card has gone to sleep, because
/// asking a sleeping card anything at all wakes it up. The Linux applet did
/// the same with the PCI runtime power state, and reported "asleep" rather
/// than a reading.
///
/// `force` reads the card whatever the driver says. It is what the panel's
/// own refresh button does: the user has asked for the readings, so the card
/// is woken up for them.
fn read_gpu(force: bool) -> (GpuState, Option<String>) {
    if !force && rtd3::asleep() {
        let state = GpuState {
            present: true,
            asleep: true,
            ..GpuState::default()
        };
        store_now(&GPU, Ok(state.clone()));
        return (state, None);
    }
    let was_fresh = is_fresh(&GPU, GPU_FRESH);
    let outcome = cached(&GPU, GPU_FRESH, gpu::query);
    if !was_fresh {
        // The card has really been read, which wakes it up. The event log
        // does not say so, so the tracker is told.
        rtd3::polled();
    }
    match outcome {
        Ok(state) => (state, None),
        Err(e) => (GpuState::default(), Some(format!("nvidia-smi: {e}"))),
    }
}

/// What this machine can do.
pub fn capabilities() -> Capabilities {
    if let Some(cached) = lock(&CAPABILITIES) {
        return cached.value.clone();
    }
    if let Some(cached) = wait_for(&CAPABILITIES, &CAPABILITIES_READY) {
        return cached.value.clone();
    }
    let value = build_capabilities();
    store(&CAPABILITIES, value.clone());
    value
}

/// Take fresh readings and put them in the cache.
///
/// This runs on a thread of its own, so that the pipe never has to wait for
/// the slow backends.
pub fn refresh() {
    store(&SNAPSHOT, build_snapshot());
    announce(&SNAPSHOT_READY);
    // The capabilities hardly ever change, so they are only looked at now and
    // then.
    let due = lock(&CAPABILITIES)
        .map(|cached| cached.at.elapsed() >= CAPABILITIES_FRESH)
        .unwrap_or(true);
    if due {
        store(&CAPABILITIES, build_capabilities());
        announce(&CAPABILITIES_READY);
    }
}

/// Wait for the background thread to produce a reading.
fn wait_for<T: Clone>(
    cache: &Mutex<Option<Cached<T>>>,
    ready: &(Mutex<bool>, Condvar),
) -> Option<Cached<T>> {
    let (lock, condvar) = ready;
    let mut flag = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let deadline = Instant::now() + PATIENCE;
    while !*flag {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        if remaining.is_zero() {
            return None;
        }
        let (guard, timeout) = condvar
            .wait_timeout(flag, remaining)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        flag = guard;
        if timeout.timed_out() && !*flag {
            return None;
        }
    }
    drop(flag);
    lock_cache(cache)
}

/// Say that a reading is ready.
fn announce(ready: &(Mutex<bool>, Condvar)) {
    let (lock, condvar) = ready;
    let mut flag = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *flag = true;
    condvar.notify_all();
}

/// Read a value, keeping it for a while.
///
/// The reading is taken again once it is old enough.
fn cached<T: Clone>(
    slot: &Mutex<Option<Cached<T>>>,
    fresh: Duration,
    read: impl FnOnce() -> T,
) -> T {
    if let Some(cached) = lock(slot) {
        if cached.at.elapsed() < fresh {
            return cached.value;
        }
    }
    let value = read();
    store(slot, value.clone());
    value
}

/// Whether the cache holds a reading that is still fresh.
///
/// This says whether a read would be taken again, without taking it.
fn is_fresh<T: Clone>(slot: &Mutex<Option<Cached<T>>>, fresh: Duration) -> bool {
    lock(slot)
        .map(|cached| cached.at.elapsed() < fresh)
        .unwrap_or(false)
}

/// Read the cache, if it can be read.
fn lock<T>(cache: &Mutex<Option<Cached<T>>>) -> Option<Cached<T>>
where
    T: Clone,
{
    lock_cache(cache)
}

/// Read the cache without the copy.
fn lock_cache<T>(cache: &Mutex<Option<Cached<T>>>) -> Option<Cached<T>>
where
    T: Clone,
{
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .cloned()
}

/// Put a reading in the cache.
fn store<T>(cache: &Mutex<Option<Cached<T>>>, value: T) {
    let Ok(mut cached) = cache.lock() else {
        return;
    };
    *cached = Some(Cached {
        value,
        at: Instant::now(),
    });
}

/// Put a reading straight into the cache, as if it had just been taken.
///
/// This is what a write does: the machine has just been told something, so
/// the reading that follows does not have to wait for the next round.
fn store_now<T>(cache: &Mutex<Option<Cached<T>>>, value: T) {
    store(cache, value);
}

/// Change one part of the snapshot that is already in the cache.
///
/// The panel is watching, so a change that has been made is shown at once
/// rather than after the next reading.
fn patch_snapshot(change: impl FnOnce(&mut Snapshot)) {
    let Ok(mut cached) = SNAPSHOT.lock() else {
        return;
    };
    if let Some(snapshot) = cached.as_mut() {
        change(&mut snapshot.value);
    }
}

/// Take note of a change that has been made.
fn told_profile(profile: Profile) {
    if let Ok(mut told) = TOLD.lock() {
        told.profile = Some((profile, Instant::now()));
    }
}

fn told_epp(epp: Epp) {
    if let Ok(mut told) = TOLD.lock() {
        told.epp = Some((epp, Instant::now()));
    }
}

fn told_limits(limits: PowerLimits) {
    if let Ok(mut told) = TOLD.lock() {
        told.limits = Some((limits, Instant::now()));
    }
}

fn told_boost_mode(mode: BoostMode) {
    if let Ok(mut told) = TOLD.lock() {
        told.boost_mode = Some((mode, Instant::now()));
    }
}

/// What the panel was told, against what the machine now says.
///
/// The machine is believed as soon as it agrees with what was asked for, and
/// after a while it is believed whether it agrees or not; a change the
/// firmware silently refused should not be shown for ever.
fn believed_profile(reading: Option<Profile>) -> Option<Profile> {
    let Ok(mut told) = TOLD.lock() else {
        return reading;
    };
    let Some((wanted, at)) = told.profile else {
        return reading;
    };
    if reading == Some(wanted) || at.elapsed() > TOLD_FOR {
        told.profile = None;
        return reading;
    }
    Some(wanted)
}

fn believed_epp(reading: Option<Epp>) -> Option<Epp> {
    let Ok(mut told) = TOLD.lock() else {
        return reading;
    };
    let Some((wanted, at)) = told.epp else {
        return reading;
    };
    if reading == Some(wanted) || at.elapsed() > TOLD_FOR {
        told.epp = None;
        return reading;
    }
    Some(wanted)
}

/// What the panel was told about the limits, against what the machine now
/// says.
///
/// The burst is not part of the comparison: it is a power scheme setting of
/// its own, and the boost mode says whether it is on. With the boost off
/// there is no window for the burst to describe, so the machine's own window
/// is taken as it is.
fn believed_limits(reading: Option<PowerLimits>, burst: bool) -> Option<PowerLimits> {
    let Ok(mut told) = TOLD.lock() else {
        return reading;
    };
    let Some((wanted, at)) = told.limits else {
        return reading;
    };
    if !burst {
        told.limits = None;
        return reading;
    }
    // Only the two numbers XTU owns are compared.
    let agrees = match reading {
        Some(reading) => {
            reading.pl1_watts == wanted.pl1_watts && reading.window_s == wanted.window_s
        }
        None => false,
    };
    if agrees || at.elapsed() > TOLD_FOR {
        told.limits = None;
        return reading;
    }
    Some(wanted)
}

fn believed_boost_mode(reading: Option<BoostMode>) -> Option<BoostMode> {
    let Ok(mut told) = TOLD.lock() else {
        return reading;
    };
    let Some((wanted, at)) = told.boost_mode else {
        return reading;
    };
    if reading == Some(wanted) || at.elapsed() > TOLD_FOR {
        told.boost_mode = None;
        return reading;
    }
    Some(wanted)
}

/// Build the full snapshot the panel renders.
fn build_snapshot() -> Snapshot {
    let mut notes = Vec::new();

    // The platform profile. The BIOS is slow to answer, and it hardly ever
    // changes, so it is read on its own schedule.
    let profile = match cached(&PROFILE, PROFILE_FRESH, || dcm::read(dcm::THERMAL_MANAGEMENT)) {
        Ok(Some(value)) => Profile::from_bios_value(&value),
        Ok(None) => {
            notes.push("ThermalManagement attribute not found".to_string());
            None
        }
        Err(e) => {
            notes.push(format!("could not read the platform profile: {e}"));
            None
        }
    };
    let profile = believed_profile(profile);

    let current_epp = match cached(&EPP, EPP_FRESH, epp::read) {
        Ok(value) => Some(value),
        Err(e) => {
            notes.push(format!("could not read the energy performance preference: {e}"));
            None
        }
    };
    let current_epp = believed_epp(current_epp);

    // The CPU. Its temperature and its power draw move all the time, so this
    // one is read afresh every time round.
    let cpu = match cached(&CPU, CPU_FRESH, xtu::read) {
        Ok(state) => {
            notes.extend(state.notes.iter().cloned());
            Some(state)
        }
        Err(e) => {
            notes.push(format!("Intel XTU: {e}"));
            None
        }
    };

    // How eagerly the processor uses its boost. That is a power scheme
    // setting rather than one of XTU's controls, so it is read on its own.
    let boost_mode = match cached(&BOOST, BOOST_FRESH, boost::mode) {
        Ok(value) => value,
        Err(e) => {
            notes.push(format!("could not read the processor boost mode: {e}"));
            None
        }
    };
    let boost_mode = believed_boost_mode(boost_mode);
    // A scheme that does not carry the setting leaves the processor boosting,
    // which is what Windows asks it to do by default.
    let burst = boost::is_on(boost_mode);

    // The GPU. Its readings are not taken here: the card is asleep most of
    // the time, and waking it up for readings nobody has asked for is what
    // stops it sleeping. What is shown is the last reading there was.
    let gpu_state = match lock(&GPU) {
        Some(cached) => match cached.value {
            Ok(state) => state,
            Err(e) => {
                notes.push(format!("nvidia-smi: {e}"));
                GpuState::default()
            }
        },
        None => GpuState::default(),
    };

    let processor = match cached(&PROCESSOR, PROCESSOR_FRESH, || Ok(sensors::processor())) {
        Ok(processor) => processor,
        Err(e) => {
            notes.push(format!("processor facts: {e}"));
            sensors::Processor::default()
        }
    };
    if let Some(reason) = processor.throttle_reason() {
        notes.push(format!("processor is limited by {reason}"));
    }

    let temperatures = Temperatures {
        cpu: cpu.as_ref().and_then(|c| c.package_temp_c),
        gpu: gpu_state.temp_c,
        nvme: sensors::nvme_temperature(),
        dimm: None,
    };

    let mut power_source = match cached(&POWER, POWER_FRESH, || Ok(power::read())) {
        Ok(source) => source,
        Err(e) => {
            notes.push(format!("power source: {e}"));
            PowerSource::default()
        }
    };

    // The adapter's rating. It comes from the machine's own firmware, which
    // is the only place on this machine that knows it.
    let adapter_watts = match cached(&ADAPTER, ADAPTER_FRESH, || psu::read().map(Some)) {
        Ok(value) => value,
        Err(e) => {
            notes.push(format!("the adapter's rating could not be read: {e}"));
            None
        }
    };
    power_source.adapter_watts = adapter_watts;

    Snapshot {
        profile,
        epp: current_epp,
        // The limits are XTU's, but whether the burst is on is the boost
        // mode's: they are two views of the same setting.
        limits: believed_limits(cpu.as_ref().and_then(|c| c.limits), burst)
            .map(|limits| PowerLimits { burst, ..limits }),
        boost_mode,
        temps: temperatures,
        gpu: gpu_state,
        power: power_source,
        package_watts: cpu.as_ref().and_then(|c| c.package_watts),
        max_clock_mhz: Some(processor.max_clock_mhz),
        throttle_events: cpu.as_ref().map(|c| c.throttle_events),
        fan_rpm: Vec::new(),
        cpu_control_available: cpu.as_ref().map(|c| c.limits.is_some()).unwrap_or(false),
        notes,
    }
}

/// Build the capabilities of this machine.
///
/// These hardly ever change, so they are worked out once in a while rather
/// than every time the panel asks. The slow parts (the BIOS attributes and
/// the CPU reading) come from the same cache the snapshot uses, so this does
/// not repeat work that has already been done.
fn build_capabilities() -> Capabilities {
    let mut caps = Capabilities::default();
    let mut notes = Vec::new();

    match dcm::read_attribute(dcm::THERMAL_MANAGEMENT) {
        Ok(Some(attribute)) if !attribute.read_only => {
            // The attribute can be read on a machine where it cannot be
            // written: the firmware refuses the change unless the BIOS
            // administrator password is supplied with it, and that password is
            // not ours to give. So the control is only offered when a change
            // is known to work.
            if profile_writable() {
                caps.platform_profile = true;
            } else {
                notes.push(format!(
                    "the platform profile cannot be changed: {}",
                    profile_write_error().unwrap_or_else(|| "the firmware refused the change".to_string())
                ));
            }
        }
        Ok(Some(_)) => notes.push("ThermalManagement is read only".to_string()),
        Ok(None) => notes.push("ThermalManagement attribute not found".to_string()),
        Err(e) => notes.push(format!("Dell BIOS attributes unreadable: {e}")),
    }

    // The GPU. The card is not asked anything here either: the answer comes
    // from the last reading there was, or, when there has not been one yet,
    // from the driver's command line being installed at all.
    match lock(&GPU) {
        Some(cached) => match cached.value {
            Ok(state) if state.present => {
                // The clock lock is the one GPU lever this part accepts.
                caps.gpu_clock_lock = true;
                if state.power_limit_max_w.is_some() {
                    caps.gpu_power_limit = false;
                    notes.push("the GPU power limit cannot be set on this part".to_string());
                }
            }
            Ok(_) => notes.push("no NVIDIA GPU found".to_string()),
            Err(e) => notes.push(format!("nvidia-smi: {e}")),
        },
        None => {
            if gpu::installed() {
                caps.gpu_clock_lock = true;
                notes.push("the GPU has not been read yet, so it may be asleep".to_string());
            } else {
                notes.push("no NVIDIA GPU found".to_string());
            }
        }
    }

    let location = ipf::locate();
    if let Some(path) = &location.client_proxy {
        caps.ipf_proxy = Some(path.display().to_string());
    } else {
        notes.push("the Intel IPF client API was not found".to_string());
    }
    if let Some(path) = &location.xtu {
        caps.xtu = Some(path.display().to_string());
    }

    // The energy performance preference is a power scheme setting.
    match epp::read_percent() {
        Ok(percent) => {
            caps.epp = true;
            notes.push(format!("the energy performance preference is at {percent}%"));
        }
        Err(e) => notes.push(format!("the energy performance preference is unavailable: {e}")),
    }

    // So is the processor's boost mode.
    match boost::mode() {
        Ok(Some(mode)) => {
            caps.boost = true;
            notes.push(format!("the processor boost mode is {}", mode.full_name()));
        }
        Ok(None) => {
            caps.boost = true;
            notes.push("the processor boost mode is not set on this scheme".to_string());
        }
        Err(e) => notes.push(format!("the processor boost mode is unavailable: {e}")),
    }

    // The CPU power limits come from Intel XTU.
    match cached(&CPU, CPU_FRESH, xtu::read) {
        Ok(state) => {
            notes.extend(state.notes.iter().cloned());
            caps.cpu_limits = state.limits.is_some();
            caps.cpu_backend = Some("Intel XTU".to_string());
            caps.cpu_temp = state.package_temp_c.is_some();
            if !caps.cpu_temp {
                notes.push("the CPU package temperature is unavailable".to_string());
            }
        }
        Err(e) => notes.push(format!("Intel XTU is unavailable: {e}")),
    }

    caps.fan_rpm = false;
    caps.dimm_temp = false;
    // The two readings the Linux applet could make and Windows cannot. The
    // fan speed and the memory temperature both come out of the embedded
    // controller over the SMBus, and Windows exposes no way in: the SMBIOS
    // table has a "DIMM" temperature probe on this machine, but it carries no
    // reading, and the cooling devices report no speed either.
    notes.push(
        "the DIMM temperature and the fan speed come from the embedded controller, which Windows does not expose"
            .to_string(),
    );
    caps.notes = notes;
    caps
}

/// Switch the Dell platform profile.
///
/// The change goes through Dell Optimizer's own command line, which is the
/// route that works on a machine whose BIOS has an admin password set. The
/// attribute is read back afterwards, so a change that the firmware did not
/// take is reported rather than quietly believed.
pub fn set_profile(profile: Profile) -> Result<(), String> {
    let outcome = apply_profile(profile);
    // Remember it either way: the setting is what should be re-applied at the
    // next logon, even if the firmware refused the write this time.
    remember(|settings| settings.profile = Some(profile));
    note_change(Choice::Profile);
    // The capabilities are asked for again by the panel, and the control is
    // taken away when the firmware has refused the change.
    store(&CAPABILITIES, build_capabilities());
    outcome
}

/// The write itself, without the bookkeeping.
///
/// The restore uses this, so that the restore does not pass for a choice by
/// the user.
fn apply_profile(profile: Profile) -> Result<(), String> {
    let outcome = dcm::write_thermal_mode(profile.optimizer_value());
    // What the firmware said is kept, so that the control is taken away when
    // it cannot work.
    told_profile_write(&outcome);
    if outcome.is_ok() {
        // The machine has taken the change, so the reading that follows must
        // not show the old value.
        store_now(&PROFILE, Ok(Some(profile.bios_value().to_string())));
        told_profile(profile);
        patch_snapshot(|snapshot| snapshot.profile = Some(profile));
    }
    outcome
}

/// Set the CPU energy performance preference.
pub fn set_epp(value: Epp) -> Result<(), String> {
    let outcome = apply_epp(value);
    remember(|settings| settings.epp = Some(value));
    note_change(Choice::Epp);
    outcome
}

/// The write itself, without the bookkeeping.
fn apply_epp(value: Epp) -> Result<(), String> {
    let outcome = epp::write(value);
    if outcome.is_ok() {
        store_now(&EPP, Ok(value));
        told_epp(value);
        patch_snapshot(|snapshot| snapshot.epp = Some(value));
    }
    outcome
}

/// The mode the boost goes back to when it is switched on again.
///
/// The mode is remembered separately from the burst switch, so that switching
/// the boost off and on again does not lose it.
fn preferred_mode() -> BoostMode {
    otter_core::Settings::load()
        .boost_mode
        .unwrap_or(BoostMode::DEFAULT)
}

/// The mode to write when the limits are written.
///
/// Switching the burst off writes the mode that switches it off. Switching it
/// on writes the mode the user last chose.
fn mode_for(burst: bool, preferred: BoostMode) -> BoostMode {
    if burst {
        preferred
    } else {
        BoostMode::Disabled
    }
}

/// Set how eagerly the processor uses its boost.
///
/// Every mode but the first one leaves the boost on, so choosing a mode
/// switches the burst on as well.
pub fn set_boost_mode(mode: BoostMode) -> Result<(), String> {
    let outcome = apply_boost_mode(mode);
    remember(|settings| {
        settings.boost_mode = Some(mode);
        // The burst switch has to agree with the mode, or the two would undo
        // each other at the next restore.
        if let Some(limits) = settings.limits.as_mut() {
            limits.burst = mode.is_on();
        }
    });
    note_change(Choice::BoostMode);
    outcome
}

/// The write itself, without the bookkeeping.
fn apply_boost_mode(mode: BoostMode) -> Result<(), String> {
    let outcome = boost::write_mode(mode);
    if outcome.is_ok() {
        store_now(&BOOST, Ok(Some(mode)));
        told_boost_mode(mode);
        patch_snapshot(|snapshot| {
            snapshot.boost_mode = Some(mode);
            if let Some(limits) = snapshot.limits.as_mut() {
                limits.burst = mode.is_on();
            }
        });
    }
    outcome
}

/// Set the sustained power limit and the burst window.
pub fn set_limits(limits: PowerLimits) -> Result<(), String> {
    let outcome = apply_limits(limits);
    remember(|settings| settings.limits = Some(limits));
    note_change(Choice::Limits);
    outcome
}

/// The write itself, without the bookkeeping.
fn apply_limits(limits: PowerLimits) -> Result<(), String> {
    let mut outcome = xtu::set_limits(limits);

    // The boost itself is a power scheme setting rather than one of XTU's
    // controls, so it is written here. Both are wanted: the scheme says
    // whether the processor may boost at all, and XTU says for how long.
    // The mode that is written is the one the user last chose, unless the
    // burst is being switched off.
    let mode = mode_for(limits.burst, preferred_mode());
    match boost::write_mode(mode) {
        Ok(()) => {
            store_now(&BOOST, Ok(Some(mode)));
        }
        Err(e) => {
            let message = format!("could not set the processor boost mode: {e}");
            outcome = Err(match outcome {
                Ok(()) => message,
                Err(e) => format!("{e}; {message}"),
            });
        }
    }

    if outcome.is_ok() {
        told_limits(limits);
        told_boost_mode(mode);
        patch_snapshot(|snapshot| {
            snapshot.limits = Some(limits);
            snapshot.boost_mode = Some(mode);
        });
    }
    outcome
}

/// Choose what the tray icon shows.
///
/// The choice belongs to the person at the keyboard, so the applet keeps it; the
/// service only acknowledges it.
pub fn set_panel_text(_mode: otter_core::settings::PanelText) {
    // Deliberately empty.
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The restore must leave alone anything the user has chosen since the
    /// restore began.
    #[test]
    fn a_choice_made_after_the_restore_began_is_left_alone() {
        let before = Instant::now();
        std::thread::sleep(Duration::from_millis(2));

        // Nothing has been chosen yet.
        assert!(!changed_since(Choice::Epp, before));
        assert!(!changed_since(Choice::Profile, before));
        assert!(!changed_since(Choice::Limits, before));
        assert!(!changed_since(Choice::BoostMode, before));

        // The user chooses the energy performance preference.
        note_change(Choice::Epp);
        std::thread::sleep(Duration::from_millis(2));
        let after = Instant::now();

        // A restore that began before the choice must skip it...
        assert!(changed_since(Choice::Epp, before));
        // ...and one that began after it must not.
        assert!(!changed_since(Choice::Epp, after));
        // The other three are not touched by it.
        assert!(!changed_since(Choice::Profile, before));
        assert!(!changed_since(Choice::Limits, before));
        assert!(!changed_since(Choice::BoostMode, before));

        // The user then chooses the boost mode.
        note_change(Choice::BoostMode);
        std::thread::sleep(Duration::from_millis(2));
        let after_boost = Instant::now();

        assert!(changed_since(Choice::BoostMode, before));
        assert!(!changed_since(Choice::BoostMode, after_boost));
        // The others are not touched by it either.
        assert!(!changed_since(Choice::Profile, before));
        assert!(!changed_since(Choice::Limits, before));
    }

    /// Switching the burst off has to write the mode that switches it off,
    /// whatever mode the user had chosen.
    #[test]
    fn switching_the_burst_off_writes_the_mode_that_switches_it_off() {
        for mode in BoostMode::ALL {
            assert_eq!(mode_for(false, mode), BoostMode::Disabled);
        }
    }

    /// Switching the burst on has to write the mode the user chose, so that
    /// the boost comes back the way it was left.
    #[test]
    fn switching_the_burst_on_writes_the_mode_the_user_chose() {
        for mode in BoostMode::ALL {
            assert_eq!(mode_for(true, mode), mode);
        }
    }
}

/// Save one change to the settings file.
fn remember(change: impl FnOnce(&mut otter_core::Settings)) {
    let mut settings = otter_core::Settings::load();
    change(&mut settings);
    if let Err(e) = settings.save() {
        // A failure to remember is not worth failing the change over.
        eprintln!("could not save the settings: {e}");
    }
}

/// Re-apply the saved settings.
pub fn reapply() -> Vec<String> {
    // The moment the restore began. A choice the user makes after this is
    // theirs, and the restore leaves it alone: the profile write takes
    // several seconds, and the other two are written after it from the
    // settings as they were now, so they would otherwise write over a choice
    // made in the meantime.
    let started = Instant::now();
    let settings = otter_core::Settings::load();
    let mut notes = Vec::new();

    if let Some(profile) = settings.profile {
        if changed_since(Choice::Profile, started) {
            notes.push("profile: left as the user has it".to_string());
        } else if !profile_writable() {
            // The firmware has already refused this change once. Asking again
            // would only make every logon slower.
            notes.push(format!(
                "profile: the firmware refuses the change: {}",
                profile_write_error().unwrap_or_else(|| "the firmware refused the change".to_string())
            ));
        } else if let Err(e) = apply_profile(profile) {
            notes.push(format!("profile: {e}"));
        }
    }
    if let Some(epp) = settings.epp {
        if changed_since(Choice::Epp, started) {
            notes.push("energy performance preference: left as the user has it".to_string());
        } else if let Err(e) = apply_epp(epp) {
            notes.push(format!("energy performance preference: {e}"));
        }
    }
    if let Some(limits) = settings.limits {
        if changed_since(Choice::Limits, started) {
            notes.push("power limits: left as the user has it".to_string());
        } else if let Err(e) = apply_limits(limits) {
            notes.push(format!("power limits: {e}"));
        }
    } else if let Some(mode) = settings.boost_mode {
        // Without a burst window of its own, the boost mode is written on its
        // own. With one, the limits write the mode as well, because they
        // decide whether the boost is on at all.
        if changed_since(Choice::BoostMode, started) {
            notes.push("boost mode: left as the user has it".to_string());
        } else if let Err(e) = apply_boost_mode(mode) {
            notes.push(format!("boost mode: {e}"));
        }
    }
    notes
}
