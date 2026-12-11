//! The Windows power plan, wrapped.
//!
//! Two of the applet's knobs live in the processor subgroup of the active
//! scheme: the energy performance preference and the processor's boost mode.
//! Both are read and written through the `PowrProf` API, and both need the
//! scheme to be re-applied before they take effect, so the code for that is
//! here rather than in each of them.

use std::ffi::c_void;

use windows::core::GUID;

/// The processor subgroup of the power scheme.
pub const SUB_PROCESSOR: &str = "54533251-82be-4824-96c1-47b60b740d00";

/// `HKEY_LOCAL_MACHINE`, the root the power API expects.
const HKEY_LOCAL_MACHINE: *mut c_void = 0x8000_0002usize as *mut c_void;

#[link(name = "PowrProf")]
extern "system" {
    fn PowerGetActiveScheme(
        root: *mut c_void,
        active_policy_guid: *mut *const GUID,
    ) -> u32;
    fn PowerReadACValueIndex(
        root: *mut c_void,
        scheme_guid: *const GUID,
        subgroup_guid: *const GUID,
        setting_guid: *const GUID,
        ac_value_index: *mut i32,
    ) -> u32;
    fn PowerWriteACValueIndex(
        root: *mut c_void,
        scheme_guid: *const GUID,
        subgroup_guid: *const GUID,
        setting_guid: *const GUID,
        ac_value_index: u32,
    ) -> u32;
    fn PowerWriteDCValueIndex(
        root: *mut c_void,
        scheme_guid: *const GUID,
        subgroup_guid: *const GUID,
        setting_guid: *const GUID,
        dc_value_index: u32,
    ) -> u32;
    fn PowerSetActiveScheme(root: *mut c_void, scheme_guid: *const GUID) -> u32;
}

/// Read a setting of the processor subgroup, as it applies on mains.
///
/// `Ok(None)` means the scheme does not carry the setting at all.
pub fn read(setting: &str) -> Result<Option<u32>, String> {
    let scheme = active_scheme()?;
    let subgroup = parse_guid(SUB_PROCESSOR)?;
    let setting = parse_guid(setting)?;
    let mut index: i32 = -1;
    let code = unsafe {
        PowerReadACValueIndex(
            HKEY_LOCAL_MACHINE,
            &scheme,
            &subgroup,
            &setting,
            &mut index,
        )
    };
    if code != 0 {
        return Err(format!("could not read the power scheme setting (error {code})"));
    }
    if index < 0 {
        return Ok(None);
    }
    Ok(Some(index as u32))
}

/// Write a setting of the processor subgroup, for mains and for battery.
///
/// The change only takes effect once the scheme is re-applied, which this does
/// before it returns.
pub fn write(setting: &str, value: u32) -> Result<(), String> {
    let scheme = active_scheme()?;
    let subgroup = parse_guid(SUB_PROCESSOR)?;
    let setting = parse_guid(setting)?;

    unsafe {
        let code = PowerWriteACValueIndex(
            HKEY_LOCAL_MACHINE,
            &scheme,
            &subgroup,
            &setting,
            value,
        );
        if code != 0 {
            return Err(format!("could not write the power scheme setting (error {code})"));
        }
        let code = PowerWriteDCValueIndex(
            HKEY_LOCAL_MACHINE,
            &scheme,
            &subgroup,
            &setting,
            value,
        );
        if code != 0 {
            return Err(format!("could not write the power scheme setting (error {code})"));
        }
        let code = PowerSetActiveScheme(HKEY_LOCAL_MACHINE, &scheme);
        if code != 0 {
            return Err(format!("could not re-apply the power scheme (error {code})"));
        }
    }
    Ok(())
}

/// The GUID of the scheme that is currently in use.
pub fn active_scheme() -> Result<GUID, String> {
    let mut guid: *const GUID = std::ptr::null();
    let code = unsafe { PowerGetActiveScheme(HKEY_LOCAL_MACHINE, &mut guid) };
    if code != 0 {
        return Err(format!("could not read the active power scheme (error {code})"));
    }
    if guid.is_null() {
        return Err("no active power scheme".to_string());
    }
    let scheme = unsafe { *guid };
    unsafe {
        windows::Win32::System::Com::CoTaskMemFree(Some(guid.cast()));
    }
    Ok(scheme)
}

/// Parse a GUID in the usual `8-4-4-4-12` form.
pub fn parse_guid(text: &str) -> Result<GUID, String> {
    let parts: Vec<&str> = text.split('-').collect();
    if parts.len() != 5 {
        return Err(format!("bad GUID: {text}"));
    }
    let data1 = u32::from_str_radix(parts[0], 16).map_err(|_| format!("bad GUID: {text}"))?;
    let data2 = u16::from_str_radix(parts[1], 16).map_err(|_| format!("bad GUID: {text}"))?;
    let data3 = u16::from_str_radix(parts[2], 16).map_err(|_| format!("bad GUID: {text}"))?;

    // The last two parts hold sixteen hexadecimal digits, which are eight bytes.
    let digits: Vec<u32> = parts[3]
        .chars()
        .chain(parts[4].chars())
        .map(|c| c.to_digit(16).ok_or_else(|| format!("bad GUID: {text}")))
        .collect::<Result<Vec<u32>, String>>()?;
    if digits.len() != 16 {
        return Err(format!("bad GUID: {text}"));
    }
    let mut data4 = [0u8; 8];
    for (index, pair) in digits.chunks(2).enumerate() {
        data4[index] = ((pair[0] << 4) | pair[1]) as u8;
    }

    Ok(GUID {
        data1,
        data2,
        data3,
        data4,
    })
}
