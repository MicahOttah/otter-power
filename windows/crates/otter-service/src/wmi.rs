//! A very small WMI client.
//!
//! Only what this project needs: connect to a namespace, run a WQL query, read named
//! properties off the resulting instances, and read string arrays out of a property.
//!
//! The Windows API involved is old and awkward (`VARIANT` is a tagged union with a
//! `SAFEARRAY` in it), so the helpers below are deliberately minimal.
//!
//! One subtlety matters a lot: `CoInitializeSecurity` has to be called before the
//! first COM call in the process. Without it COM falls back to an anonymous
//! impersonation level, the WMI provider host refuses the call, and every query
//! fails with `WBEM_E_ACCESS_DENIED` (0x80041003), even for classes that
//! `Get-WmiObject` reads happily.

use std::collections::HashMap;
use std::sync::Once;

use windows::core::{GUID, IUnknown, PCWSTR};
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, RPC_E_TOO_LATE, SysStringLen};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoInitializeSecurity, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_DEFAULT, RPC_C_IMP_LEVEL_IMPERSONATE,
    SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayCreateVector, SafeArrayUnaccessData,
};
use windows::Win32::System::Variant::{
    VariantClear, VariantInit, VARENUM, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_ARRAY,
    VT_BOOL, VT_BSTR, VT_I4, VT_I8, VT_R8, VT_UI1, VT_UI4,
};
use windows::Win32::System::Wmi::{
    IEnumWbemClassObject, IWbemClassObject, IWbemContext, IWbemLocator, IWbemServices,
    WBEM_FLAG_FORWARD_ONLY, WBEM_GENERIC_FLAG_TYPE, WBEM_INFINITE,
};

/// `CLSID_WbemLocator`: the WMI service locator.
const CLSID_WBEM_LOCATOR: GUID = GUID::from_values(
    0x4590_f811,
    0x1d3a,
    0x11d0,
    [0x89, 0x1f, 0x00, 0xaa, 0x00, 0x4b, 0x2e, 0x24],
);

windows::core::link!("oleaut32.dll" "system" fn SafeArrayGetLBound(psa: *mut core::ffi::c_void, lbound: *mut i32) -> windows::core::HRESULT);
windows::core::link!("oleaut32.dll" "system" fn SafeArrayGetUBound(psa: *mut core::ffi::c_void, ubound: *mut i32) -> windows::core::HRESULT);
windows::core::link!("oleaut32.dll" "system" fn SafeArrayGetElement(psa: *mut core::ffi::c_void, lindex: i32, pv: *mut core::ffi::c_void) -> windows::core::HRESULT);

/// Sets up process-wide COM security exactly once.
static COM_SECURITY: Once = Once::new();

/// A value read out of a WMI property.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Text(String),
    Number(f64),
    Bool(bool),
    List(Vec<String>),
}

/// A parameter of a WMI method.
#[derive(Debug, Clone)]
pub enum Param {
    /// A number, for the parameters the method takes as a 32-bit integer.
    Unsigned(u32),
    /// A run of bytes, for the parameters the method takes as an array.
    Bytes(Vec<u8>),
}

impl Value {
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Value::Text(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            Value::Number(n) => Some(*n != 0.0),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[String]> {
        match self {
            Value::List(items) => Some(items),
            _ => None,
        }
    }
}

/// A connected WMI namespace.
pub struct Wmi {
    services: IWbemServices,
}

impl Wmi {
    /// Connect to a namespace such as `root\dcim\sysman\biosattributes`.
    ///
    /// The apartment is initialised once per thread and stays alive for the lifetime of
    /// the value, so callers should keep one `Wmi` per namespace.
    pub fn connect(namespace: &str) -> Result<Wmi, String> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            if hr.is_err() && hr != RPC_E_CHANGED_MODE {
                return Err(format!("CoInitializeEx failed: {hr:?}"));
            }
        }
        init_com_security();

