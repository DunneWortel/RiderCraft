//! The instructions of .NET methods.

use std::ops::Range;

use crate::metadata::Reader;

pub struct Instruction {
    pub offset: u32,
    /// The code, with 0xFE00 added for those of two bytes.
    pub code: u16,
    /// Where its operand is.
    pub operand: Range<usize>,
}

impl Instruction {
    pub fn end(&self) -> u32 {
        self.operand.end as u32
    }

    /// Whether the operand refers to something in the assembly.
    pub fn has_token(&self) -> bool {
        matches!(
            self.code,
            0x27..=0x29
                | 0x6F..=0x75
                | 0x79
                | 0x7B..=0x81
                | 0x8C
                | 0x8D
                | 0x8F
                | 0xA3..=0xA5
                | 0xC2
                | 0xC6
                | 0xD0
                | 0xFE06
                | 0xFE07
                | 0xFE15
                | 0xFE16
                | 0xFE1C
        )
    }

    pub fn token(&self, body: &[u8]) -> Option<u32> {
        let operand = body.get(self.operand.clone()).filter(|_| self.has_token())?;
        Some(u32::from_le_bytes(operand.try_into().ok()?))
    }
}

/// All instructions of a method. Stops at what it does not know.
pub fn instructions(body: &[u8]) -> Vec<Instruction> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(first) = body.get(at) {
        let offset = at as u32;
        at += 1;
        let mut code = *first as u16;
        if code == 0xFE {
            let Some(second) = body.get(at) else { break };
            code = 0xFE00 | *second as u16;
            at += 1;
        }
        let mut next = Instruction { offset, code, operand: at..at };
        let size = match code {
            _ if next.has_token() => 4,
            0x0E..=0x13 | 0x1F | 0x2B..=0x37 | 0xDE | 0xFE12 | 0xFE19 => 1,
            0xFE09..=0xFE0E => 2,
            0x20 | 0x22 | 0x38..=0x44 | 0xDD => 4,
            0x21 | 0x23 => 8,
            0x45 => match body.get(at..at + 4) {
                Some(count) => 4 + 4 * u32::from_le_bytes(count.try_into().expect("four bytes")) as usize,
                None => break,
            },
            _ => 0,
        };
        next.operand.end += size;
        at += size;
        if at > body.len() {
            break;
        }
        found.push(next);
    }
    found
}

/// A `try` block and what handles it.
#[derive(Debug, PartialEq)]
pub struct Clause {
    pub kind: u32,
    pub covers: Range<u32>,
    pub handler: Range<u32>,
    /// The type it catches, or where its filter is.
    pub detail: u32,
    /// Where `detail` is in the body.
    pub detail_at: usize,
}

/// The `try` blocks of a method, from its body with the header.
pub fn clauses(whole: &[u8]) -> Vec<Clause> {
    let mut found = Vec::new();
    let mut header = Reader(whole);
    let flags = header.u16();
    if flags & 3 != 3 || flags & 8 == 0 {
        return found;
    }
    header.bytes(2);
    let mut at = 12 + header.u32() as usize;
    loop {
        at = at.next_multiple_of(4);
        let mut section = Reader(whole.get(at..).unwrap_or_default());
        let kind = section.u8();
        let size = section.u8() as usize | (section.u16() as usize) << 8;
        let fat = kind & 0x40 != 0;
        let size = if fat { size } else { size & 0xFF }.max(4);
        let each = if fat { 24 } else { 12 };
        if kind & 0x3F == 1 {
            for index in 0..(size - 4) / each {
                let (kind, covers, handler) = if fat {
                    let kind = section.u32();
                    (kind, (section.u32(), section.u32()), (section.u32(), section.u32()))
                } else {
                    let kind = section.u16() as u32;
                    let covers = (section.u16() as u32, section.u8() as u32);
                    (kind, covers, (section.u16() as u32, section.u8() as u32))
                };
                found.push(Clause {
                    kind,
                    covers: covers.0..covers.0 + covers.1,
                    handler: handler.0..handler.0 + handler.1,
                    detail: section.u32(),
                    detail_at: at + 4 + (index + 1) * each - 4,
                });
            }
        }
        at += size;
        if kind & 0x80 == 0 || at >= whole.len() {
            return found;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_have_their_size() {
        // ldarg.0, call, switch of one, ceq, ldc.i8, ret
        let mut body = vec![0x02, 0x28, 1, 0, 0, 0x0A, 0x45, 1, 0, 0, 0, 2, 0, 0, 0, 0xFE, 0x01, 0x21];
        body.extend([0; 8]);
        body.push(0x2A);
        let all = instructions(&body);
        assert_eq!(all.iter().map(|i| i.offset).collect::<Vec<_>>(), [0, 1, 6, 15, 17, 26]);
        assert_eq!(all[1].token(&body), Some(0x0A00_0001));
        assert_eq!(all[3].code, 0xFE01);
    }

    #[test]
    fn small_and_large_clauses() {
        let mut body = vec![0x1B, 0x30, 8, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0x00, 0x2A, 0, 0];
        let mut fat = body.clone();
        body.extend([0x01, 16, 0, 0, 2, 0, 1, 0, 3, 4, 0, 5, 0, 0, 0, 0]);
        let clause = Clause { kind: 2, covers: 1..4, handler: 4..9, detail: 0, detail_at: 28 };
        assert_eq!(clauses(&body), [clause]);
        fat.extend([0x41, 28, 0, 0]);
        fat.extend([0u32, 1, 3, 4, 5, 0x0100_0002].iter().flat_map(|n| n.to_le_bytes()));
        let clause = Clause { kind: 0, covers: 1..4, handler: 4..9, detail: 0x0100_0002, detail_at: 40 };
        assert_eq!(clauses(&fat), [clause]);
    }
}
