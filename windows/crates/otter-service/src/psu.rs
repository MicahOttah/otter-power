//! The adapter's rated output, through the machine's own firmware.
//!
//! Windows exposes no way to read the power supply's rating: not SMBIOS, not
//! the battery class, not the registry, not the power plan. Dell's firmware
//! does answer, but only through one of its own WMI methods, which take the
//! request as a set of registers.
//!
//! The request is the one Dell's own code sends when it asks the charger for
//! its design power: the A3 command, with the sub-command 0x24 in the low
//! byte of the first register and 0x06 in the second. The answer comes back
//! in the same first register, and holds the rating in watts.

use crate::wmi::{self, Param, Wmi};

/// The namespace Dell's diagnostics live in.
const NAMESPACE: &str = r"root\dcim\sysman\diagnostics";

/// The class that carries the diagnostics.
const CLASS: &str = "LegacyDiags";

/// The method that runs a command.
const METHOD: &str = "Execute";

/// The command marker: A3 in the high byte of the first register.
const COMMAND_A3: u8 = 0xA3;
/// The sub-command: the charger and the adaptor.
const SUBCOMMAND_DESIGN_POWER: u8 = 0x24;
/// The second register: 0x06 asks for the static design power.
const REGISTER_SELECT_STATIC: u8 = 0x06;

/// Read the adapter's rated output, in watts.
///
/// The answer is the low word of the first register. A machine whose firmware
/// does not answer gives an error rather than a number.
pub fn read() -> Result<u32, String> {
    let wmi = Wmi::connect(NAMESPACE)?;
    let answer = wmi.call_method(
        &format!("SELECT * FROM {CLASS}"),
        METHOD,
        &[
            ("EaxLen", Param::Unsigned(4)),
            (
                "EaxVal",
                Param::Bytes(vec![COMMAND_A3, SUBCOMMAND_DESIGN_POWER, 0, 0]),
            ),
            ("EbxLen", Param::Unsigned(4)),
            ("EbxVal", Param::Bytes(vec![0, REGISTER_SELECT_STATIC, 0, 0])),
            ("EcxLen", Param::Unsigned(4)),
            ("EcxVal", Param::Bytes(vec![0, 0, 0, 0])),
            ("EdxLen", Param::Unsigned(4)),
            ("EdxVal", Param::Bytes(vec![0, 0, 0, 0])),
        ],
    )?;

    let bytes = unsafe { wmi::read_bytes(&answer, "EaxVal") }
        .ok_or_else(|| "the firmware did not answer with a value".to_string())?;
    decode_watts(&bytes)
}

/// The rating out of the firmware's answer.
///
/// The answer is the first register of the reply, and the rating is its low
/// word: the little-endian pair of bytes that the firmware puts there.
fn decode_watts(bytes: &[u8]) -> Result<u32, String> {
    if bytes.len() < 2 {
        return Err("the firmware's answer was too short to be a rating".to_string());
    }
    let watts = u16::from_le_bytes([bytes[0], bytes[1]]) as u32;
    if watts == 0 {
        return Err("the firmware reports no output for the adapter".to_string());
    }
    Ok(watts)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The answer the firmware gave on this machine, which was 240 W.
    #[test]
    fn the_answer_is_read_out_of_the_low_word() {
        assert_eq!(decode_watts(&[0xF0, 0x00, 0x00, 0x00]), Ok(240));
    }

    /// A short answer is not a rating.
    #[test]
    fn a_short_answer_is_refused() {
        assert!(decode_watts(&[0xF0]).is_err());
        assert!(decode_watts(&[]).is_err());
    }

    /// An answer of zero is not a rating either.
    #[test]
    fn an_answer_of_zero_is_refused() {
        assert!(decode_watts(&[0x00, 0x00, 0x00, 0x00]).is_err());
    }
}
