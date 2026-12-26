//! LithTech's resource files (`.REZ`, "RezMgr Version 1"): one file holding a tree of folders
//! and files, uncompressed. A game built on the engine keeps its data there, and its own DLLs
//! too (No One Lives Forever: cshell.dll, object.lto), which the engine copies out before it
//! loads them.
//!
//! The file: 127 bytes of text ending in 0x1a, then the header's words (version, the root
//! folder's place and size, ...). A folder is a run of entries: a word 1 and (place, size,
//! time, name) for a folder, a word 0 and (place, size, time, id, type, number of keys, name,
//! comment, keys) for a file. A file's type is its extension, its letters in reverse order
//! ("LLD" is `.dll`); names end with a 0 byte.

use std::io::{Error, Read, Result, Seek, SeekFrom};

/// A file in a `.REZ`.
#[derive(Clone, Debug, PartialEq)]
pub struct RezFile {
    /// its path from the top, parts joined by `/`, with its extension: "CHARS/SKINS/A.DTX"
    pub path: String,
    pub pos: u32,
    pub size: u32,
}

/// An open `.REZ`: its files, and what reads them.
pub struct Rez<R> {
    from: R,
    files: Vec<RezFile>,
}

const TEXT: usize = 127;
/// folders inside folders: more is a broken file, not a game's data
const DEPTH: u32 = 32;

fn bad(what: &str) -> Error {
    Error::other(format!("not a LithTech resource file: {what}"))
}

fn word(d: &[u8], at: usize) -> Result<u32> {
    d.get(at..at + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .ok_or_else(|| bad("a folder ends inside an entry"))
}

/// The text from `at` to its 0 byte, and where the next field starts.
fn name(d: &[u8], at: usize) -> Result<(String, usize)> {
    let rest = d.get(at..).ok_or_else(|| bad("a folder ends inside an entry"))?;
    let len = rest
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| bad("a name without an end"))?;
    let text = rest[..len].iter().map(|&b| b as char).collect();
    Ok((text, at + len + 1))
}

impl<R: Read + Seek> Rez<R> {
    /// Read the folders of a `.REZ`.
    pub fn open(mut from: R) -> Result<Rez<R>> {
        let mut head = [0; TEXT + 12];
        from.seek(SeekFrom::Start(0))?;
        from.read_exact(&mut head)?;
        if !head[..TEXT].starts_with(b"\r\nRezMgr Version 1 ") || head[TEXT - 1] != 0x1a {
            return Err(bad("its first line is another's"));
        }
        if word(&head, TEXT)? != 1 {
            return Err(bad("a version this reader does not know"));
        }
        let (pos, size) = (word(&head, TEXT + 4)?, word(&head, TEXT + 8)?);
        let mut rez = Rez {
            from,
            files: Vec::new(),
        };
        rez.folder(pos, size, "", 0)?;
        Ok(rez)
    }

    fn folder(&mut self, pos: u32, size: u32, path: &str, depth: u32) -> Result<()> {
        if depth > DEPTH {
            return Err(bad("folders nested without end"));
        }
        let mut d = vec![0; size as usize];
        self.from.seek(SeekFrom::Start(pos as u64))?;
        self.from.read_exact(&mut d)?;
        let mut at = 0;
        while at < d.len() {
            let kind = word(&d, at)?;
            let (pos, size) = (word(&d, at + 4)?, word(&d, at + 8)?);
            if kind == 1 {
                let (n, next) = name(&d, at + 16)?;
                at = next;
                self.folder(pos, size, &format!("{path}{n}/"), depth + 1)?;
                continue;
            }
            let (ty, keys) = (word(&d, at + 20)?, word(&d, at + 24)?);
            let (n, next) = name(&d, at + 28)?;
            let (_comment, next) = name(&d, next)?;
            at = next + 4 * keys as usize;
            let ext: String = ty
                .to_be_bytes()
                .iter()
                .filter(|&&b| b != 0)
                .map(|&b| b as char)
                .collect();
            let dot = if ext.is_empty() { "" } else { "." };
            self.files.push(RezFile {
                path: format!("{path}{n}{dot}{ext}"),
                pos,
                size,
            });
        }
        Ok(())
    }

    /// Every file, folder by folder as the `.REZ` lists them.
    pub fn files(&self) -> &[RezFile] {
        &self.files
    }

    /// The file at `path` (parts joined by `/` or `\`, any case).
    pub fn find(&self, path: &str) -> Option<&RezFile> {
        let want = path.replace('\\', "/");
        self.files
            .iter()
            .find(|f| f.path.eq_ignore_ascii_case(&want))
    }

    /// A file's bytes.
    pub fn read(&mut self, f: &RezFile) -> Result<Vec<u8>> {
        let mut d = vec![0; f.size as usize];
        self.from.seek(SeekFrom::Start(f.pos as u64))?;
        self.from.read_exact(&mut d)?;
        Ok(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn file_entry(pos: u32, size: u32, ty: &[u8; 4], name: &str, keys: &[u32]) -> Vec<u8> {
        let mut e = Vec::new();
        for w in [0, pos, size, 0, 7, u32::from_le_bytes(*ty), keys.len() as u32] {
            e.extend(w.to_le_bytes());
        }
        e.extend(name.as_bytes());
        e.extend([0, 0]); // the name's end, an empty comment
        for k in keys {
            e.extend(k.to_le_bytes());
        }
        e
    }

    /// A `.REZ` with A.DLL at the top (two keys) and SUB/B (no extension).
    fn small() -> Vec<u8> {
        let mut text = b"\r\nRezMgr Version 1 Copyright (C) 1995 MONOLITH INC.".to_vec();
        text.resize(TEXT - 1, b' ');
        text.push(0x1a);
        let mut d = text;
        d.resize(TEXT + 41, 0); // the header's words, filled in below
        let a = (d.len() as u32, 5);
        d.extend(b"hello");
        let b = (d.len() as u32, 3);
        d.extend(b"abc");
        let sub = file_entry(b.0, b.1, &[0; 4], "B", &[]);
        let sub_at = (d.len() as u32, sub.len() as u32);
        d.extend(sub);
        let mut root = file_entry(a.0, a.1, b"LLD\0", "A", &[1, 2]);
        for w in [1, sub_at.0, sub_at.1, 0] {
            root.extend(w.to_le_bytes());
        }
        root.extend(b"SUB\0");
        let root_at = (d.len() as u32, root.len() as u32);
        d.extend(root);
        for (k, w) in [1, root_at.0, root_at.1].into_iter().enumerate() {
            d[TEXT + 4 * k..TEXT + 4 * k + 4].copy_from_slice(&w.to_le_bytes());
        }
        d
    }

    #[test]
    fn lists_and_reads() {
        let mut rez = Rez::open(Cursor::new(small())).unwrap();
        let paths: Vec<&str> = rez.files().iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["A.DLL", "SUB/B"]);
        let a = rez.find("a.dll").unwrap().clone();
        assert_eq!(rez.read(&a).unwrap(), b"hello");
        let b = rez.find("sub\\b").unwrap().clone();
        assert_eq!(rez.read(&b).unwrap(), b"abc");
        assert!(rez.find("SUB/C").is_none());
    }

    #[test]
    fn refuses_other_files() {
        assert!(Rez::open(Cursor::new(vec![0u8; 400])).is_err());
        let mut cut = small();
        cut.truncate(cut.len() - 6);
        assert!(Rez::open(Cursor::new(cut)).is_err());
    }
}
