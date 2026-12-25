//! What a program has on its managed heap at one moment: the objects, which
//! of them hold which, and what keeps each alive. The runtime tells it while
//! it collects garbage.

use std::{
    collections::HashMap,
    io::BufReader,
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::Duration,
};

use anyhow::{Result, ensure};

use crate::profiler::{self, Bytes, RUNTIME, SAMPLES, Session};

/// Garbage collections, and all objects with their types while one is made.
const HEAP: u64 = 0x1 | 0x8_0000 | 0x10_0000 | 0x80_0000 | 0x100_0000;

/// How long the program may say nothing.
const PATIENCE: Duration = Duration::from_secs(30);

/// A type, and what there is of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kind {
    pub name: String,
    pub count: u64,
    pub bytes: u64,
    /// What would go with all its objects.
    pub held: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Object {
    pub kind: u32,
    pub address: u64,
    pub bytes: u64,
    /// What would go with it, itself included.
    pub held: u64,
}

/// Which objects lead to which.
#[derive(Default)]
struct Links {
    starts: Vec<u32>,
    ends: Vec<u32>,
}

impl Links {
    fn new(count: usize, pairs: impl Iterator<Item = (u32, u32)> + Clone) -> Self {
        let mut starts = vec![0u32; count + 1];
        for (from, _) in pairs.clone() {
            starts[from as usize + 1] += 1;
        }
        for at in 0..count {
            starts[at + 1] += starts[at];
        }
        let mut next = starts.clone();
        let mut ends = vec![0; starts[count] as usize];
        for (from, to) in pairs {
            let place = &mut next[from as usize];
            ends[*place as usize] = to;
            *place += 1;
        }
        Self { starts, ends }
    }

    fn of(&self, at: usize) -> &[u32] {
        &self.ends[self.starts[at] as usize..self.starts[at + 1] as usize]
    }
}

#[derive(Default)]
pub struct Snapshot {
    pub kinds: Vec<Kind>,
    pub objects: Vec<Object>,
    pub bytes: u64,
    /// What each object holds, and what holds it. After the objects comes
    /// one that stands for the program itself.
    holds: Links,
    held_by: Links,
    /// Why the program itself keeps an object.
    reasons: HashMap<u32, Vec<String>>,
    /// The next one on the shortest way to the program itself.
    nearer: Vec<u32>,
}

/// What the runtime told, before it is put together.
#[derive(Default)]
struct Told {
    kinds: HashMap<u64, Shape>,
    /// The type, the address, the size, and how many others it holds.
    objects: Vec<(u64, u64, u64, u64)>,
    /// The addresses of those, one object after the other.
    held: Vec<u64>,
    /// An address, and why it is kept.
    roots: Vec<(u64, String)>,
    /// The first keeps the second as long as it lives itself.
    pairs: Vec<(u64, u64)>,
    /// The collection that all this is from.
    collection: Option<u64>,
    done: bool,
}

/// A type as the runtime tells it.
struct Shape {
    name: String,
    flags: u64,
    of: Vec<u64>,
}

