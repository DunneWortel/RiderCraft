//! Method bodies that are written again with other tokens and variables.

use std::{borrow::Cow, collections::HashMap};

use anyhow::{Context as _, Result};

use crate::{
    il::{clauses, instructions},
    metadata::Reader,
    pdb::Point,
};

/// What a body says before its instructions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Header {
    pub max_stack: u16,
    /// Whether the variables start out as zero.
    pub clears: bool,
    /// The signature of the variables.
    pub locals: u32,
}

impl Header {
    pub fn of(whole: &[u8]) -> Self {
        let mut reader = Reader(whole);
        let flags = reader.u8();
        if flags & 3 == 2 || whole.is_empty() {
            return Self { max_stack: 8, clears: false, locals: 0 };
        }
        reader.u8();
        let max_stack = reader.u16();
        reader.u32();
        Self { max_stack, clears: flags & 0x10 != 0, locals: reader.u32() }
    }
}

/// The instructions of a body with its header.
pub fn code(whole: &[u8]) -> &[u8] {
    let mut reader = Reader(whole);
    match reader.u8() & 3 {
        2 => &whole[1..],
        _ => {
            reader.bytes(3);
            let size = reader.u32() as usize;
            whole.get(12..12 + size).unwrap_or_default()
        }
    }
}

/// The same for a method that may have none.
pub fn code_or_none(whole: &[u8]) -> &[u8] {
    if whole.is_empty() { &[] } else { code(whole) }
}

pub struct Body {
    /// With its header.
    pub whole: Vec<u8>,
    /// Where each instruction was, and where it is now; then the ends.
    pub offsets: Vec<(u32, u32)>,
}

enum Operand<'a> {
    Bytes(Cow<'a, [u8]>),
    Token(u32),
    Jump(u32),
    Switch(Vec<u32>),
}

struct Piece<'a> {
    code: u16,
    operand: Operand<'a>,
}

impl Piece<'_> {
    fn size(&self) -> u32 {
        let code = if self.code > 0xFF { 2 } else { 1 };
        code + match &self.operand {
            Operand::Bytes(bytes) => bytes.len() as u32,
            Operand::Token(_) => 4,
            Operand::Jump(_) if is_short(self.code) => 1,
            Operand::Jump(_) => 4,
            Operand::Switch(targets) => 4 + 4 * targets.len() as u32,
        }
    }
}

fn is_short(jump: u16) -> bool {
    matches!(jump, 0x2B..=0x37 | 0xDE)
}

fn is_jump(code: u16) -> bool {
    matches!(code, 0x2B..=0x44 | 0xDD | 0xDE)
}

/// The same jump to any place.
fn long(jump: u16) -> u16 {
    match jump {
        0x2B..=0x37 => jump + 0x0D,
        0xDE => 0xDD,
        _ => jump,
    }
}

/// An instruction for a variable: whether it loads, takes the address or
/// stores, and the variable.
fn variable(code: u16, operand: &[u8]) -> Option<(usize, u32)> {
    let number = operand.iter().rev().fold(0, |number, byte| number << 8 | *byte as u32);
    Some(match code {
        0x06..=0x09 => (0, code as u32 - 0x06),
        0x0A..=0x0D => (2, code as u32 - 0x0A),
        0x11 | 0xFE0C => (0, number),
        0x12 | 0xFE0D => (1, number),
        0x13 | 0xFE0E => (2, number),
        _ => return None,
    })
}

