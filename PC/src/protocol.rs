use serde_json::Value;
use std::io::{self, Read, Write};

pub const TYPE_JSON: u8 = 1;
pub const TYPE_CONFIG: u8 = 2;
pub const TYPE_KEYFRAME: u8 = 3;
pub const TYPE_FRAME: u8 = 4;

const MAX_PACKET: usize = 32 * 1024 * 1024;

/// Packet framing shared with the Android client:
///   u32 big-endian length (1 + payload length)
///   u8  type
///   N   payload
pub fn write_packet<W: Write>(writer: &mut W, kind: u8, payload: &[u8]) -> io::Result<()> {
    let length = (payload.len() as u32)
        .checked_add(1)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "packet too large"))?;
    writer.write_all(&length.to_be_bytes())?;
    writer.write_all(&[kind])?;
    writer.write_all(payload)?;
    writer.flush()
}

pub fn write_json<W: Write>(writer: &mut W, value: &Value) -> io::Result<()> {
    let bytes =
        serde_json::to_vec(value).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_packet(writer, TYPE_JSON, &bytes)
}

pub fn read_packet<R: Read>(reader: &mut R) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut length_bytes = [0u8; 4];
    match reader.read_exact(&mut length_bytes) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let length = u32::from_be_bytes(length_bytes) as usize;
    if length == 0 || length > MAX_PACKET {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid packet length {length}"),
        ));
    }

    let mut kind = [0u8; 1];
    reader.read_exact(&mut kind)?;
    let mut payload = vec![0u8; length - 1];
    reader.read_exact(&mut payload)?;
    Ok(Some((kind[0], payload)))
}
