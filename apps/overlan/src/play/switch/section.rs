//! Reading inside an NCA's sections: their key and their AES-128-CTR
//! encryption, the romfs (a game's "control" files: icon, name, version)
//! and the PFS0 of a "meta" NCA (what a game, update or DLC file is) or of
//! a program (which console it is for).
//!
//! A section's key comes from the NCA's key area (decrypted with
//! `key_area_key_<kind>_<generation>`) or, for a game bought online, from
//! the title key of its ticket (or of `title.keys`), decrypted with
//! `titlekek_<generation>`. The counter of a block is the section's 8-byte
//! counter (big-endian) then the byte offset in the NCA / 16.
//!
//! Only the bytes asked for are read and decrypted, in memory.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use aes::Aes128;
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};

use super::keys::Keys;
use super::nca::{self, Entry};

/// Section encryption: AES-CTR, of the whole section or of all but its
/// hashes (which are not read here).
const CTR: [u8; 2] = [3, 5];
/// Section hash types of a PFS0: a flat hash table, of SHA-256 or, in newer
/// files, SHA3-256.
const FLAT: [u8; 2] = [2, 5];
/// Section hash types of a romfs: hierarchical integrity, the same two.
const INTEGRITY: [u8; 2] = [3, 6];
/// File tables bigger than this are not those of the files read here.
const MAX_TABLE: u64 = 1024 * 1024;
/// A PFS0 of a meta NCA holds one file and a program's about a dozen; more
/// than this is neither.
const MAX_PFS0_FILES: u32 = 64;

/// The AES-CTR key of the sections of the NCA whose decrypted header is
/// `header`, in the game file `file` (whose files are `entries`).
pub(super) fn key(
    header: &[u8],
    keys: &Keys,
    titles: &Keys,
    file: &mut File,
    entries: &[Entry],
) -> Option<[u8; 16]> {
    let generation = nca::fields(header).ok()?.generation;
    let rights_id = header.get(0x230..0x240)?;
    if rights_id.iter().any(|&b| b != 0) {
        let rights = overlan_lobby::to_hex(rights_id);
        let sealed = ticket_key(file, entries, &rights).or_else(|| titles.key(&rights))?;
        let kek = keys.key(&format!("titlekek_{generation:02x}"))?;
        return Some(aes_ecb_decrypt(&kek, sealed));
    }
    let kind = match header.get(0x207)? {
        0 => "application",
        1 => "ocean",
        2 => "system",
        _ => return None,
    };
    let kek = keys.key(&format!("key_area_key_{kind}_{generation:02x}"))?;
    // The third key of the area is the AES-CTR one.
    let sealed: [u8; 16] = header.get(0x320..0x330)?.try_into().ok()?;
    Some(aes_ecb_decrypt(&kek, sealed))
}

/// The (encrypted) title key of a common ticket in the game, if it has one.
fn ticket_key(file: &mut File, entries: &[Entry], rights: &str) -> Option<[u8; 16]> {
    let name = format!("{rights}.tik");
    let ticket = entries.iter().find(|e| e.name.eq_ignore_ascii_case(&name))?;
    let mut raw = [0u8; 0x290];
    read_at(file, ticket.offset, &mut raw)?;
    // RSA-2048 signed tickets put the body at 0x140; type 0 is "common"
    // (the key is not tied to one console).
    let signature = u32::from_le_bytes(raw[..4].try_into().ok()?);
    if signature != 0x0001_0004 || raw[0x281] != 0 {
        return None;
    }
    raw.get(0x180..0x190)?.try_into().ok()
}

/// The first section of an NCA, decrypted on the fly.
pub(super) struct Section<'a> {
    file: &'a File,
    /// Where the NCA starts in the game file.
    base: u64,
    key: &'a [u8; 16],
    upper: [u8; 8],
    /// The section's header (0x200 bytes).
    header: &'a [u8],
    /// Where the section starts in the NCA.
    start: u64,
}