/// Writes a body again. `locals` is the token for the variables it gets, and
/// `slots` has the new number of each.
pub fn rewrite(whole: &[u8], locals: u32, slots: &[u32], change: &mut dyn FnMut(u32) -> Result<u32>) -> Result<Body> {
    let body = code(whole);
    let all = instructions(body);
    let mut pieces = Vec::with_capacity(all.len());
    for found in &all {
        let bytes = &body[found.operand.clone()];
        let end = found.end();
        let to = |bytes: &[u8]| match bytes {
            [short] => end.wrapping_add_signed(*short as i8 as i32),
            _ => end.wrapping_add(Reader(bytes).u32()),
        };
        let mut code = found.code;
        let operand = if let Some(token) = found.token(body) {
            Operand::Token(change(token)?)
        } else if is_jump(code) {
            Operand::Jump(to(bytes))
        } else if code == 0x45 {
            Operand::Switch(bytes[4..].chunks(4).map(to).collect())
        } else if let Some((what, from)) = variable(code, bytes)
            && let Some(slot) = slots.get(from as usize).filter(|slot| **slot != from)
        {
            match slot {
                0..4 if what != 1 => {
                    code = [0x06, 0, 0x0A][what] + *slot as u16;
                    Operand::Bytes(Cow::Borrowed(&[]))
                }
                0..256 => {
                    code = 0x11 + what as u16;
                    Operand::Bytes(vec![*slot as u8].into())
                }
                _ => {
                    code = 0xFE0C + what as u16;
                    Operand::Bytes((*slot as u16).to_le_bytes().to_vec().into())
                }
            }
        } else {
            Operand::Bytes(bytes.into())
        };
        pieces.push(Piece { code, operand });
    }

    // Jumps that are too short become long, until all reach.
    let index: HashMap<u32, usize> = all.iter().map(|i| i.offset).chain([body.len() as u32]).zip(0..).collect();
    let mut places = vec![0; pieces.len() + 1];
    loop {
        for (at, piece) in pieces.iter().enumerate() {
            places[at + 1] = places[at] + piece.size();
        }
        let mut done = true;
        for (at, piece) in pieces.iter_mut().enumerate() {
            if let Operand::Jump(to) = piece.operand
                && is_short(piece.code)
            {
                let to = places[*index.get(&to).context("a jump into an instruction")?];
                if i8::try_from(to as i64 - places[at + 1] as i64).is_err() {
                    piece.code = long(piece.code);
                    done = false;
                }
            }
        }
        if done {
            break;
        }
    }
    let place = |old: u32| index.get(&old).map(|at| places[*at]).context("a jump into an instruction");

    let size = places[pieces.len()];
    let before = Header::of(whole);
    let clauses = clauses(whole);
    let tiny = whole[0] & 3 == 2 && size < 64 && locals == 0;
    let mut out = Vec::with_capacity(size as usize + 12);
    if tiny {
        out.push((size as u8) << 2 | 2);
    } else {
        let flags = 0x3003 | if before.clears { 0x10 } else { 0 } | if clauses.is_empty() { 0 } else { 8 };
        out.extend((flags as u16).to_le_bytes());
        out.extend(before.max_stack.to_le_bytes());
        out.extend(size.to_le_bytes());
        out.extend(locals.to_le_bytes());
    }
    for (at, piece) in pieces.iter().enumerate() {
        if piece.code > 0xFF {
            out.push(0xFE);
        }
        out.push(piece.code as u8);
        let end = places[at + 1];
        match &piece.operand {
            Operand::Bytes(bytes) => out.extend(&**bytes),
            Operand::Token(token) => out.extend(token.to_le_bytes()),
            Operand::Jump(to) => {
                let distance = place(*to)?.wrapping_sub(end);
                match is_short(piece.code) {
                    true => out.push(distance as u8),
                    false => out.extend(distance.to_le_bytes()),
                }
            }
            Operand::Switch(targets) => {
                out.extend((targets.len() as u32).to_le_bytes());
                for to in targets {
                    out.extend(place(*to)?.wrapping_sub(end).to_le_bytes());
                }
            }
        }
    }
    if !clauses.is_empty() {
        out.resize(out.len().next_multiple_of(4), 0);
        let mut moved = Vec::new();
        for clause in clauses {
            let (from, to) = (place(clause.covers.start)?, place(clause.covers.end)?);
            let (start, end) = (place(clause.handler.start)?, place(clause.handler.end)?);
            let detail = match clause.kind {
                0 => change(clause.detail)?,
                1 => place(clause.detail)?,
                _ => 0,
            };
            moved.push([clause.kind, from, to - from, start, end - start, detail]);
        }
        let small =
            moved.len() <= 20 && moved.iter().all(|c| c[1] <= 0xFFFF && c[2] <= 0xFF && c[3] <= 0xFFFF && c[4] <= 0xFF);
        let length = moved.len() * if small { 12 } else { 24 } + 4;
        out.push(if small { 0x01 } else { 0x41 });
        out.extend(&(length as u32).to_le_bytes()[..3]);
        for [kind, from, size, start, length, detail] in moved {
            if small {
                out.extend((kind as u16).to_le_bytes());
                out.extend((from as u16).to_le_bytes());
                out.push(size as u8);
                out.extend((start as u16).to_le_bytes());
                out.push(length as u8);
            } else {
                [kind, from, size, start, length].iter().for_each(|n| out.extend(n.to_le_bytes()));
            }
            out.extend(detail.to_le_bytes());
        }
    }
    let offsets = all.iter().map(|i| i.offset).chain([body.len() as u32]).zip(places).collect();
    Ok(Body { whole: out, offsets })
}

/// Whether two bodies do the same.
pub fn same(one: &[u8], other: &[u8]) -> bool {
    let parts = |whole| (Header::of(whole), code(whole));
    let blocks = |whole| -> Vec<_> {
        clauses(whole)
            .into_iter()
            .map(|c| (c.kind, c.covers, c.handler, if c.kind > 1 { 0 } else { c.detail }))
            .collect()
    };
    one.is_empty() == other.is_empty() && (one.is_empty() || parts(one) == parts(other) && blocks(one) == blocks(other))
}

