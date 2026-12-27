//! Borrow RIFF payloads from the original asset. Offsets are relative to the
//! containing list's first child, as in the DLS pool table.

use std::io::{Error, Result};

pub(super) fn bytes<const N: usize>(data: &[u8], at: usize) -> Result<[u8; N]> {
    data.get(at..)
        .and_then(|d| d.first_chunk())
        .copied()
        .ok_or_else(|| Error::other("short RIFF field"))
}

pub(super) fn word(data: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(bytes(data, at)?))
}

pub(super) fn dword(data: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(bytes(data, at)?))
}

pub(super) fn wide(data: &[u8]) -> Result<String> {
    let mut pairs = data.chunks_exact(2);
    if !pairs.remainder().is_empty() {
        return Err(Error::other("odd UTF-16 length"));
    }
    let units = pairs
        .by_ref()
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .take_while(|&v| v != 0);
    char::decode_utf16(units)
        .collect::<std::result::Result<_, _>>()
        .map_err(Error::other)
}

/// DirectMusic lists start with the record size, including any newer fields.
pub(super) fn records(data: &[u8], minimum: usize) -> Result<std::slice::ChunksExact<'_, u8>> {
    let stride = dword(data, 0)? as usize;
    if stride < minimum || stride == 0 || (data.len() - 4) % stride != 0 {
        return Err(Error::other("invalid DirectMusic record size"));
    }
    Ok(data[4..].chunks_exact(stride))
}

#[derive(Clone, Copy)]
pub(super) struct Chunk<'a> {
    pub id: [u8; 4],
    pub data: &'a [u8],
    pub offset: usize,
}

impl<'a> Chunk<'a> {
    pub fn path(mut self, ids: &[&[u8; 4]]) -> Result<Self> {
        for id in ids {
            self = chunks(self.data)?.need(id)?;
        }
        Ok(self)
    }
}

pub(super) fn riff<'a>(data: &'a [u8], id: &[u8; 4]) -> Result<Chunk<'a>> {
    if !data.starts_with(b"RIFF") {
        return Err(Error::other("expected RIFF"));
    }
    // A few DLS writers exclude the tail of the final INFO list from
    // the outer size. Verify its position before discarding metadata.
    if id == b"DLS " && data.get(8..12) == Some(id) {
        let n = dword(data, 4)? as usize;
        let declared = data
            .get(8..)
            .and_then(|d| d.get(..n))
            .ok_or_else(|| Error::other("short DLS"))?;
        if declared.len() >= 4 {
            let body = &declared[4..];
            let mut offset = 0;
            while let Some(h) = body.get(offset..).filter(|h| h.len() >= 8) {
                let size = dword(h, 4)? as usize;
                if size > h.len() - 8 && h.starts_with(b"LIST") && h.get(8..12) == Some(b"INFO") {
                    return Ok(Chunk {
                        id: *id,
                        data: &body[..offset],
                        offset: 0,
                    });
                }
                offset = offset
                    .saturating_add(8)
                    .saturating_add(size)
                    .saturating_add(size & 1);
            }
        }
    }
    let roots = chunks(data)?;
    let root = roots.need(id)?;
    if roots.len() != 1 {
        return Err(Error::other("extra data after RIFF"));
    }
    Ok(root)
}

pub(super) fn chunks(data: &[u8]) -> Result<Vec<Chunk<'_>>> {
    let mut out = Vec::new();
    let mut offset = 0;
    while offset < data.len() {
        let header = &data[offset..];
        let mut id = bytes(header, 0)?;
        let n = dword(header, 4)? as usize;
        let mut body = header[8..]
            .get(..n)
            .ok_or_else(|| Error::other("short RIFF chunk"))?;
        if &id == b"LIST" || &id == b"RIFF" {
            id = bytes(body, 0)?;
            body = &body[4..];
        }
        out.push(Chunk {
            id,
            data: body,
            offset,
        });
        offset += 8 + n + (n & 1);
        if offset > data.len() {
            return Err(Error::other("missing RIFF padding"));
        }
    }
    Ok(out)
}

pub(super) trait Children<'a> {
    fn find(&self, id: &[u8; 4]) -> Option<Chunk<'a>>;
    fn need(&self, id: &[u8; 4]) -> Result<Chunk<'a>> {
        self.find(id)
            .ok_or_else(|| Error::other(format!("missing {}", String::from_utf8_lossy(id))))
    }
}

impl<'a> Children<'a> for [Chunk<'a>] {
    fn find(&self, id: &[u8; 4]) -> Option<Chunk<'a>> {
        self.iter().copied().find(|c| &c.id == id)
    }
}

#[test]
fn lengths_and_padding() {
    let c = chunks(b"odd \x01\0\0\0x\0next\0\0\0\0").unwrap();
    assert_eq!(c.need(b"next").unwrap().offset, 10);
    assert!(chunks(b"odd \x01\0\0\0x").is_err());
    assert!(chunks(b"LIST\x02\0\0\0xy").is_err());
    assert!(chunks(b"data\xff\xff\xff\xff").is_err());
    assert!(records(&[0; 8], 4).is_err());
    assert!(records(&[4, 0, 0, 0, 1], 4).is_err());
}
