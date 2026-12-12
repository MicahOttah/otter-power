//! Whether the NVIDIA display adapter is runtime-suspended.
//!
//! Linux can answer this without waking the card: the runtime power state of
//! a PCI device is a file, and the Linux applet read it before it asked the
//! driver anything. The usual way of asking the driver on Windows
//! (`nvidia-smi`) wakes the card up, which is exactly what must not happen
//! here.
//!
//! Windows does keep its own record of every device's power state: the
//! `DEVPKEY_Device_PowerData` property, whose most recent power state is D0
//! while the card is on and D3 while it is off. Reading a device property
//! goes to the Plug and Play manager, not to the card, so it does not wake it.
//! That is the first source.
//!
//! The NVIDIA display driver also writes an event to the System log when the
//! adapter enters or leaves RTD3 (the runtime suspend that takes the card off
//! the bus):
//!
//! ```text
//! 9007  The driver entered RTD3. All the connected devices will be removed
//!       from driver's internal state ...
//! 9008  Driver exit RTD3. All the connected devices will now cause
//!       DeviceConnected events.
//! ```
//!
//! Those events used to be the only source, but the driver does not always
//! write the second one: a card woken by a game or a shader compile was still
//! reported asleep. So they are only used when the power state cannot be read.
//!
//! The newest event is looked for with a query that is filtered by the
//! provider and the two event numbers, so that the rest of the System log is
//! not walked through. It costs about a millisecond.
//!
//! One thing the event log cannot say is whether the card is awake because
//! something else woke it or because the applet read it. So the tracker is
//! told when the card has been read, and a card that was read after the
//! driver said it went to sleep counts as awake.

use std::sync::Mutex;
use std::time::Instant;

use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceInstanceIdW, SetupDiGetDevicePropertyW, DIGCF_PRESENT,
    GUID_DEVCLASS_DISPLAY, HDEVINFO, SP_DEVINFO_DATA,
};
use windows::Win32::Devices::Properties::{DEVPKEY_Device_PowerData, DEVPROPTYPE};
use windows::Win32::System::EventLog::{
    EvtClose, EvtNext, EvtQuery, EvtQueryChannelPath, EvtQueryReverseDirection, EvtRender,
    EvtRenderEventXml, EVT_HANDLE,
};

/// The provider the NVIDIA display driver writes its runtime suspend events
/// under.
const PROVIDER: &str = "nhi";

/// The event the driver writes when the adapter goes to sleep.
const ENTER: u16 = 9007;

/// The event the driver writes when the adapter wakes up.
const EXIT: u16 = 9008;

/// The channel the driver writes them to.
const CHANNEL: &str = "System";

/// How NVIDIA PCI devices' instance IDs start.
const NVIDIA_INSTANCE_PREFIX: &str = "PCI\\VEN_10DE";

/// What the driver last said about the adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sleep {
    /// The driver has not said anything yet, so nothing is known.
    Unknown,
    /// The adapter is awake.
    Awake,
    /// The adapter is runtime-suspended, and must not be woken.
    Asleep,
}

/// What the tracker remembers between the looks.
struct Tracker {
    /// What the driver last said.
    state: Sleep,
    /// The record of the event that said it, so that the same event is not
    /// read as new twice.
    record: u64,
    /// When the card was last seen going to sleep.
    asleep_at: Option<Instant>,
    /// When the card was last read, which wakes it up.
    polled_at: Option<Instant>,
}

impl Tracker {
    const fn new() -> Tracker {
        Tracker {
            state: Sleep::Unknown,
            record: 0,
            asleep_at: None,
            polled_at: None,
        }
    }

    /// What the card's sleep state is.
    fn sleep_state(&self) -> Sleep {
        match self.state {
            Sleep::Unknown => Sleep::Unknown,
            Sleep::Awake => Sleep::Awake,
            Sleep::Asleep => {
                // The driver said the card went to sleep. If it has been read
                // since then, it is awake: reading it woke it up.
                match (self.polled_at, self.asleep_at) {
                    (Some(polled), Some(asleep)) if polled > asleep => Sleep::Awake,
                    _ => Sleep::Asleep,
                }
            }
        }
    }
}

