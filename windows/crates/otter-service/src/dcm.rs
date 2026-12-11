//! Dell BIOS attributes through DCMS.
//!
//! The Precision's platform profile is the BIOS attribute `ThermalManagement` in the
//! `root\dcim\sysman\biosattributes` WMI namespace. Dell Optimizer writes exactly the
//! same attribute through exactly the same namespace, so this is the vendor-supported
//! path; we just talk to it directly instead of through the Optimizer GUI.
//!
//! Reading needs Administrator rights. Writing needs them too, and there are two
//! ways in:
//!
//! * Dell Optimizer ships a command line, `do-cli.exe`, which sets the same
//!   attribute. It goes through Dell's own service, which already holds whatever
//!   the machine's credentials are. This is the route that works.
//! * `BIOSAttributeInterface.SetAttribute` goes straight to the firmware, and the
//!   firmware refuses the change unless the BIOS admin password is supplied with
//!   it. On a machine where an admin password is set (which this one is), this
//!   route answers "not supported" and nothing is changed. It is kept as a
//!   fallback for a machine with no admin password, where it needs no help from
//!   Dell's software at all.
//!
//! The `Status` output of `SetAttribute` is the one that tells the truth: the
//! method's own return value is always true, whether the change happened or not.

use std::ffi::OsStr;
use std::path::PathBuf;

use crate::util;
use crate::wmi::Value;

/// The WMI namespace holding the BIOS attributes.
pub const NAMESPACE: &str = r"root\dcim\sysman\biosattributes";

/// The attribute that carries the platform profile.
pub const THERMAL_MANAGEMENT: &str = "ThermalManagement";

/// Dell Optimizer's command line, below the Program Files folder.
const OPTIMIZER_CLI: &str = r"Dell\DellOptimizer\do-cli.exe";

/// The full path of Dell Optimizer's command line.
///
/// The Program Files folder comes from the environment, because it is not on
/// the C: drive on every machine.
fn optimizer_cli() -> PathBuf {
    optimizer_cli_under(std::env::var_os("ProgramFiles").as_deref())
}

/// The command line's path below a given Program Files folder.
fn optimizer_cli_under(program_files: Option<&OsStr>) -> PathBuf {
    program_files
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
        .join(OPTIMIZER_CLI)
}

/// Whether Dell Optimizer is installed.
///
/// Its command line is the only route to the platform profile that works on a
/// machine whose firmware asks for an administrator password. Without it, the
/// firmware is asked directly, and the firmware says no.
pub fn optimizer_installed() -> bool {
    optimizer_cli().is_file()
}

/// The name Dell Optimizer gives the thermal mode setting.
const OPTIMIZER_THERMAL_MODE: &str = "SystemPowerConfiguration.ThermalMode";

/// How long Dell Optimizer's command line is given to finish.
///
/// It normally takes a few seconds, because it waits for the firmware.
const OPTIMIZER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// One BIOS attribute.
#[derive(Debug, Clone)]
pub struct Attribute {
    pub name: String,
    pub current: Option<String>,
    pub possible: Vec<String>,
    pub read_only: bool,
}

/// Read every enumeration attribute in the namespace.
pub fn read_attributes() -> Result<Vec<Attribute>, String> {
    let wmi = crate::wmi::Wmi::connect(NAMESPACE)?;
    let rows = wmi.query(
        "SELECT AttributeName, CurrentValue, PossibleValue, ReadOnly FROM EnumerationAttribute",
        &["AttributeName", "CurrentValue", "PossibleValue", "ReadOnly"],
    )?;

    let mut out = Vec::new();
    for row in rows {
        let Some(name) = row.get("AttributeName").and_then(Value::as_text) else {
            continue;
        };
        out.push(Attribute {
            name: name.to_string(),
            current: row
                .get("CurrentValue")
                .and_then(Value::as_text)
                .map(str::to_string),
            possible: row
                .get("PossibleValue")
                .and_then(Value::as_list)
                .map(|items| items.to_vec())
                .unwrap_or_default(),
            read_only: row
                .get("ReadOnly")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        });
    }
    Ok(out)
}

