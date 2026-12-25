//! Just enough of the Switch's file formats to tell which keys a game or a
//! system update needs, before the emulator tries and fails.
//!
//! Games and system files are NCAs ("Nintendo Content Archives"). An NCA
//! starts with a header encrypted with AES-128-XTS under the `header_key`,
//! in 0x200-byte sectors whose tweak is the sector number in big-endian.
//! The header says which key generation opens the rest. Games come as an
//! NSP (a PFS0 folder of NCAs) or an XCI (a cartridge image: HFS0 folders,
//! the NCAs in the "secure" one); system updates as a `.zip` of NCAs.
//!
//! Nothing here decrypts more than those headers; [`super::icon`] reads
//! the game's icon on top of this.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use aes::Aes128;
use aes::cipher::KeyInit;
use xts_mode::Xts128;

/// The part of the header read: its two signatures and the fields.
pub(crate) const HEADER_LEN: usize = 0x400;
/// The whole header: the fields and the four section headers.
pub(crate) const FULL_HEADER_LEN: usize = 0xC00;
const SECTOR: usize = 0x200;
/// Folders with more entries than this are not real.
const MAX_ENTRIES: u32 = 4096;
const MAX_NAMES: u32 = 1024 * 1024;

/// What an NCA header says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Header {
    /// The key generation that opens the file (0 for the oldest).
    pub(crate) generation: u8,
    /// The title it belongs to.
    pub(crate) title_id: u64,
}

/// Why a file could not be read.
#[derive(Debug)]
pub(crate) enum Error {
    Io(io::Error),
    /// Not the expected format.
    Format,
    /// The header key does not open the headers.
    WrongKey,
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Decrypts the start of an NCA header in place (`raw` is a whole number
/// of 0x200-byte sectors from the start of the file) and checks it is one.
pub(crate) fn decrypt(header_key: &[u8; 32], raw: &mut [u8]) -> Result<(), Error> {
    let (data_key, tweak_key) = header_key.split_at(16);
    let cipher = Xts128::<Aes128>::new(
        Aes128::new_from_slice(data_key).map_err(|_| Error::WrongKey)?,
        Aes128::new_from_slice(tweak_key).map_err(|_| Error::WrongKey)?,
    );
    cipher.decrypt_area(raw, SECTOR, 0, |sector: u128| sector.to_be_bytes());
    match raw.get(0x200..0x204) {
        Some(b"NCA3" | b"NCA2") => Ok(()),
        _ => Err(Error::WrongKey),
    }
}

/// Reads the fields of a decrypted header.
pub(crate) fn fields(plain: &[u8]) -> Result<Header, Error> {
    let byte = |at: usize| plain.get(at).copied().ok_or(Error::Format);
    let title_id = plain
        .get(0x210..0x218)
        .and_then(|b| b.try_into().ok())
        .map(u64::from_le_bytes)
        .ok_or(Error::Format)?;
    Ok(Header {
        generation: byte(0x206)?.max(byte(0x220)?).saturating_sub(1),
        title_id,
    })
}

/// Decrypts and reads an NCA header (its first [`HEADER_LEN`] bytes).
pub(crate) fn header(header_key: &[u8; 32], raw: &[u8; HEADER_LEN]) -> Result<Header, Error> {
    let mut plain = *raw;
    decrypt(header_key, &mut plain)?;
    fields(&plain)
}

/// One file inside a game image: where it starts and its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) offset: u64,
    pub(crate) size: u64,
    pub(crate) name: String,
}

impl Entry {
    pub(crate) fn is_nca(&self) -> bool {
        self.name.to_ascii_lowercase().ends_with(".nca") && self.size >= FULL_HEADER_LEN as u64
    }
}

/// The files inside a game (`.nsp` or `.xci`), with offsets in it.
pub(crate) fn entries(path: &Path, file: &mut File) -> Result<Vec<Entry>, Error> {
    let is_xci = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("xci"));
    if is_xci {
        xci_entries(file)
    } else {
        folder(file, 0, *b"PFS0")
    }
}

/// The newest key generation the NCAs of a game (`.nsp` or `.xci`) need,
/// and the game's title (the first program's).
pub(crate) fn game(path: &Path, header_key: &[u8; 32]) -> Result<Header, Error> {
    let mut file = File::open(path)?;
    let entries = entries(path, &mut file)?;
    let mut found: Option<Header> = None;
    for entry in entries.iter().filter(|e| e.is_nca()) {
        let mut raw = [0u8; HEADER_LEN];
        file.seek(SeekFrom::Start(entry.offset))?;
        file.read_exact(&mut raw)?;
        let header = header(header_key, &raw)?;
        found = Some(match found {
            None => header,
            Some(seen) => Header {
                generation: seen.generation.max(header.generation),
                title_id: seen.title_id,
            },
        });
    }
    found.ok_or(Error::Format)
}

/// The files of the "secure" partition of a cartridge image.
fn xci_entries(file: &mut File) -> Result<Vec<Entry>, Error> {
    // Some dumps keep the cartridge's key area (0x1000 bytes) in front.
    for base in [0u64, 0x1000] {
        let mut head = [0u8; 0x140];
        file.seek(SeekFrom::Start(base))?;
        if file.read_exact(&mut head).is_err() || &head[0x100..0x104] != b"HEAD" {
            continue;
        }
        let root = base + u64::from_le_bytes(head[0x130..0x138].try_into().map_err(|_| Error::Format)?);
        let partitions = folder(file, root, *b"HFS0")?;
        let secure = partitions
            .iter()
            .find(|e| e.name == "secure")
            .ok_or(Error::Format)?;
        return folder(file, secure.offset, *b"HFS0");
    }
    Err(Error::Format)
}