impl Told {
    fn event(&mut self, number: u32, wide: usize, mut body: Bytes) {
        // Each says how many it has, and most which part of the whole it is.
        let mut many = |parted: bool| {
            if parted {
                body.number(4);
            }
            let count = body.number(4);
            body.number(2);
            count
        };
        match number {
            1 => {
                let (count, depth) = (body.number(4), body.number(4));
                let _reason = body.number(4);
                // One that the program goes on during does not tell the heap.
                if self.collection.is_none() && depth == 2 && body.number(4) != 1 {
                    self.collection = Some(count);
                }
            }
            2 => {
                if self.collection == Some(body.number(4)) && !self.objects.is_empty() {
                    self.done = true;
                }
            }
            15 => {
                for _ in 0..many(false) {
                    let id = body.number(8);
                    body.take(12);
                    let flags = body.number(4);
                    body.take(1);
                    let name = body.text();
                    let count = body.number(4);
                    let of = (0..count).map_while(|_| Some(body.number(8)).filter(|_| !body.short)).collect();
                    if body.short {
                        return;
                    }
                    self.kinds.insert(id, Shape { name, flags, of });
                }
            }
            16 => {
                for _ in 0..many(true) {
                    let (address, kind, flags, _) = (body.number(wide), body.number(1), body.number(4), body.number(wide));
                    if body.short {
                        return;
                    }
                    const WEAK: u64 = 2;
                    if address != 0 && flags & WEAK == 0 {
                        let pinned = if flags & 1 != 0 { "Pinned " } else { "" };
                        let why = match kind {
                            0 => "Local variable or register",
                            1 => "Waits for its finalizer",
                            2 => "GC handle",
                            _ => "The runtime",
                        };
                        let why = if pinned.is_empty() { why.into() } else { format!("{pinned}{}", lowered(why)) };
                        self.roots.push((address, why));
                    }
                }
            }
            17 => {
                for _ in 0..many(true) {
                    let (key, value, _) = (body.number(wide), body.number(wide), body.number(wide));
                    self.pairs.push((key, value));
                }
            }
            18 => {
                for _ in 0..many(true) {
                    let (address, size) = (body.number(wide), body.number(8));
                    let (kind, holds) = (body.number(8), body.number(8));
                    if body.short {
                        return;
                    }
                    self.objects.push((kind, address, size, holds));
                }
            }
            19 => {
                for _ in 0..many(true) {
                    let address = body.number(wide);
                    body.number(4);
                    if body.short {
                        return;
                    }
                    self.held.push(address);
                }
            }
            38 => {
                let count = body.number(4);
                body.take(10);
                for _ in 0..count {
                    // The type is that of the object, not the one with the field.
                    let (_, object, _) = (body.number(8), body.number(8), body.number(8));
                    let (_, field) = (body.number(4), body.text());
                    if body.short {
                        return;
                    }
                    if object != 0 {
                        self.roots.push((object, format!("{STATIC} {field}")));
                    }
                }
            }
            _ => {}
        }
    }

    /// The name as it is in the source.
    fn name(&self, id: u64, depth: usize) -> String {
        const ARRAY: u64 = 8;
        let Some(kind) = self.kinds.get(&id).filter(|_| depth < 8) else { return "?".into() };
        let of: Vec<String> = kind.of.iter().map(|id| self.name(*id, depth + 1)).collect();
        if kind.flags & ARRAY != 0 {
            let rank = (kind.flags >> 8 & 0x3f).max(1) as usize;
            let of = of.first().cloned().unwrap_or_else(|| "?".into());
            return format!("{of}[{}]", ",".repeat(rank - 1));
        }
        source_name(&kind.name, &of)
    }

    fn finish(self) -> Snapshot {
        let mut numbers: HashMap<u64, u32> = HashMap::new();
        let mut kinds: Vec<Kind> = Vec::new();
        let mut names: HashMap<String, u32> = HashMap::new();
        let mut places: HashMap<u64, u32> = HashMap::with_capacity(self.objects.len());
        let mut objects = Vec::with_capacity(self.objects.len());
        for (kind, address, bytes, _) in &self.objects {
            let kind = *numbers.entry(*kind).or_insert_with(|| {
                let name = self.name(*kind, 0);
                *names.entry(name.clone()).or_insert_with(|| {
                    kinds.push(Kind { name, ..Default::default() });
                    kinds.len() as u32 - 1
                })
            });
            places.insert(*address, objects.len() as u32);
            objects.push(Object { kind, address: *address, bytes: *bytes, held: 0 });
        }
        let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(self.held.len());
        let mut held = self.held.iter();
        for (at, (.., count)) in self.objects.iter().enumerate() {
            for to in held.by_ref().take(*count as usize) {
                pairs.extend(places.get(to).map(|to| (at as u32, *to)));
            }
        }
        for (key, value) in &self.pairs {
            pairs.extend(places.get(key).zip(places.get(value)).map(|(key, value)| (*key, *value)));
        }
        let roots = self.roots.iter().filter_map(|(address, why)| {
            Some((*places.get(address)?, why.clone()))
        });
        Snapshot::new(kinds, objects, pairs, roots.collect())
    }
}