/// Where code that stands at the start of a statement goes on in another
/// version of its method.
pub fn moves(old: (&[u8], &[Point]), new: (&[u8], &[Point])) -> Vec<(u32, u32)> {
    let texts = |(body, points): (&[u8], &[Point])| -> Vec<Vec<u8>> {
        let mut texts = vec![Vec::new(); points.len()];
        for found in instructions(body) {
            let at = points.partition_point(|point| point.offset <= found.offset);
            let Some(at) = at.checked_sub(1) else { continue };
            texts[at].extend(long(found.code).to_le_bytes());
            if !is_jump(found.code) && found.code != 0x45 {
                texts[at].extend(&body[found.operand.clone()]);
            }
        }
        texts
    };
    let (before, after) = (texts(old), texts(new));
    let (rows, columns) = (before.len(), after.len());
    // How many statements are the same from two places on.
    let mut common = vec![vec![0u32; columns + 1]; rows + 1];
    for a in (0..rows).rev() {
        for b in (0..columns).rev() {
            common[a][b] = match before[a] == after[b] {
                true => common[a + 1][b + 1] + 1,
                false => common[a + 1][b].max(common[a][b + 1]),
            };
        }
    }
    let mut found = Vec::new();
    let (mut a, mut b) = (0, 0);
    let (mut gone, mut come): (Vec<usize>, Vec<usize>) = Default::default();
    loop {
        let anchor = a < rows && b < columns && before[a] == after[b] && common[a][b] == common[a + 1][b + 1] + 1;
        if anchor || a == rows && b == columns {
            // Statements between two that stayed: one that was changed takes
            // the place of the old one.
            let mut come = std::mem::take(&mut come).into_iter().peekable();
            for old_at in gone.drain(..) {
                let hidden = old.1[old_at].is_hidden();
                let mut rest = come.clone();
                let to = match rest.find(|at| new.1[*at].is_hidden() == hidden) {
                    Some(at) => {
                        come = rest;
                        Some(at)
                    }
                    None => (b < columns).then_some(b),
                };
                found.extend(to.map(|to| (old.1[old_at].offset, new.1[to].offset)));
            }
            if !anchor {
                return found;
            }
            found.push((old.1[a].offset, new.1[b].offset));
            (a, b) = (a + 1, b + 1);
        } else if b == columns || a < rows && common[a + 1][b] >= common[a][b + 1] {
            gone.push(a);
            a += 1;
        } else {
            come.push(b);
            b += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(offset: u32) -> Point {
        Point { offset, document: 1, line: offset + 1, column: 1, end_line: offset + 1, end_column: 2 }
    }

    #[test]
    fn a_body_stays_what_it_is() {
        // try { nop; leave.s } catch { pop; leave.s } ret
        let mut whole = vec![0x1B, 0x30, 1, 0, 8, 0, 0, 0, 1, 0, 0, 0x11, 0x00, 0xDE, 3, 0x26, 0xDE, 0, 0x06, 0x2A];
        whole.extend([0x01, 16, 0, 0, 0, 0, 0, 0, 3, 3, 0, 3, 5, 0, 0, 1]);
        let same_body = rewrite(&whole, 0x1100_0001, &[0], &mut Ok).unwrap();
        assert_eq!(same_body.whole, whole);
        assert!(same(&whole, &same_body.whole));
    }

    #[test]
    fn jumps_reach_further() {
        // br.s over 126 loads of a variable that gets a larger number
        let mut whole = vec![0x13, 0x30, 1, 0, 129, 0, 0, 0, 1, 0, 0, 0x11, 0x2B, 126];
        whole.extend([0x06; 126]);
        whole.push(0x2A);
        let body = rewrite(&whole, 0x1100_0002, &[7], &mut Ok).unwrap();
        let code = code(&body.whole);
        assert_eq!(code[..7], [0x38, 252, 0, 0, 0, 0x11, 7]);
        assert_eq!(body.offsets.last(), Some(&(129, 5 + 252 + 1)));
        assert!(!same(&whole, &body.whole));
    }

    #[test]
    fn statements_are_found_in_the_other_version() {
        // Of 1, 2, 3, the second becomes 5, and 4 comes in before the last.
        let old = [point(0), point(1), point(2)];
        let new = [point(0), point(1), point(2), point(3)];
        let found = moves((&[0x17, 0x18, 0x19], &old), (&[0x17, 0x1B, 0x1A, 0x19], &new));
        assert_eq!(found, [(0, 0), (1, 1), (2, 3)]);
        // What is gone goes on with what comes next.
        let found = moves((&[0x17, 0x18, 0x19], &old), (&[0x17, 0x19], &new[..2]));
        assert_eq!(found, [(0, 0), (1, 1), (2, 1)]);
    }
}
