//! The program's memory, as bytes.

use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};

use crate::{engine::Engine, units::Ty, values::Val};

/// Memory can be read or not in pieces of this size.
const PAGE: u64 = 4096;

/// More than fits on any screen.
const MOST: u64 = 1 << 20;

impl Engine {
    /// Where a value is: the object if it is one, what a pointer points to,
    /// or the variable that holds it. A number that is nowhere is an address.
    pub fn memory_of(&self, val: &Val) -> Option<u64> {
        if let Ty::Pointer(_) = val.ty {
            return val.as_bits();
        }
        if let Some(address) = self.address(val) {
            return Some(address);
        }
        match &val.place {
            Some(place) => self.fetch(place).ok()?.address().ok().filter(|address| *address != 0),
            None => val.as_bits(),
        }
    }

    /// Bytes from an address on, up to the first that cannot be read, or how
    /// many cannot be read there.
    pub fn read_memory(&mut self, ask: &Value) -> Result<Value> {
        ensure!(self.stopped, "the program is running");
        let start = place(ask)?;
        let end = start.saturating_add(ask["count"].as_u64().unwrap_or(0).min(MOST));
        let process = self.process.as_ref().context("the program is not running")?;
        let (mut data, mut missing, mut at) = (Vec::new(), 0, start);
        while at < end {
            let next = end.min((at / PAGE + 1).saturating_mul(PAGE));
            let mut page = vec![0; (next - at) as usize];
            let read = process.read_memory(at, page.len() as u32, page.as_mut_ptr()).unwrap_or(0).min(page.len());
            if read > 0 && missing > 0 {
                break;
            }
            data.extend_from_slice(&page[..read]);
            missing += page.len() - read;
            at = next;
        }
        Ok(json!({ "address": format!("0x{start:X}"), "data": encode(&data), "unreadableBytes": missing }))
    }

    pub fn write_memory(&mut self, ask: &Value) -> Result<Value> {
        ensure!(self.stopped, "the program is running");
        let data = decode(ask["data"].as_str().context("no data")?).context("the data is not base64")?;
        let process = self.process.as_ref().context("the program is not running")?;
        let written = process.write_memory(place(ask)?, data.len() as u32, data.as_ptr())?;
        self.changed();
        Ok(json!({ "bytesWritten": written }))
    }
}

/// The address a request is about.
fn place(ask: &Value) -> Result<u64> {
    let text = ask["memoryReference"].as_str().context("no address")?;
    let start = match text.strip_prefix("0x").or(text.strip_prefix("0X")) {
        Some(digits) => u64::from_str_radix(digits, 16),
        None => text.parse(),
    };
    let start = start.with_context(|| format!("not an address: {text}"))?;
    match start.checked_add_signed(ask["offset"].as_i64().unwrap_or(0)) {
        Some(start) => Ok(start),
        None => bail!("there is no memory there"),
    }
}

const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Bytes as base64.
pub fn encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for three in bytes.chunks(3) {
        let bits = three.iter().enumerate().fold(0, |bits, (at, byte)| bits | u32::from(*byte) << (16 - 8 * at));
        for at in 0..4 {
            let letter = LETTERS[(bits >> (18 - 6 * at) & 63) as usize];
            text.push(if at <= three.len() { letter.into() } else { '=' });
        }
    }
    text
}

/// Bytes from base64.
pub fn decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut count) = (0u32, 0);
    for letter in text.trim_end_matches('=').bytes() {
        bits = bits << 6 | LETTERS.iter().position(|known| *known == letter)? as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::{decode, encode};

    #[test]
    fn bytes_become_text_and_back() {
        for (bytes, text) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(encode(bytes.as_bytes()), text);
            assert_eq!(decode(text).unwrap(), bytes.as_bytes());
        }
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(decode(&encode(&all)).unwrap(), all);
        assert_eq!(decode("Zm9*"), None);
    }
}