/// Read one attribute by name.
///
/// The namespace holds a hundred and thirty odd enumeration attributes, and
/// asking the provider for all of them takes a second or two. Asking for one
/// by name is much quicker, and the panel only ever wants one.
pub fn read_attribute(name: &str) -> Result<Option<Attribute>, String> {
    let wmi = crate::wmi::Wmi::connect(NAMESPACE)?;
    let rows = wmi.query(
        &format!(
            "SELECT AttributeName, CurrentValue, PossibleValue, ReadOnly FROM EnumerationAttribute WHERE AttributeName = '{name}'"
        ),
        &["AttributeName", "CurrentValue", "PossibleValue", "ReadOnly"],
    )?;

    Ok(rows.into_iter().find_map(|row| {
        let attribute_name = row.get("AttributeName").and_then(Value::as_text)?;
        Some(Attribute {
            name: attribute_name.to_string(),
            current: row
                .get("CurrentValue")
                .and_then(Value::as_text)
                .map(str::to_string),
            possible: row
                .get("PossibleValue")
                .and_then(Value::as_list)
                .map(|items| items.to_vec())
                .unwrap_or_default(),
            read_only: row
                .get("ReadOnly")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }))
}

/// Read the current value of one attribute.
pub fn read(name: &str) -> Result<Option<String>, String> {
    Ok(read_attribute(name)?.and_then(|attribute| attribute.current))
}

/// Write a new value to one attribute.
///
/// `SecHandle` must be an empty array and `SecHndCount` must be zero; anything else is
/// rejected by the provider.
///
/// The method's own return value is always true, whether the change happened or not.
/// The truth is in the `Status` output parameter, so that is what is checked here:
/// 0 success, 1 failed, 2 invalid parameter, 3 access denied, 4 not supported,
/// 5 memory error, 6 protocol error.
///
/// This route needs the BIOS admin password on a machine that has one, and the
/// firmware will not take one through this method without it being configured
/// for it. [`write_thermal_mode`] is the route that works in that case.
pub fn write(name: &str, value: &str) -> Result<(), String> {
    let script = format!(
        "$ErrorActionPreference = 'Stop'
$ns = '{NAMESPACE}'
$iface = Get-CimInstance -Namespace $ns -ClassName BIOSAttributeInterface
$r = Invoke-CimMethod -InputObject $iface -MethodName SetAttribute -Arguments @{{
  AttributeName = '{name}'
  AttributeValue = '{value}'
  SecHandle = @()
  SecHndCount = 0
  SecType = 0
}}
$status = $r.PSObject.Properties['Status'].Value
if ($status -ne 0) {{
  $meaning = switch ($status) {{
    0 {{ 'success' }}
    1 {{ 'the firmware refused the change' }}
    2 {{ 'invalid parameter' }}
    3 {{ 'access denied' }}
    4 {{ 'not supported' }}
    5 {{ 'memory error' }}
    6 {{ 'protocol error' }}
    default {{ 'unknown' }}
  }}
  throw ('the BIOS answered status ' + $status + ' (' + $meaning + ')')
}}
if (-not $r.ReturnValue) {{ throw ('SetAttribute returned ' + $r.ReturnValue) }}
Write-Output 'OK'
"
    );
    let output = util::powershell(&script)?;
    if !output.ok() {
        let text = format!("{}{}", output.stdout, output.stderr);
        return Err(firmware_message(&text)
            .unwrap_or_else(|| fallback_message(&text))
            .to_string());
    }
    Ok(())
}

/// What the firmware said, without the noise around it.
///
/// The firmware's answer comes back as PowerShell's XML, which is mostly
/// noise. The sentence the script threw is in it, and that is what is worth
/// showing.
fn firmware_message(text: &str) -> Option<String> {
    const MARKER: &str = "the BIOS answered status";
    let start = text.find(MARKER)?;
    let rest = &text[start..];
    // The sentence ends where the XML does.
    let end = rest.find('<').unwrap_or(rest.len());
    let message = rest[..end]
        .replace("_x000D__x000A_", " ")
        .replace("_x000D_", " ")
        .replace("_x000A_", " ");
    let message = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if message.is_empty() {
        None
    } else {
        Some(message)
    }
}

/// What to say when the firmware's own words cannot be found.
///
/// The XML is stripped of its tags, so that what is left is a sentence
/// rather than a wall of markup.
fn fallback_message(text: &str) -> String {
    let mut cleaned = String::new();
    let mut inside = false;
    for c in text.chars() {
        match c {
            '<' => inside = true,
            '>' => inside = false,
            _ if !inside => cleaned.push(c),
            _ => {}
        }
    }
    let cleaned = cleaned
        .replace("_x000D__x000A_", " ")
        .replace("_x000D_", " ")
        .replace("_x000A_", " ");
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        "the firmware said nothing".to_string()
    } else {
        cleaned
    }
}

/// Change the thermal profile through Dell Optimizer's own command line.
///
/// The command is
///
/// ```text
/// do-cli.exe /configure -name=SystemPowerConfiguration.ThermalMode -value=Quiet
/// ```
///
/// and it answers with `SuccessResult` when it has worked. It needs to run as
/// an administrator, which the helper service does.
///
/// The change is read back afterwards, because a command that reports success
/// is not always a change the firmware has taken.
pub fn write_thermal_mode(value: &str) -> Result<(), String> {
    if !optimizer_installed() {
        // No Dell Optimizer on this machine, so the WMI route is the only one
        // left. It works on a machine with no BIOS admin password.
        return write(THERMAL_MANAGEMENT, value);
    }

    let cli = optimizer_cli();
    let output = util::run_with_timeout(
        &cli.to_string_lossy(),
        &[
            "/configure",
            &format!("-name={OPTIMIZER_THERMAL_MODE}"),
            &format!("-value={value}"),
        ],
        OPTIMIZER_TIMEOUT,
    )?;

    let text = format!("{}{}", output.stdout, output.stderr);
    if !text.contains("SuccessResult") {
        let detail = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with("Program exited"))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(if detail.is_empty() {
            format!("Dell Optimizer refused the thermal mode \"{value}\"")
        } else {
            format!("Dell Optimizer refused the thermal mode \"{value}\": {detail}")
        });
    }

    // Read the attribute back. The command reports what it did; the attribute
    // says what the machine is actually running. The firmware takes a moment
    // to catch up, so this is asked a few times before giving up.
    let mut last = String::new();
    for _ in 0..30 {
        match read(THERMAL_MANAGEMENT) {
            Ok(Some(current)) => {
                if equivalents(&current, value) {
                    return Ok(());
                }
                last = current;
            }
            Ok(None) => last = "nothing".to_string(),
            Err(e) => last = e,
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }

    Err(format!(
        "the thermal mode was set to \"{value}\" but the BIOS still reports \"{last}\""
    ))
}

/// Whether two spellings of a thermal profile mean the same thing.
///
/// The BIOS attribute calls the top profile `UltraPerformance`; Dell's command
/// line calls it `Ultra`.
fn equivalents(bios_value: &str, optimizer_value: &str) -> bool {
    match (bios_value, optimizer_value) {
        ("UltraPerformance", "Ultra") => true,
        (a, b) => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the firmware's refusal looks like when it comes back as PowerShell
    /// writes it.
    const REFUSAL: &str = concat!(
        "#< CLIXML\r\n",
        "<Objs Version=\"1.1.0.1\" xmlns=\"http://schemas.microsoft.com/powershell/2004/04\">",
        "<S S=\"Error\">the BIOS answered status 4 (not supported)_x000D__x000A_</S>",
        "<S S=\"Error\">At line:23 char:3_x000D__x000A_</S>",
        "</Objs>"
    );

    /// The firmware's sentence is taken out of the markup around it.
    #[test]
    fn the_firmwares_sentence_is_taken_out_of_the_markup() {
        assert_eq!(
            firmware_message(REFUSAL),
            Some("the BIOS answered status 4 (not supported)".to_string())
        );
    }

    /// Output that holds no such sentence gives nothing.
    #[test]
    fn output_without_a_sentence_gives_nothing() {
        assert_eq!(firmware_message("the class BIOSAttributeInterface has no method"), None);
        assert_eq!(firmware_message(""), None);
    }

    /// When the sentence is not there, the markup is taken out and what is
    /// left is said instead.
    #[test]
    fn the_markup_is_taken_out_when_there_is_no_sentence() {
        let message = fallback_message("<Objs><S S=\"Error\">the namespace could not be found</S></Objs>");
        assert_eq!(message, "the namespace could not be found");
    }

    /// Output that says nothing at all says so.
    #[test]
    fn silence_is_reported_as_silence() {
        assert_eq!(fallback_message("   \r\n  "), "the firmware said nothing");
    }

    /// The command line is looked for below the Program Files folder the
    /// machine has, not below a fixed drive.
    #[test]
    fn the_optimizer_is_found_below_program_files() {
        let path = optimizer_cli_under(Some(OsStr::new(r"D:\Apps")));
        assert_eq!(path, PathBuf::from(r"D:\Apps\Dell\DellOptimizer\do-cli.exe"));
    }

    /// Without the variable, the usual folder is assumed.
    #[test]
    fn the_usual_folder_is_assumed_without_the_variable() {
        let path = optimizer_cli_under(None);
        assert_eq!(path, PathBuf::from(r"C:\Program Files\Dell\DellOptimizer\do-cli.exe"));
    }
}