const STATIC: &str = "Static field";

fn lowered(text: &str) -> String {
    match text.starts_with("GC") {
        true => text.into(),
        false => text[..1].to_lowercase() + &text[1..],
    }
}

/// `List<string>` of ``System.Collections.Generic.List`1`` and its types.
fn source_name(name: &str, of: &[String]) -> String {
    let short = match name {
        "System.String" => "string",
        "System.Object" => "object",
        "System.Boolean" => "bool",
        "System.Char" => "char",
        "System.Byte" => "byte",
        "System.SByte" => "sbyte",
        "System.Int16" => "short",
        "System.UInt16" => "ushort",
        "System.Int32" => "int",
        "System.UInt32" => "uint",
        "System.Int64" => "long",
        "System.UInt64" => "ulong",
        "System.Single" => "float",
        "System.Double" => "double",
        "System.Decimal" => "decimal",
        _ => "",
    };
    if !short.is_empty() {
        return short.into();
    }
    let mut left = of.iter();
    let mut found = String::new();
    // Its types can follow, as the runtime writes them.
    let name = name.split('[').next().unwrap_or(name);
    for (at, part) in name.split('+').enumerate() {
        if at > 0 {
            found.push('.');
        }
        let (plain, count) = part.split_once('`').unwrap_or((part, "0"));
        let digits = count.chars().take_while(char::is_ascii_digit).collect::<String>();
        let own: Vec<&str> = left.by_ref().take(digits.parse().unwrap_or(0)).map(|name| &**name).collect();
        found += plain;
        if !own.is_empty() {
            found += &format!("<{}>", own.join(", "));
        }
    }
    // A type within another has no number, and those of both.
    let rest: Vec<&str> = left.map(|name| &**name).collect();
    if !rest.is_empty() {
        found += &format!("<{}>", rest.join(", "));
    }
    found
}

const NONE: u32 = u32::MAX;