impl<'a> Section<'a> {
    /// The first section of the NCA `entry`, whose decrypted header is
    /// `header`, when it is AES-CTR encrypted.
    pub(super) fn first(file: &'a File, entry: &Entry, header: &'a [u8], key: &'a [u8; 16]) -> Option<Self> {
        let section = header.get(0x400..0x600)?;
        if !CTR.contains(&section[0x04]) {
            return None;
        }
        let start = u64::from(u32::from_le_bytes(header.get(0x240..0x244)?.try_into().ok()?)) * 0x200;
        // The section's own counter, stored little-endian, is the counter's
        // upper half in big-endian.
        let mut upper: [u8; 8] = section.get(0x140..0x148)?.try_into().ok()?;
        upper.reverse();
        Some(Self {
            file,
            base: entry.offset,
            key,
            upper,
            header: section,
            start,
        })
    }

    /// A file of the section's romfs, chosen by `pick` from the names in
    /// its file table, and the bytes `range` of it (all of it, up to `max`
    /// bytes, when `range` is `None`).
    pub(super) fn romfs_file(
        &self,
        pick: impl Fn(&[(&[u8], u64, u64)]) -> Option<usize>,
        range: Option<(u64, u64)>,
        max: u64,
    ) -> Option<Vec<u8>> {
        if !INTEGRITY.contains(&self.header[0x03]) {
            return None;
        }
        // The last level of the integrity tree is the romfs itself.
        let romfs = self.start + u64::from_le_bytes(self.header.get(0x90..0x98)?.try_into().ok()?);
        let head = self.read(romfs, 0x50)?;
        let field =
            |at: usize| -> Option<u64> { Some(u64::from_le_bytes(head.get(at..at + 8)?.try_into().ok()?)) };
        let (table_at, table_len, data_at) = (field(0x38)?, field(0x40)?, field(0x48)?);
        if table_len > MAX_TABLE {
            return None;
        }
        let table = self.read(romfs + table_at, table_len)?;
        let files = romfs_files(&table);
        let (_, offset, size) = files.get(pick(&files)?)?;
        let (from, len) = match range {
            Some((from, len)) if from.checked_add(len)? <= *size => (from, len),
            Some(_) => return None,
            None => (0, *size),
        };
        if len > max {
            return None;
        }
        self.read(romfs + data_at + offset + from, len)
    }

    /// The first file of the section's PFS0 whose name ends with `suffix`,
    /// up to `max` bytes of it.
    pub(super) fn pfs0_file(&self, suffix: &str, max: u64) -> Option<Vec<u8>> {
        if !FLAT.contains(&self.header[0x03]) {
            return None;
        }
        // The flat hash table is the first layer, the PFS0 the second.
        let pfs0 = self.start + u64::from_le_bytes(self.header.get(0x40..0x48)?.try_into().ok()?);
        let head = self.read(pfs0, 16)?;
        if head.get(..4)? != b"PFS0" {
            return None;
        }
        let count = u32::from_le_bytes(head.get(4..8)?.try_into().ok()?);
        let names_len = u32::from_le_bytes(head.get(8..12)?.try_into().ok()?);
        if count > MAX_PFS0_FILES || u64::from(names_len) > MAX_TABLE {
            return None;
        }
        let table_len = u64::from(count) * 0x18;
        let table = self.read(pfs0 + 16, table_len + u64::from(names_len))?;
        let (entries, names) = table.split_at(usize::try_from(table_len).ok()?);
        let data = pfs0 + 16 + table_len + u64::from(names_len);
        for raw in entries.as_chunks::<0x18>().0 {
            let offset = u64::from_le_bytes(raw[0..8].try_into().ok()?);
            let size = u64::from_le_bytes(raw[8..16].try_into().ok()?);
            let name_at = usize::try_from(u32::from_le_bytes(raw[16..20].try_into().ok()?)).ok()?;
            let name = names.get(name_at..)?;
            let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
            if name.to_ascii_lowercase().ends_with(suffix.as_bytes()) {
                return self.read(data + offset, size.min(max));
            }
        }
        None
    }