static TRACKER: Mutex<Tracker> = Mutex::new(Tracker::new());

/// Whether the adapter is awake or asleep.
///
/// Windows' own record of the card's power state is read first, on every
/// call. Only when it cannot be read does the answer come from the driver's
/// events.
pub fn state() -> Sleep {
    if let Some(sleep) = device_power_state() {
        return sleep;
    }
    let Ok(mut tracker) = TRACKER.lock() else {
        return Sleep::Unknown;
    };
    tracker.update();
    tracker.sleep_state()
}

/// Whether the adapter is asleep.
pub fn asleep() -> bool {
    state() == Sleep::Asleep
}

/// Say that the card has been read, which wakes it up.
///
/// The event log does not record the card being woken by a reading, so the
/// tracker has to be told about it. The power state needs no telling.
pub fn polled() {
    let Ok(mut tracker) = TRACKER.lock() else {
        return;
    };
    tracker.polled_at = Some(Instant::now());
}

impl Tracker {
    /// Read the newest event the driver has written.
    fn update(&mut self) {
        let Some(event) = newest_matching() else {
            return;
        };
        let Some(xml) = render(&event) else {
            return;
        };
        let record = record_id(&xml).unwrap_or(0);
        if record == self.record {
            // The same event as last time. Nothing new has been said.
            return;
        }
        self.record = record;
        match state_of_xml(&xml) {
            Some(Sleep::Asleep) => {
                self.state = Sleep::Asleep;
                self.asleep_at = Some(Instant::now());
            }
            Some(Sleep::Awake) => {
                self.state = Sleep::Awake;
                self.asleep_at = None;
            }
            _ => {}
        }
    }
}

/// The newest event the driver has written.
///
/// The query is filtered by the provider and the two event numbers, so that
/// the rest of the System log is not walked through.
fn newest_matching() -> Option<EVT_HANDLE> {
    let query = format!(
        "*[System[Provider[@Name='{PROVIDER}'] and (EventID={ENTER} or EventID={EXIT})]]"
    );
    let channel = wide(CHANNEL);
    let text = wide(&query);

    let handle = unsafe {
        EvtQuery(
            None,
            PCWSTR::from_raw(channel.as_ptr()),
            PCWSTR::from_raw(text.as_ptr()),
            EvtQueryChannelPath.0 | EvtQueryReverseDirection.0,
        )
    }
    .ok()?;

    let mut events = [0isize; 1];
    let mut returned = 0u32;
    unsafe {
        let _ = EvtNext(handle, &mut events, 0, 0, &mut returned);
    }
    unsafe {
        let _ = EvtClose(handle);
    }
    if returned == 0 {
        return None;
    }
    Some(EVT_HANDLE(events[0]))
}

/// What an event says about the adapter, if it is one of the driver's.
fn state_of_xml(xml: &str) -> Option<Sleep> {
    if !mentions_provider(xml, PROVIDER) {
        return None;
    }
    match event_id(xml)? {
        ENTER => Some(Sleep::Asleep),
        EXIT => Some(Sleep::Awake),
        _ => None,
    }
}

/// Whether an event's XML was written by a given provider.
fn mentions_provider(xml: &str, provider: &str) -> bool {
    xml.contains(&format!("Name='{provider}'")) || xml.contains(&format!("Name=\"{provider}\""))
}

/// The number of an event, as its XML says it.
fn event_id(xml: &str) -> Option<u16> {
    let value = element_text(xml, "EventID")?;
    value.parse().ok()
}

/// The record of an event, as its XML says it.
///
/// The record tells one event from another. The clock cannot: this machine's
/// event log and its wall clock do not agree, so the order of the events is
/// taken from the log itself.
fn record_id(xml: &str) -> Option<u64> {
    let value = element_text(xml, "EventRecordID")?;
    value.parse().ok()
}