        unsafe {
            let locator: IWbemLocator = CoCreateInstance(
                &CLSID_WBEM_LOCATOR,
                None::<&IUnknown>,
                CLSCTX_INPROC_SERVER,
            )
            .map_err(|e| format!("CoCreateInstance(WbemLocator) failed: {e}"))?;

            let ns = windows::core::BSTR::from(namespace);
            let services = locator
                .ConnectServer(
                    &ns,
                    &windows::core::BSTR::new(),
                    &windows::core::BSTR::new(),
                    &windows::core::BSTR::new(),
                    0,
                    &windows::core::BSTR::new(),
                    None::<&IWbemContext>,
                )
                .map_err(|e| format!("ConnectServer({namespace}) failed: {e}"))?;

            Ok(Wmi { services })
        }
    }

    /// Run a WQL query and read the named properties off every instance.
    ///
    /// WMI has no way to list an instance's property names, so the caller has to name
    /// the properties it is interested in. Missing properties are simply absent from
    /// the returned map.
    pub fn query(
        &self,
        wql: &str,
        properties: &[&str],
    ) -> Result<Vec<HashMap<String, Value>>, String> {
        unsafe {
            let language = windows::core::BSTR::from("WQL");
            let query = windows::core::BSTR::from(wql);
            // Semi-synchronous enumeration: the provider runs the query and hands the
            // rows over as they are asked for. `WBEM_FLAG_RETURN_IMMEDIATELY` would
            // make the enumerator fully asynchronous, and the first `Next` call would
            // routinely come back empty.
            let flags = WBEM_FLAG_FORWARD_ONLY;
            let enumerator: IEnumWbemClassObject = self
                .services
                .ExecQuery(&language, &query, flags, None::<&IWbemContext>)
                .map_err(|e| format!("ExecQuery({wql}) failed: {e}"))?;

            let mut out = Vec::new();
            let mut batch: [Option<IWbemClassObject>; 32] = core::array::from_fn(|_| None);
            loop {
                let mut returned = 0u32;
                let hr = enumerator.Next(WBEM_INFINITE, &mut batch, &mut returned);
                if hr.is_err() {
                    if out.is_empty() {
                        return Err(format!("WMI enumeration of {wql} failed: {hr:?}"));
                    }
                    break;
                }
                for slot in batch.iter_mut().take(returned as usize) {
                    let Some(obj) = slot.take() else { continue };
                    let mut map = HashMap::new();
                    for prop in properties {
                        if let Some(value) = read_property(&obj, prop) {
                            map.insert((*prop).to_string(), value);
                        }
                    }
                    out.push(map);
                }
                // A short buffer means the enumeration is finished.
                if returned < batch.len() as u32 {
                    break;
                }
            }
            Ok(out)
        }
    }

    /// Call a method on the first instance a query returns.
    ///
    /// The input parameters are put together the way the WMI documentation
    /// describes: the class is asked for the method's signature, an instance
    /// of that signature is created, and the parameters are put on it. The
    /// object that comes back holds the method's output parameters.
    pub fn call_method(
        &self,
        wql: &str,
        method: &str,
        parameters: &[(&str, Param)],
    ) -> Result<IWbemClassObject, String> {
        unsafe {
            let instance = self.first(wql)?;
            let class_name = read_text(&instance, "__CLASS")
                .ok_or_else(|| format!("{wql} did not say what class it is"))?;
            let class = self.class(&class_name)?;

            // The method's signature: the class of the input parameters and
            // the class of the output parameters.
            //
            // The object that comes back is the input-parameter object itself:
            // the parameters are put straight on to it. Spawning an instance
            // of it does not work: the provider then refuses the parameters
            // with `WBEM_E_INVALID_CLASS`.
            let mut input: Option<IWbemClassObject> = None;
            class
                .GetMethod(
                    PCWSTR::from_raw(wide_string(method).as_ptr()),
                    0,
                    &mut input,
                    std::ptr::null_mut(),
                )
                .map_err(|e| format!("the class {class_name} has no method {method}: {e}"))?;
            let input = input.ok_or_else(|| format!("the method {method} takes no parameters"))?;

            for (name, value) in parameters {
                let mut variant = match value {
                    Param::Unsigned(number) => number_variant(*number),
                    Param::Bytes(bytes) => bytes_variant(bytes),
                };
                input
                    .Put(PCWSTR::from_raw(wide_string(name).as_ptr()), 0, &variant, 0)
                    .map_err(|e| format!("could not set the parameter {name}: {e}"))?;
                let _ = VariantClear(&mut variant);
            }

            // The method is called on the instance, so the path of the
            // instance is needed.
            let path = read_text(&instance, "__PATH")
                .ok_or_else(|| format!("{wql} did not say where its instance is"))?;
            let mut output: Option<IWbemClassObject> = None;
            self.services
                .ExecMethod(
                    &windows::core::BSTR::from(path),
                    &windows::core::BSTR::from(method),
                    WBEM_GENERIC_FLAG_TYPE(0),
                    None::<&IWbemContext>,
                    Some(&input),
                    Some(&mut output),
                    None,
                )
                .map_err(|e| format!("the method {method} failed: {e}"))?;
            output.ok_or_else(|| format!("the method {method} returned nothing"))
        }
    }

    /// The first instance a query returns.
    fn first(&self, wql: &str) -> Result<IWbemClassObject, String> {
        unsafe {
            let language = windows::core::BSTR::from("WQL");
            let query = windows::core::BSTR::from(wql);
            let enumerator: IEnumWbemClassObject = self
                .services
                .ExecQuery(&language, &query, WBEM_FLAG_FORWARD_ONLY, None::<&IWbemContext>)
                .map_err(|e| format!("ExecQuery({wql}) failed: {e}"))?;
            let mut batch: [Option<IWbemClassObject>; 1] = [None];
            let mut returned = 0u32;
            let outcome = enumerator.Next(WBEM_INFINITE, &mut batch, &mut returned);
            if outcome.is_err() {
                return Err(format!("WMI enumeration of {wql} failed: {outcome:?}"));
            }
            batch[0]
                .take()
                .ok_or_else(|| format!("{wql} returned no instances"))
        }
    }

    /// The class a name refers to, as a class object rather than an instance.
    fn class(&self, name: &str) -> Result<IWbemClassObject, String> {
        unsafe {
            let mut object: Option<IWbemClassObject> = None;
            self.services
                .GetObject(
                    &windows::core::BSTR::from(name),
                    WBEM_GENERIC_FLAG_TYPE(0),
                    None::<&IWbemContext>,
                    Some(&mut object),
                    None,
                )
                .map_err(|e| format!("could not read the class {name}: {e}"))?;
            object.ok_or_else(|| format!("the class {name} could not be read"))
        }
    }
}