    /// Reads and decrypts `len` bytes at `at` (an offset in the NCA).
    fn read(&self, at: u64, len: u64) -> Option<Vec<u8>> {
        // CTR works on whole 16-byte blocks: start at the block of `at`.
        let start = at - at % 16;
        let span = usize::try_from(at - start + len).ok()?;
        let mut bytes = vec![0u8; span.div_ceil(16) * 16];
        let mut file = self.file;
        file.seek(SeekFrom::Start(self.base + start)).ok()?;
        if read_up_to(file, &mut bytes)? < span {
            return None;
        }
        let cipher = Aes128::new(GenericArray::from_slice(self.key));
        for (index, block) in bytes.as_chunks_mut::<16>().0.iter_mut().enumerate() {
            let mut counter = [0u8; 16];
            counter[..8].copy_from_slice(&self.upper);
            counter[8..].copy_from_slice(&(start / 16 + index as u64).to_be_bytes());
            let mut stream = GenericArray::from(counter);
            cipher.encrypt_block(&mut stream);
            for (byte, mask) in block.iter_mut().zip(stream) {
                *byte ^= mask;
            }
        }
        let skip = usize::try_from(at - start).ok()?;
        Some(bytes[skip..span].to_vec())
    }
}

/// The files of a romfs file table: name, offset and size.
fn romfs_files(table: &[u8]) -> Vec<(&[u8], u64, u64)> {
    let mut files = Vec::new();
    let mut at = 0usize;
    while at + 0x20 <= table.len() {
        let entry = &table[at..];
        let number = |range: std::ops::Range<usize>| {
            entry
                .get(range)
                .and_then(|b| b.try_into().ok())
                .map(u64::from_le_bytes)
        };
        let (Some(offset), Some(size)) = (number(0x08..0x10), number(0x10..0x18)) else {
            break;
        };
        let Some(name_len) = entry
            .get(0x1C..0x20)
            .and_then(|b| b.try_into().ok())
            .map(u32::from_le_bytes)
            .and_then(|n| usize::try_from(n).ok())
        else {
            break;
        };
        let Some(name) = entry.get(0x20..0x20 + name_len) else {
            break;
        };
        files.push((name, offset, size));
        at += 0x20 + name_len.div_ceil(4) * 4;
    }
    files
}

pub(super) fn aes_ecb_decrypt(key: &[u8; 16], block: [u8; 16]) -> [u8; 16] {
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut block = GenericArray::from(block);
    cipher.decrypt_block(&mut block);
    block.into()
}

pub(super) fn read_at(file: &mut File, at: u64, into: &mut [u8]) -> Option<()> {
    file.seek(SeekFrom::Start(at)).ok()?;
    file.read_exact(into).ok()
}

/// Reads as much as there is, up to `into`'s length.
fn read_up_to(mut file: &File, into: &mut [u8]) -> Option<usize> {
    let mut got = 0;
    while got < into.len() {
        match file.read(&mut into[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(_) => return None,
        }
    }
    Some(got)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A romfs file entry with `name`.
    pub(in crate::play::switch) fn file_entry(name: &str, offset: u64, size: u64) -> Vec<u8> {
        let mut entry = vec![0u8; 0x20];
        entry[0x08..0x10].copy_from_slice(&offset.to_le_bytes());
        entry[0x10..0x18].copy_from_slice(&size.to_le_bytes());
        entry[0x1C..0x20].copy_from_slice(&u32::try_from(name.len()).unwrap_or(0).to_le_bytes());
        entry.extend_from_slice(name.as_bytes());
        entry.resize(0x20 + name.len().div_ceil(4) * 4, 0);
        entry
    }

    #[test]
    fn a_romfs_table_lists_its_files() {
        let mut table = file_entry("control.nacp", 0, 0x4000);
        table.extend(file_entry("icon_AmericanEnglish.dat", 0x5000, 200));
        let files = romfs_files(&table);
        assert_eq!(
            files,
            [
                (&b"control.nacp"[..], 0, 0x4000),
                (&b"icon_AmericanEnglish.dat"[..], 0x5000, 200)
            ]
        );
        // A cut table stops where it is cut.
        assert_eq!(romfs_files(&table[..0x30]).len(), 1);
    }

    #[test]
    fn a_block_decrypts_back() {
        let key = [3u8; 16];
        let cipher = Aes128::new(GenericArray::from_slice(&key));
        let mut block = GenericArray::from([9u8; 16]);
        cipher.encrypt_block(&mut block);
        assert_eq!(aes_ecb_decrypt(&key, block.into()), [9u8; 16]);
    }
}
