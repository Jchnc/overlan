//! A program's metadata (`main.npdm`): enough of it to tell a Switch 2
//! program from a Switch one.
//!
//! It holds a signed block of access rights that starts with a signature and
//! a public key. On the Switch those take 0x200 bytes before the block's
//! name (`ACID`); on the Switch 2 they take 0x300. That is also how Lichii
//! tells them apart (`ProgramMetadata::Load`).

/// The most of the file worth reading: real ones are a few kilobytes, and no
/// console loads one bigger than this.
pub(super) const MAX_LEN: u64 = 0x8000;
/// Where the header says the program's own rights start, and where in them
/// its id is.
const OWN_AT: usize = 0x70;
const ID_AT: usize = 0x10;
/// Where the header says the block of access rights starts.
const RIGHTS_AT: usize = 0x78;
/// Where the block's name is, from its start.
const SWITCH_NAME: usize = 0x200;
const SWITCH_2_NAME: usize = 0x300;

/// The program's id.
pub(super) fn program_id(npdm: &[u8]) -> Option<u64> {
    if npdm.get(..4)? != b"META" {
        return None;
    }
    let own = u32::from_le_bytes(npdm.get(OWN_AT..OWN_AT + 4)?.try_into().ok()?);
    let own = usize::try_from(own).ok()?;
    if npdm.get(own..own.checked_add(4)?)? != b"ACI0" {
        return None;
    }
    let at = own.checked_add(ID_AT)?;
    Some(u64::from_le_bytes(
        npdm.get(at..at.checked_add(8)?)?.try_into().ok()?,
    ))
}

/// Whether `npdm` is a Switch 2 program's; `None` when it does not say.
pub(super) fn is_switch2(npdm: &[u8]) -> Option<bool> {
    if npdm.get(..4)? != b"META" {
        return None;
    }
    let rights = u32::from_le_bytes(npdm.get(RIGHTS_AT..RIGHTS_AT + 4)?.try_into().ok()?);
    let rights = usize::try_from(rights).ok()?;
    let named = |at: usize| {
        let at = rights.checked_add(at)?;
        Some(npdm.get(at..at.checked_add(4)?)? == b"ACID")
    };
    if named(SWITCH_NAME)? {
        Some(false)
    } else {
        named(SWITCH_2_NAME)?.then_some(true)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// The metadata of a made-up program.
    pub(in crate::play::switch) fn npdm(switch2: bool) -> Vec<u8> {
        let mut npdm = vec![0u8; 0x80 + SWITCH_2_NAME + 0x40];
        npdm[..4].copy_from_slice(b"META");
        npdm[RIGHTS_AT..RIGHTS_AT + 4].copy_from_slice(&0x80u32.to_le_bytes());
        let name = 0x80 + if switch2 { SWITCH_2_NAME } else { SWITCH_NAME };
        npdm[name..name + 4].copy_from_slice(b"ACID");
        let own = npdm.len();
        npdm[OWN_AT..OWN_AT + 4].copy_from_slice(&u32::try_from(own).unwrap_or(0).to_le_bytes());
        npdm.extend(b"ACI0");
        npdm.extend([0; 0x3C]);
        npdm
    }

    /// The same with its id.
    pub(in crate::play::switch) fn with_id(switch2: bool, id: u64) -> Vec<u8> {
        let mut npdm = npdm(switch2);
        let at = npdm.len() - 0x40 + ID_AT;
        npdm[at..at + 8].copy_from_slice(&id.to_le_bytes());
        npdm
    }

    #[test]
    fn the_programs_id_is_read_where_the_header_says() {
        let id = 0x0400_C3F0_0006_E000;
        assert_eq!(program_id(&with_id(true, id)), Some(id));
        let mut outside = with_id(true, id);
        outside[OWN_AT..OWN_AT + 4].fill(0xFF);
        assert_eq!(program_id(&outside), None);
        assert_eq!(program_id(b"META"), None);
    }

    #[test]
    fn the_signed_block_tells_the_console() {
        assert_eq!(is_switch2(&npdm(true)), Some(true));
        assert_eq!(is_switch2(&npdm(false)), Some(false));
        // Neither place has the name, or there is no such place: unknown.
        let mut neither = npdm(true);
        neither[0x380..0x384].fill(0);
        assert_eq!(is_switch2(&neither), None);
        let mut outside = npdm(true);
        outside[RIGHTS_AT..RIGHTS_AT + 4].fill(0xFF);
        assert_eq!(is_switch2(&outside), None);
        assert_eq!(is_switch2(b"META"), None);
        assert_eq!(is_switch2(&[]), None);
    }
}