/// Configure process-wide COM security.
///
/// WMI's provider hosts check the impersonation level of the caller, and COM's
/// built-in default is anonymous. Without this call every query against a
/// provider-backed class fails with `WBEM_E_ACCESS_DENIED`.
fn init_com_security() {
    COM_SECURITY.call_once(|| unsafe {
        let hr = CoInitializeSecurity(
            None,
            -1,
            None,
            None,
            RPC_C_AUTHN_LEVEL_DEFAULT,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
            None,
        );
        // `RPC_E_TOO_LATE` just means somebody else got here first, which is fine.
        if let Err(e) = hr {
            if e.code() != RPC_E_TOO_LATE {
                eprintln!("otter-powerd: CoInitializeSecurity failed: {e}");
            }
        }
    });
}

/// Read a run of bytes off an object.
///
/// Some of the firmware's answers are arrays of bytes rather than numbers.
pub unsafe fn read_bytes(obj: &IWbemClassObject, name: &str) -> Option<Vec<u8>> {
    let mut variant = VariantInit();
    let wide = wide_string(name);
    if obj
        .Get(PCWSTR::from_raw(wide.as_ptr()), 0, &mut variant, None, None)
        .is_err()
    {
        VariantClear(&mut variant).ok();
        return None;
    }
    let bytes = read_byte_array(&variant);
    VariantClear(&mut variant).ok();
    bytes
}

/// Read a string property off an object.
unsafe fn read_text(obj: &IWbemClassObject, name: &str) -> Option<String> {
    match read_property(obj, name) {
        Some(Value::Text(text)) => Some(text),
        _ => None,
    }
}

/// The variant's own fields, so that they can be written.
///
/// The generated `VARIANT` is a union of unions, and the middle one is
/// wrapped in `ManuallyDrop`, which cannot be written through directly.
unsafe fn payload(variant: &mut VARIANT) -> &mut VARIANT_0_0 {
    &mut *(&mut variant.Anonymous as *mut VARIANT_0 as *mut VARIANT_0_0)
}

/// A variant holding a number.
///
/// The variant is tagged as a signed 32-bit number, even when the parameter
/// is documented as unsigned. The Dell diagnostics provider types its
/// parameters as `sint32` behind the scenes and refuses an unsigned variant
/// with `WBEM_E_INVALID_CLASS` (0x80041005).
unsafe fn number_variant(value: u32) -> VARIANT {
    let mut variant = VariantInit();
    let inner = payload(&mut variant);
    inner.vt = VT_I4;
    inner.Anonymous.lVal = value as i32;
    variant
}

/// A variant holding a run of bytes.
///
/// The bytes are put into a one dimensional array of bytes, which is how WMI
/// carries an array of unsigned bytes.
unsafe fn bytes_variant(bytes: &[u8]) -> VARIANT {
    let mut variant = VariantInit();
    let array = SafeArrayCreateVector(VT_UI1, 0, bytes.len() as u32);
    if array.is_null() {
        return variant;
    }
    {
        let inner = payload(&mut variant);
        inner.vt = VARENUM(VT_ARRAY.0 | VT_UI1.0);
        inner.Anonymous.parray = array;
    }

    let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
    if SafeArrayAccessData(array, &mut data).is_ok() && !data.is_null() {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data as *mut u8, bytes.len());
        let _ = SafeArrayUnaccessData(array);
    }
    variant
}