/// The text of an element in an event's XML.
fn element_text(xml: &str, name: &str) -> Option<String> {
    let start = xml.find(&format!("<{name}"))?;
    let rest = &xml[start..];
    let open = rest.find('>')?;
    let rest = &rest[open + 1..];
    let end = rest.find('<')?;
    Some(rest[..end].trim().to_string())
}

/// An event's XML.
fn render(event: &EVT_HANDLE) -> Option<String> {
    let mut buffer = vec![0u16; 4096];
    let mut used = 0u32;
    let rendered = unsafe {
        EvtRender(
            None,
            *event,
            EvtRenderEventXml.0,
            (buffer.len() * 2) as u32,
            Some(buffer.as_mut_ptr() as *mut std::ffi::c_void),
            &mut used,
            std::ptr::null_mut(),
        )
    };
    if rendered.is_err() {
        return None;
    }
    // The XML is a null terminated string, so the text ends at the first null
    // whatever the count says.
    unsafe { PCWSTR::from_raw(buffer.as_ptr()).to_string().ok() }
}

/// The NVIDIA display adapter's power state, as Windows records it.
///
/// `None` when there is no NVIDIA display adapter, or its power state cannot
/// be read, so that the caller can fall back to the driver's events.
fn device_power_state() -> Option<Sleep> {
    let set: HDEVINFO = unsafe {
        SetupDiGetClassDevsW(
            Some(&GUID_DEVCLASS_DISPLAY as *const _),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT,
        )
    }
    .ok()?;

    let mut found = None;
    let mut index = 0u32;
    loop {
        let mut device = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        if unsafe { SetupDiEnumDeviceInfo(set, index, &mut device) }.is_err() {
            break;
        }
        index += 1;

        let mut id = [0u16; 512];
        if unsafe { SetupDiGetDeviceInstanceIdW(set, &device, Some(&mut id[..]), None) }.is_err() {
            continue;
        }
        let len = id.iter().position(|&c| c == 0).unwrap_or(id.len());
        if !is_nvidia_instance(&String::from_utf16_lossy(&id[..len])) {
            continue;
        }

        let mut kind = DEVPROPTYPE::default();
        let mut data = [0u8; 64];
        let read = unsafe {
            SetupDiGetDevicePropertyW(
                set,
                &device,
                &DEVPKEY_Device_PowerData,
                &mut kind,
                Some(&mut data[..]),
                None,
                0,
            )
        };
        if read.is_ok() {
            found = sleep_of_power_data(&data);
        }
        break;
    }

    unsafe {
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    found
}

/// Whether a device instance ID is an NVIDIA PCI device's.
fn is_nvidia_instance(id: &str) -> bool {
    id.to_ascii_uppercase().starts_with(NVIDIA_INSTANCE_PREFIX)
}

/// What a `CM_POWER_DATA` structure says about the card.
///
/// Its second field, at byte 4, is the most recent device power state:
/// 1 is D0 (on), 2 to 4 are D1 to D3 (off, as far as the panel is concerned).
fn sleep_of_power_data(data: &[u8]) -> Option<Sleep> {
    let bytes: [u8; 4] = data.get(4..8)?.try_into().ok()?;
    match u32::from_le_bytes(bytes) {
        1 => Some(Sleep::Awake),
        2..=4 => Some(Sleep::Asleep),
        _ => None,
    }
}

/// A null terminated UTF-16 buffer.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An event of the driver's that says the adapter went to sleep.
    const ENTER_XML: &str = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='nhi'/><EventID Qualifiers='16388'>9007</EventID><TimeCreated SystemTime='2026-12-10T21:11:48.6006816Z'/><EventRecordID>11786</EventRecordID><Channel>System</Channel></System><EventData><Data></Data></EventData></Event>";

    /// An event of the driver's that says the adapter woke up.
    const EXIT_XML: &str = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='nhi'/><EventID Qualifiers='16388'>9008</EventID><EventRecordID>11785</EventRecordID><Channel>System</Channel></System><EventData><Data></Data></EventData></Event>";

    /// An event of somebody else's.
    const OTHER_XML: &str = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System><Provider Name='Service Control Manager'/><EventID>7036</EventID><EventRecordID>11700</EventRecordID></System></Event>";

    /// The number of an event is read out of its XML, whatever else is in it.
    #[test]
    fn the_number_of_an_event_is_read_out_of_its_xml() {
        assert_eq!(event_id(ENTER_XML), Some(9007));
        assert_eq!(event_id(EXIT_XML), Some(9008));
        assert_eq!(event_id(OTHER_XML), Some(7036));
        assert_eq!(event_id("no event here"), None);
    }

    /// The record of an event is read out of its XML.
    #[test]
    fn the_record_of_an_event_is_read_out_of_its_xml() {
        assert_eq!(record_id(ENTER_XML), Some(11786));
        assert_eq!(record_id(EXIT_XML), Some(11785));
        assert_eq!(record_id(OTHER_XML), Some(11700));
    }

    /// The driver's two events say that the adapter is asleep and awake.
    #[test]
    fn the_drivers_events_say_whether_the_adapter_is_asleep() {
        assert_eq!(state_of_xml(ENTER_XML), Some(Sleep::Asleep));
        assert_eq!(state_of_xml(EXIT_XML), Some(Sleep::Awake));
    }

    /// Somebody else's event says nothing about the adapter.
    #[test]
    fn somebody_elses_event_says_nothing_about_the_adapter() {
        assert_eq!(state_of_xml(OTHER_XML), None);
    }

    /// An event of the driver's that is neither of the two says nothing
    /// either.
    #[test]
    fn the_drivers_other_events_say_nothing_about_the_adapter() {
        let xml = ENTER_XML.replace("9007", "9001");
        assert_eq!(state_of_xml(&xml), None);
    }

    /// A card that the driver said went to sleep, and that has not been read
    /// since, is asleep.
    #[test]
    fn a_card_that_was_not_read_after_it_went_to_sleep_is_asleep() {
        let tracker = Tracker {
            state: Sleep::Asleep,
            record: 11786,
            asleep_at: Some(Instant::now()),
            polled_at: None,
        };
        assert_eq!(tracker.sleep_state(), Sleep::Asleep);
    }

    /// A card that was read after the driver said it went to sleep is awake:
    /// reading it woke it up.
    #[test]
    fn a_card_that_was_read_after_it_went_to_sleep_is_awake() {
        let asleep_at = Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let tracker = Tracker {
            state: Sleep::Asleep,
            record: 11786,
            asleep_at: Some(asleep_at),
            polled_at: Some(Instant::now()),
        };
        assert_eq!(tracker.sleep_state(), Sleep::Awake);
    }

    /// A power state of D0 is awake, and D3 is asleep.
    #[test]
    fn the_power_state_says_whether_the_card_is_asleep() {
        let mut data = [0u8; 32];
        data[4] = 1;
        assert_eq!(sleep_of_power_data(&data), Some(Sleep::Awake));
        data[4] = 4;
        assert_eq!(sleep_of_power_data(&data), Some(Sleep::Asleep));
    }

    /// An unspecified or truncated power state says nothing.
    #[test]
    fn an_unreadable_power_state_says_nothing() {
        assert_eq!(sleep_of_power_data(&[0u8; 32]), None);
        assert_eq!(sleep_of_power_data(&[1u8, 0, 0]), None);
    }

    /// Only NVIDIA's PCI devices are looked at, whatever the letter case.
    #[test]
    fn only_nvidia_devices_are_looked_at() {
        assert!(is_nvidia_instance(r"PCI\VEN_10DE&DEV_2420&SUBSYS_0B191028&REV_A1\4&1"));
        assert!(is_nvidia_instance(r"pci\ven_10de&dev_2420"));
        assert!(!is_nvidia_instance(r"PCI\VEN_8086&DEV_46A6&SUBSYS_0B191028&REV_0C\3&11"));
    }

    /// A card the driver has not said anything about is not known to be
    /// asleep.
    #[test]
    fn a_card_the_driver_has_not_spoken_about_is_not_known_to_be_asleep() {
        assert_eq!(Tracker::new().sleep_state(), Sleep::Unknown);
    }
}