/// The entries of a PFS0 or HFS0 folder starting at `at`, with absolute
/// offsets.
fn folder(file: &mut File, at: u64, magic: [u8; 4]) -> Result<Vec<Entry>, Error> {
    let mut head = [0u8; 16];
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(&mut head)?;
    if head[..4] != magic {
        return Err(Error::Format);
    }
    let count = u32::from_le_bytes(head[4..8].try_into().map_err(|_| Error::Format)?);
    let names_len = u32::from_le_bytes(head[8..12].try_into().map_err(|_| Error::Format)?);
    if count > MAX_ENTRIES || names_len > MAX_NAMES {
        return Err(Error::Format);
    }
    let entry_len: usize = if magic == *b"HFS0" { 0x40 } else { 0x18 };
    let mut table = vec![0u8; count as usize * entry_len];
    file.read_exact(&mut table)?;
    let mut names = vec![0u8; names_len as usize];
    file.read_exact(&mut names)?;
    let data = at + 16 + table.len() as u64 + u64::from(names_len);
    table
        .chunks_exact(entry_len)
        .map(|raw| {
            let field = |range: std::ops::Range<usize>| -> Result<u64, Error> {
                let bytes = raw.get(range).ok_or(Error::Format)?;
                Ok(match bytes.len() {
                    8 => u64::from_le_bytes(bytes.try_into().map_err(|_| Error::Format)?),
                    _ => u64::from(u32::from_le_bytes(bytes.try_into().map_err(|_| Error::Format)?)),
                })
            };
            let start = usize::try_from(field(16..20)?).map_err(|_| Error::Format)?;
            let name = names.get(start..).ok_or(Error::Format)?;
            let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
            Ok(Entry {
                offset: data + field(0..8)?,
                size: field(8..16)?,
                name: String::from_utf8_lossy(&name[..end]).into_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
pub(super) mod tests {
    use std::io::Write as _;

    use aes::cipher::KeyInit;

    use super::*;

    pub(in crate::play::switch) const KEY: [u8; 32] = [7u8; 32];

    /// An encrypted NCA header of `generation` (0 = oldest).
    pub(in crate::play::switch) fn sealed(generation: u8, title_id: u64) -> [u8; HEADER_LEN] {
        sealed_as(generation, title_id, 0)
    }

    /// An encrypted NCA header of `generation` and content type `kind`.
    pub(in crate::play::switch) fn sealed_as(generation: u8, title_id: u64, kind: u8) -> [u8; HEADER_LEN] {
        let mut plain = [0u8; HEADER_LEN];
        plain[0x200..0x204].copy_from_slice(b"NCA3");
        plain[0x205] = kind;
        plain[0x210..0x218].copy_from_slice(&title_id.to_le_bytes());
        plain[0x220] = generation + 1;
        seal(&mut plain);
        plain
    }

    /// Encrypts the whole sectors of `plain`, an NCA header, in place.
    pub(in crate::play::switch) fn seal(plain: &mut [u8]) {
        let cipher = Xts128::<Aes128>::new(
            Aes128::new_from_slice(&KEY[..16]).unwrap_or_else(|_| unreachable!()),
            Aes128::new_from_slice(&KEY[16..]).unwrap_or_else(|_| unreachable!()),
        );
        cipher.encrypt_area(plain, SECTOR, 0, |sector: u128| sector.to_be_bytes());
    }

    /// A header followed by the rest of a whole NCA header.
    pub(in crate::play::switch) fn padded(header: &[u8; HEADER_LEN]) -> Vec<u8> {
        let mut nca = header.to_vec();
        nca.resize(FULL_HEADER_LEN, 0);
        nca
    }

    /// A PFS0 holding the given files.
    pub(in crate::play::switch) fn pfs0(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut names = Vec::new();
        let mut table = Vec::new();
        let mut offset = 0u64;
        for (name, bytes) in files {
            table.extend_from_slice(&offset.to_le_bytes());
            table.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            table.extend_from_slice(&u32::try_from(names.len()).unwrap_or(0).to_le_bytes());
            table.extend_from_slice(&[0u8; 4]);
            names.extend_from_slice(name.as_bytes());
            names.push(0);
            offset += bytes.len() as u64;
        }
        let mut out = b"PFS0".to_vec();
        out.extend_from_slice(&u32::try_from(files.len()).unwrap_or(0).to_le_bytes());
        out.extend_from_slice(&u32::try_from(names.len()).unwrap_or(0).to_le_bytes());
        out.extend_from_slice(&[0u8; 4]);
        out.extend(table);
        out.extend(names);
        for (_, bytes) in files {
            out.extend_from_slice(bytes);
        }
        out
    }

    #[test]
    fn a_header_tells_its_generation_and_title() {
        let header = header(&KEY, &sealed(0x10, 0x0100_1520_0002_2000));
        assert_eq!(
            header.ok(),
            Some(Header {
                generation: 0x10,
                title_id: 0x0100_1520_0002_2000
            })
        );
        assert!(matches!(
            super::header(&[9u8; 32], &sealed(1, 1)),
            Err(Error::WrongKey)
        ));
    }

    #[test]
    fn a_game_needs_the_newest_generation_of_its_files() -> std::io::Result<()> {
        let path = std::env::temp_dir().join(format!("overlan-nca-{}.nsp", std::process::id()));
        let image = pfs0(&[
            ("a.nca", padded(&sealed(0x02, 0x0100_0000_0000_1000))),
            ("ticket.tik", vec![1, 2, 3]),
            ("b.nca", padded(&sealed(0x0b, 0x0100_0000_0000_1000))),
        ]);
        File::create(&path)?.write_all(&image)?;
        let found = game(&path, &KEY);
        assert_eq!(found.ok().map(|h| h.generation), Some(0x0b));
        std::fs::remove_file(&path)
    }
}