/// Interpret a `SAFEARRAY` of bytes.
unsafe fn read_byte_array(variant: &VARIANT) -> Option<Vec<u8>> {
    let vt = variant.Anonymous.Anonymous.vt.0;
    if vt & 0x0fff != VT_UI1.0 {
        return None;
    }
    let payload: &VARIANT_0_0_0 = &variant.Anonymous.Anonymous.Anonymous;
    let array = payload.parray;
    if array.is_null() {
        return None;
    }

    let header = &*(array as *const SAFEARRAY);
    if header.cDims != 1 {
        return None;
    }
    let bound = header.rgsabound[0];
    let count = bound.cElements as usize;
    let lower = bound.lLbound;

    let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
    if SafeArrayAccessData(array, &mut data).is_err() || data.is_null() {
        return None;
    }

    let bytes = data as *const u8;
    let mut out = Vec::with_capacity(count);
    for index in 0..count {
        let slot = lower as isize + index as isize;
        if slot < 0 {
            continue;
        }
        out.push(*bytes.offset(slot));
    }
    let _ = SafeArrayUnaccessData(array);
    Some(out)
}

/// Read one property off an object.
unsafe fn read_property(obj: &IWbemClassObject, name: &str) -> Option<Value> {
    let mut variant = VariantInit();
    let wide = wide_string(name);
    let result = obj.Get(
        PCWSTR::from_raw(wide.as_ptr()),
        0,
        &mut variant,
        None,
        None,
    );
    if result.is_err() {
        VariantClear(&mut variant).ok();
        return None;
    }
    let value = read_value(&variant);
    VariantClear(&mut variant).ok();
    value
}

/// Interpret a `VARIANT`.
unsafe fn read_value(variant: &VARIANT) -> Option<Value> {
    let vt: VARENUM = variant.Anonymous.Anonymous.vt;
    // The type of an array variant is `VT_ARRAY` OR-ed with the element type, so a
    // `string[]` arrives as 0x2008 rather than 0x2000.
    if vt.0 & VT_ARRAY.0 != 0 {
        return read_string_array(variant);
    }
    let payload: &VARIANT_0_0_0 = &variant.Anonymous.Anonymous.Anonymous;
    match vt {
        VT_BSTR => {
            let text = payload.bstrVal.to_string();
            if text.is_empty() {
                None
            } else {
                Some(Value::Text(text))
            }
        }
        VT_I4 => Some(Value::Number(payload.lVal as f64)),
        VT_UI4 => Some(Value::Number(payload.ulVal as f64)),
        VT_I8 => Some(Value::Number(payload.llVal as f64)),
        VT_R8 => Some(Value::Number(payload.dblVal)),
        VT_BOOL => Some(Value::Bool(payload.boolVal.0 != 0)),
        _ => None,
    }
}

/// Interpret a `SAFEARRAY` of strings.
unsafe fn read_string_array(variant: &VARIANT) -> Option<Value> {
    let vt = variant.Anonymous.Anonymous.vt.0;
    if vt & 0x0fff != VT_BSTR.0 {
        return None;
    }
    let payload: &VARIANT_0_0_0 = &variant.Anonymous.Anonymous.Anonymous;
    // For a plain `VT_ARRAY` variant the union member is `parray`, a `SAFEARRAY*`.
    // (`pparray` is the `VT_ARRAY | VT_BYREF` form and is a `SAFEARRAY**`.)
    let array = payload.parray;
    if array.is_null() {
        return None;
    }

    // `SafeArrayGetLBound` refuses the arrays WMI hands out, so the bounds are taken
    // from the array header and the elements are read through `SafeArrayAccessData`.
    let header = &*(array as *const SAFEARRAY);
    if header.cDims != 1 {
        return None;
    }
    let bound = header.rgsabound[0];
    let count = bound.cElements as usize;
    let lower = bound.lLbound;
    if count == 0 {
        return None;
    }

    let mut data: *mut core::ffi::c_void = core::ptr::null_mut();
    if SafeArrayAccessData(array, &mut data).is_err() || data.is_null() {
        return None;
    }

    let mut items = Vec::with_capacity(count);
    let elements = data as *const *const u16;
    for index in 0..count {
        let slot = lower as isize + index as isize;
        if slot < 0 {
            continue;
        }
        let ptr = *elements.offset(slot);
        if ptr.is_null() {
            continue;
        }
        // The array owns these strings, so the BSTR must not be freed.
        let bstr = std::mem::ManuallyDrop::new(windows::core::BSTR::from_raw(ptr));
        let length = SysStringLen(&bstr) as usize;
        if length == 0 {
            continue;
        }
        let slice = std::slice::from_raw_parts(ptr, length);
        items.push(String::from_utf16_lossy(slice));
    }
    let _ = SafeArrayUnaccessData(array);

    if items.is_empty() {
        None
    } else {
        Some(Value::List(items))
    }
}

/// A null terminated UTF-16 buffer.
fn wide_string(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