impl Snapshot {
    /// Takes one of a program that runs. It stands still in that time.
    pub fn take(process: u32) -> Result<Self> {
        // The runtime names each type once, until nobody listens.
        let (session, stream) = Session::open(process, false, false, &[(SAMPLES, 0, 4)])?;
        let ends = thread::spawn(move || session.stop());
        profiler::listen(BufReader::new(stream), |_, _, _, _| {})?;
        drop(ends.join());

        let (session, stream) = Session::open(process, false, false, &[(RUNTIME, HEAP, 5)])?;
        let (tell, told) = mpsc::channel::<bool>();
        // Ended from another thread, as it says the rest while it ends.
        thread::spawn(move || {
            loop {
                match told.recv_timeout(PATIENCE) {
                    Ok(false) => {}
                    Ok(true) | Err(RecvTimeoutError::Timeout) => break drop(session.stop()),
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        });
        let mut all = Told::default();
        let ended = profiler::listen(BufReader::new(stream), |provider, number, wide, body| {
            if provider == RUNTIME {
                let done = all.done;
                all.event(number, wide, body);
                if number != 2 || all.done != done {
                    tell.send(all.done && !done).ok();
                }
            }
        });
        if !all.done {
            ended?;
        }
        ensure!(all.done, "The program did not say what is on its heap. It may stand still in a debugger.");
        Ok(all.finish())
    }

    /// Puts it together from the types, the objects, which of them hold
    /// which, and those that the program itself keeps.
    pub fn new(
        mut kinds: Vec<Kind>,
        mut objects: Vec<Object>,
        mut pairs: Vec<(u32, u32)>,
        roots: Vec<(u32, String)>,
    ) -> Self {
        let top = objects.len() as u32;
        let mut reasons: HashMap<u32, Vec<String>> = HashMap::new();
        for (object, why) in roots {
            let all = reasons.entry(object).or_default();
            if !all.contains(&why) {
                all.push(why);
            }
        }
        for all in reasons.values_mut() {
            // Names say more than that there is a handle.
            all.sort_by_key(|why| !why.starts_with(STATIC));
        }
        // What nothing leads to is kept by something that was not told.
        let count = objects.len() + 1;
        let holds = Links::new(count, pairs.iter().copied());
        let mut seen = vec![false; count];
        let mut kept: Vec<u32> = reasons.keys().copied().collect();
        kept.sort();
        let mark = |from: u32, seen: &mut Vec<bool>| {
            let mut left = vec![from];
            while let Some(at) = left.pop() {
                if !std::mem::replace(&mut seen[at as usize], true) {
                    left.extend(holds.of(at as usize).iter().filter(|to| !seen[**to as usize]));
                }
            }
        };
        kept.iter().for_each(|at| mark(*at, &mut seen));
        let mut led = vec![false; count];
        pairs.iter().filter(|(from, to)| from != to).for_each(|(_, to)| led[*to as usize] = true);
        for alone in [true, false] {
            for at in 0..top {
                if !seen[at as usize] && (!alone || !led[at as usize]) {
                    mark(at, &mut seen);
                    kept.push(at);
                    reasons.insert(at, vec!["Unknown".into()]);
                }
            }
        }
        pairs.extend(kept.iter().map(|at| (top, *at)));
        let holds = Links::new(count, pairs.iter().copied());
        let held_by = Links::new(count, pairs.iter().map(|(from, to)| (*to, *from)));

        let mut nearer = vec![NONE; count];
        let mut line = std::collections::VecDeque::from([top]);
        nearer[top as usize] = top;
        while let Some(at) = line.pop_front() {
            for to in holds.of(at as usize) {
                if nearer[*to as usize] == NONE {
                    nearer[*to as usize] = at;
                    line.push_back(*to);
                }
            }
        }

        let (order, above) = gates(&holds, &held_by, top);
        let mut sizes: Vec<u64> = objects.iter().map(|object| object.bytes).chain([0]).collect();
        for at in order.iter().rev().filter(|at| **at != top) {
            sizes[above[*at as usize] as usize] += sizes[*at as usize];
        }
        for (object, size) in objects.iter_mut().zip(&sizes) {
            object.held = *size;
            let kind = &mut kinds[object.kind as usize];
            kind.count += 1;
            kind.bytes += object.bytes;
        }
        add_held(&mut kinds, &objects, &order, &above, top);
        let bytes = sizes[top as usize];
        Self { kinds, objects, bytes, holds, held_by, reasons, nearer }
    }

    /// The objects of a type, those that hold the most first.
    pub fn of(&self, kind: u32) -> Vec<u32> {
        let mut found: Vec<u32> =
            (0..self.objects.len() as u32).filter(|at| self.objects[*at as usize].kind == kind).collect();
        found.sort_by_key(|at| std::cmp::Reverse(self.objects[*at as usize].held));
        found
    }

    pub fn name(&self, object: u32) -> &str {
        &self.kinds[self.objects[object as usize].kind as usize].name
    }

    /// Why the program itself keeps an object, if it does.
    pub fn reasons(&self, object: u32) -> &[String] {
        self.reasons.get(&object).map_or(&[], |all| all)
    }

    /// The objects that hold this one, the one nearest to the program first.
    pub fn holders(&self, object: u32) -> Vec<u32> {
        let mut found: Vec<u32> = self.held_by.of(object as usize).to_vec();
        found.sort();
        found.dedup();
        found.retain(|at| *at != self.objects.len() as u32 && *at != object);
        let near = self.nearer(object);
        found.sort_by_key(|at| (Some(*at) != near, std::cmp::Reverse(self.objects[*at as usize].held)));
        found
    }

    /// The objects that this one holds, those that hold the most first.
    pub fn holds(&self, object: u32) -> Vec<u32> {
        let mut found: Vec<u32> = self.holds.of(object as usize).to_vec();
        found.sort();
        found.dedup();
        found.sort_by_key(|at| std::cmp::Reverse(self.objects[*at as usize].held));
        found
    }

    /// The object that holds this one on the shortest way to the program
    /// itself. None if that keeps it.
    pub fn nearer(&self, object: u32) -> Option<u32> {
        self.nearer.get(object as usize).copied().filter(|at| *at < self.objects.len() as u32)
    }
}

/// All that can be reached from the top, in an order in which most come
/// after what holds them, and for each the last one that every way from the
/// top goes through: when that goes, it goes too.
fn gates(holds: &Links, held_by: &Links, top: u32) -> (Vec<u32>, Vec<u32>) {
    let count = holds.starts.len() - 1;
    let mut order = Vec::with_capacity(count);
    let mut seen = vec![false; count];
    let mut open = vec![(top, 0)];
    seen[top as usize] = true;
    while let Some((at, next)) = open.last_mut() {
        match holds.of(*at as usize).get(*next) {
            Some(to) => {
                *next += 1;
                if !std::mem::replace(&mut seen[*to as usize], true) {
                    open.push((*to, 0));
                }
            }
            None => {
                order.push(*at);
                open.pop();
            }
        }
    }
    order.reverse();
    let mut rank = vec![NONE; count];
    for (place, at) in order.iter().enumerate() {
        rank[*at as usize] = place as u32;
    }
    let mut above = vec![NONE; count];
    above[top as usize] = top;
    loop {
        let mut changed = false;
        for at in &order[1..] {
            let mut found = NONE;
            for from in held_by.of(*at as usize) {
                if above[*from as usize] == NONE {
                    continue;
                }
                if found == NONE {
                    found = *from;
                    continue;
                }
                let mut other = *from;
                while found != other {
                    match rank[found as usize] > rank[other as usize] {
                        true => found = above[found as usize],
                        false => other = above[other as usize],
                    }
                }
            }
            if above[*at as usize] != found {
                above[*at as usize] = found;
                changed = true;
            }
        }
        if !changed {
            return (order, above);
        }
    }
}

/// Adds up for each type what its objects hold. One that goes with another
/// of its type counts once.
fn add_held(kinds: &mut [Kind], objects: &[Object], order: &[u32], above: &[u32], top: u32) {
    let below = Links::new(above.len(), order.iter().filter(|at| **at != top).map(|at| (above[*at as usize], *at)));
    let mut within = vec![0u32; kinds.len()];
    let mut open = vec![(top, 0)];
    while let Some((at, next)) = open.last_mut() {
        match below.of(*at as usize).get(*next) {
            Some(to) => {
                *next += 1;
                let object = &objects[*to as usize];
                let within = &mut within[object.kind as usize];
                if *within == 0 {
                    kinds[object.kind as usize].held += object.held;
                }
                *within += 1;
                open.push((*to, 0));
            }
            None => {
                if *at != top {
                    within[objects[*at as usize].kind as usize] -= 1;
                }
                open.pop();
            }
        }
    }
}

/// A type in one snapshot, and how much more there is than in another.
#[derive(Clone, Debug, PartialEq)]
pub struct Growth {
    /// None if nothing of it is left.
    pub at: Option<u32>,
    pub kind: Kind,
    pub count: i64,
    pub bytes: i64,
}

/// The types of `now`, and those that there were only before.
pub fn compare(before: Option<&Snapshot>, now: &Snapshot) -> Vec<Growth> {
    let mut old: HashMap<&str, &Kind> =
        before.iter().flat_map(|before| &before.kinds).map(|kind| (&*kind.name, kind)).collect();
    let mut found: Vec<Growth> = now
        .kinds
        .iter()
        .enumerate()
        .map(|(at, kind)| {
            let old = old.remove(&*kind.name);
            let more = |now: u64, get: fn(&Kind) -> u64| match before {
                Some(_) => now as i64 - old.map_or(0, get) as i64,
                None => 0,
            };
            let (count, bytes) = (more(kind.count, |kind| kind.count), more(kind.bytes, |kind| kind.bytes));
            Growth { at: Some(at as u32), kind: kind.clone(), count, bytes }
        })
        .collect();
    found.extend(old.into_values().map(|old| Growth {
        at: None,
        kind: Kind { name: old.name.clone(), ..Default::default() },
        count: -(old.count as i64),
        bytes: -(old.bytes as i64),
    }));
    found
}

/// A small heap for tests: a cache in a static field that keeps two orders,
/// which share a customer, and one order on the stack.
#[cfg(test)]
pub fn sample(orders: u32) -> Snapshot {
    let kinds = ["Shop.Cache", "Shop.Order", "Shop.Customer"].map(|name| Kind { name: name.into(), ..Default::default() });
    let object = |kind, at: u32, bytes| Object { kind, address: 0x1000 + at as u64 * 0x20, bytes, held: 0 };
    let mut objects = vec![object(0, 0, 100), object(2, 1, 50)];
    let mut pairs = Vec::new();
    for at in 2..2 + orders {
        objects.push(object(1, at, 10));
        pairs.extend([(0, at), (at, 1)]);
    }
    let roots = vec![(0, "GC handle".into()), (0, "Static field Shop.Program.Cache".into()), (2, "Local variable or register".into())];
    Snapshot::new(kinds.into(), objects, pairs, roots)
}

#[cfg(test)]
mod tests {
    use super::{Bytes, Kind, Object, Snapshot, Told, compare, sample, source_name};

    #[test]
    fn what_goes_with_an_object_is_added_up() {
        let heap = sample(2);
        let kind = |name: &str| heap.kinds.iter().find(|kind| kind.name == name).unwrap();
        assert_eq!(heap.bytes, 170);
        // The order on the stack lives without the cache, and the customer
        // without each of the orders.
        assert_eq!(kind("Shop.Cache").held, 110);
        assert_eq!((kind("Shop.Order").count, kind("Shop.Order").bytes, kind("Shop.Order").held), (2, 20, 20));
        assert_eq!(kind("Shop.Customer").held, 50);
        assert_eq!(heap.reasons(0), ["Static field Shop.Program.Cache", "GC handle"]);
        assert_eq!((heap.nearer(3), heap.nearer(0), heap.nearer(2)), (Some(0), None, None));
        assert_eq!(heap.holders(1), [2, 3]);
        assert_eq!(heap.holds(3), [1]);
    }

    #[test]
    fn one_that_holds_its_own_type_counts_once() {
        let node = |at| Object { kind: 0, address: at, bytes: 8, held: 0 };
        let kinds = || vec![Kind { name: "Node".into(), ..Default::default() }];
        let list = Snapshot::new(kinds(), vec![node(1), node(2), node(3)], vec![(0, 1), (1, 2), (2, 1)], vec![(0, "x".into())]);
        assert_eq!(list.objects.iter().map(|object| object.held).collect::<Vec<_>>(), [24, 16, 8]);
        assert_eq!((list.kinds[0].held, list.kinds[0].bytes), (24, 24));
        // Nothing told what keeps this circle.
        let circle = Snapshot::new(kinds(), vec![node(1), node(2)], vec![(0, 1), (1, 0)], Vec::new());
        assert_eq!((circle.bytes, circle.reasons(0)), (16, &["Unknown".to_string()][..]));
        assert_eq!(Snapshot::new(Vec::new(), Vec::new(), Vec::new(), Vec::new()).bytes, 0);
    }

    #[test]
    fn two_snapshots_say_what_grew() {
        let (old, new) = (sample(2), sample(5));
        let grown = compare(Some(&old), &new);
        let of = |name: &str| grown.iter().find(|growth| growth.kind.name == name).unwrap();
        assert_eq!((of("Shop.Order").count, of("Shop.Order").bytes, of("Shop.Cache").count), (3, 30, 0));
        let gone = compare(Some(&old), &Snapshot::default());
        assert!(gone.iter().all(|growth| growth.at.is_none() && growth.count < 0) && gone.len() == 3);
        assert!(compare(None, &new).iter().all(|growth| growth.count == 0));
    }

    #[test]
    fn types_have_the_names_of_the_source() {
        let of = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        assert_eq!(source_name("System.String", &[]), "string");
        assert_eq!(source_name("Shop.Cart+Line", &[]), "Shop.Cart.Line");
        let entry = source_name("System.Collections.Generic.Dictionary`2+Entry", &of(&["string", "Shop.Cart"]));
        assert_eq!(entry, "System.Collections.Generic.Dictionary<string, Shop.Cart>.Entry");
        let entry = "Entry[System.String,System.Collections.Generic.List`1[Shop.Cart+Line]]";
        assert_eq!(source_name(entry, &of(&["string", "List<Line>"])), "Entry<string, List<Line>>");
    }

    #[test]
    fn events_of_the_heap_are_read() {
        let long = |numbers: &[u64]| numbers.iter().flat_map(|number| number.to_le_bytes()).collect::<Vec<u8>>();
        let short = |numbers: &[u32]| numbers.iter().flat_map(|number| number.to_le_bytes()).collect::<Vec<u8>>();
        let text = |text: &str| text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let kind = |id: u64, flags: u32, name: &str, of: &[u64]| {
            [long(&[id, 0]), short(&[0, flags]), vec![0], text(name), short(&[of.len() as u32]), long(of)].concat()
        };
        let events = [
            (1, short(&[7, 2, 1, 0])),
            (15, [short(&[2]), vec![0; 2], kind(1, 0, "Shop.Order", &[]), kind(2, 0x108, "", &[1])].concat()),
            (18, [short(&[0, 2]), vec![0; 2], long(&[0x10, 32, 2, 1, 0x40, 24, 1, 0])].concat()),
            (19, [short(&[0, 1]), vec![0; 2], long(&[0x40]), short(&[0])].concat()),
            (38, [short(&[1]), vec![0; 10], long(&[5, 0x10, 1]), short(&[0]), text("All")].concat()),
            (2, short(&[7, 2])),
        ];
        let mut told = Told::default();
        for (number, body) in &events {
            assert!(!told.done);
            told.event(*number, 8, Bytes::new(body));
            // One that is cut off does no harm.
            (0..body.len()).for_each(|end| Told::default().event(*number, 8, Bytes::new(&body[..end])));
        }
        assert!(told.done);
        let heap = told.finish();
        assert_eq!((heap.name(0), heap.name(1)), ("Shop.Order[]", "Shop.Order"));
        assert_eq!((heap.objects[0].held, heap.reasons(0)), (56, &["Static field All".to_string()][..]));
    }

    #[test]
    #[ignore = "reads the heap of the program in RIDERCRAFT_HEAP"]
    fn a_real_heap_is_read() {
        let program = std::env::var("RIDERCRAFT_HEAP").unwrap();
        let mut child = std::process::Command::new(program).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(3));
        let both = [(); 2].map(|_| {
            let began = std::time::Instant::now();
            let heap = Snapshot::take(child.id());
            println!("{:?}", began.elapsed());
            std::thread::sleep(std::time::Duration::from_secs(1));
            heap
        });
        child.kill().ok();
        let [old, new] = both.map(Result::unwrap);
        println!("{} objects, {} bytes", new.objects.len(), new.bytes);
        let mut grown = compare(Some(&old), &new);
        grown.sort_by_key(|growth| std::cmp::Reverse(growth.kind.held));
        for growth in grown.iter().take(25).chain(grown.iter().filter(|growth| growth.kind.name.contains("Leak"))) {
            println!("{:?} {:+} {:+}", growth.kind, growth.count, growth.bytes);
        }
        let at = new.kinds.iter().position(|kind| kind.name == "Leaky.Leaked").unwrap();
        let mut one = Some(new.of(at as u32)[0]);
        while let Some(object) = one {
            println!("{} {:?}", new.name(object), new.reasons(object));
            one = new.nearer(object);
        }
        let grew = grown.iter().find(|growth| growth.kind.name == "Leaky.Leaked").unwrap();
        assert!(grew.count > 0 && grew.kind.held >= grew.kind.bytes + 1000 * grew.kind.count as u64);
        let unknown = (0..new.objects.len() as u32).filter(|at| new.reasons(*at) == ["Unknown"]).count();
        println!("{unknown} objects are kept by something unknown");
    }
}
