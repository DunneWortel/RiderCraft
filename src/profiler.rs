//! Measures where a program spends its time. The runtime looks a thousand
//! times a second at what each thread does, and sends it over the endpoint
//! that every .NET program has.

use std::{
    collections::{BTreeMap, HashMap},
    io::{BufReader, Read},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};

use crate::{
    processes::{self, Stream},
    timeline::{Mark, What},
};

/// Makes the runtime wait for the profiler before it runs anything.
pub const WAIT: &str = "DOTNET_DefaultDiagnosticPortSuspend";

/// How long a program may take until it listens.
const PATIENCE: Duration = Duration::from_secs(15);

pub(crate) const SAMPLES: &str = "Microsoft-DotNETCore-SampleProfiler";
pub(crate) const RUNTIME: &str = "Microsoft-Windows-DotNETRuntime";
const RUNDOWN: &str = "Microsoft-Windows-DotNETRuntimeRundown";

/// Which modules and methods there are.
const NAMES: u64 = 0x8 | 0x10 | 0x20;
/// Garbage collections, and exceptions.
const MARKS: u64 = 0x1 | 0x8000;

const START: [u8; 2] = [2, 3];
const STOP: [u8; 2] = [2, 1];
const RESUME: [u8; 2] = [4, 1];
const SET_VARIABLE: [u8; 2] = [4, 3];

/// A measurement that goes on.
#[derive(Clone, Debug)]
pub struct Session {
    place: String,
    id: u64,
}

impl Session {
    /// Starts to measure a process. `waits` says that it was started with
    /// [`WAIT`] and has to be let go.
    pub fn start(process: u32, waits: bool) -> Result<(Self, Stream)> {
        Self::open(process, waits, true, &[(SAMPLES, 0, 5), (RUNTIME, NAMES | MARKS, 4)])
    }

    /// Asks for the events of `providers`: their name, the kinds and the
    /// level. `names` says whether those of all methods come at the end.
    pub(crate) fn open(
        process: u32,
        waits: bool,
        names: bool,
        providers: &[(&str, u64, u32)],
    ) -> Result<(Self, Stream)> {
        let deadline = Instant::now() + PATIENCE;
        let place = loop {
            match processes::endpoint(process) {
                Some(place) => break place,
                None => ensure!(waits && Instant::now() < deadline, "It is not a .NET program, or has ended."),
            }
            std::thread::sleep(Duration::from_millis(15));
        };
        let mut body = Vec::new();
        body.extend(256u32.to_le_bytes());
        // The format.
        body.extend(1u32.to_le_bytes());
        body.push(names as u8);
        body.extend((providers.len() as u32).to_le_bytes());
        for &(name, keywords, level) in providers {
            body.extend(u64::to_le_bytes(keywords));
            body.extend(level.to_le_bytes());
            body.extend(text(name));
            body.extend(text(""));
        }
        let (stream, answer) = processes::send(&place, START, &body)?;
        #[cfg(unix)]
        stream.set_read_timeout(None)?;
        let id = u64::from_le_bytes(answer.get(..8).context("no session")?.try_into()?);
        if waits {
            // What it starts itself would wait too, and for nobody.
            if let Err(error) = processes::send(&place, SET_VARIABLE, &[text(WAIT), text("0")].concat()) {
                log::warn!("resetting {WAIT}: {error:#}");
            }
            processes::send(&place, RESUME, &[])?;
        }
        Ok((Self { place, id }, stream))
    }

    /// Ends it. What was measured is complete when the stream ends.
    pub fn stop(&self) -> Result<()> {
        processes::send(&self.place, STOP, &self.id.to_le_bytes()).map(drop)
    }
}

/// A text as commands have it.
fn text(text: &str) -> Vec<u8> {
    let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let count = (units.len() as u32).to_le_bytes();
    count.into_iter().chain(units.into_iter().flat_map(u16::to_le_bytes)).collect()
}

/// Reads a part of a block. Past the end there are zeros, and `short` is set.
pub(crate) struct Bytes<'a> {
    pub rest: &'a [u8],
    pub short: bool,
}

impl<'a> Bytes<'a> {
    pub fn new(rest: &'a [u8]) -> Self {
        Self { rest, short: false }
    }

    pub fn take(&mut self, count: usize) -> &'a [u8] {
        match self.rest.split_at_checked(count) {
            Some((taken, rest)) => {
                self.rest = rest;
                taken
            }
            None => {
                (self.rest, self.short) = (&[], true);
                &[]
            }
        }
    }

    pub fn number(&mut self, size: usize) -> u64 {
        self.take(size).iter().rev().fold(0, |number, byte| number << 8 | *byte as u64)
    }

    /// Seven bits in each byte, the lowest first.
    fn packed(&mut self) -> u64 {
        let mut number = 0;
        for at in 0..10 {
            let byte = self.number(1);
            number |= (byte & 0x7f) << (7 * at);
            if byte & 0x80 == 0 {
                break;
            }
        }
        number
    }

    pub fn text(&mut self) -> String {
        let mut units = Vec::new();
        loop {
            match self.number(2) as u16 {
                0 => return String::from_utf16_lossy(&units),
                unit => units.push(unit),
            }
        }
    }
}

/// What the header of an event says. The next one only has what differs.
#[derive(Clone, Default)]
struct Header {
    kind: u32,
    thread: u64,
    stack: u32,
    time: u64,
    size: usize,
}

impl Header {
    fn read(&mut self, bytes: &mut Bytes) {
        let flags = bytes.number(1);
        if flags & 1 != 0 {
            self.kind = bytes.packed() as u32;
        }
        if flags & 2 != 0 {
            // Its number, the thread that wrote it, and the processor.
            (bytes.packed(), bytes.packed(), bytes.packed());
        }
        if flags & 4 != 0 {
            self.thread = bytes.packed();
        }
        if flags & 8 != 0 {
            self.stack = bytes.packed() as u32;
        }
        self.time = self.time.wrapping_add(bytes.packed());
        for flag in [0x10, 0x20] {
            if flags & flag != 0 {
                bytes.take(16);
            }
        }
        if flags & 0x80 != 0 {
            self.size = bytes.packed() as usize;
        }
    }

    /// The form without any of that.
    fn read_whole(&mut self, bytes: &mut Bytes) {
        bytes.take(4);
        self.kind = bytes.number(4) as u32 & 0x7fff_ffff;
        bytes.take(4);
        self.thread = bytes.number(8);
        bytes.take(12);
        self.stack = bytes.number(4) as u32;
        self.time = bytes.number(8);
        bytes.take(32);
        self.size = bytes.number(4) as usize;
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Method {
    pub space: String,
    pub name: String,
    /// The types of its parameters.
    pub takes: String,
    pub module: Option<PathBuf>,
    pub token: u32,
}

/// One thread at one moment.
struct Seen {
    thread: u64,
    stack: usize,
    time: u64,
    managed: bool,
}

/// Is told each event: its provider, its number, how many bytes an address
/// has, and what it says.
type Hears<'a> = Box<dyn FnMut(&str, u32, usize, Bytes) + 'a>;

/// Tells `hears` all events until the stream ends.
pub(crate) fn listen<'a>(stream: impl Read, hears: impl FnMut(&str, u32, usize, Bytes) + 'a) -> Result<()> {
    Reading { hears: Some(Box::new(hears)), ..Default::default() }.all(stream)
}

#[derive(Default)]
struct Reading<'a> {
    /// Gets the events in place of what follows.
    hears: Option<Hears<'a>>,
    /// The provider and the number of each kind of event.
    kinds: HashMap<u32, (String, u32)>,
    /// The stacks that events can speak of now.
    recent: HashMap<u32, usize>,
    stacks: Vec<Vec<u64>>,
    known: HashMap<Vec<u64>, usize>,
    samples: Vec<Seen>,
    marks: Vec<Mark>,
    /// By where their code starts: where it ends, and what it is.
    methods: BTreeMap<u64, (u64, u64, Method)>,
    modules: HashMap<u64, PathBuf>,
    frequency: u64,
    wide: bool,
}

/// A thread for a short time. All times are in nanoseconds, from the start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub thread: u64,
    /// Where it was, in the trace's stacks.
    pub stack: usize,
    pub managed: bool,
    pub start: u64,
    pub time: u64,
}

/// What was measured: where each thread was at each time.
#[derive(Debug, Default)]
pub struct Trace {
    pub methods: Vec<Method>,
    /// The methods from the first to the last one called.
    pub stacks: Vec<Vec<usize>>,
    pub samples: Vec<Sample>,
    pub marks: Vec<Mark>,
    /// As it came, to keep it in a file.
    pub raw: Vec<u8>,
}

/// Keeps what is read.
struct Kept<R> {
    stream: R,
    raw: Vec<u8>,
}

impl<R: Read> Read for Kept<R> {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        let count = self.stream.read(into)?;
        self.raw.extend(&into[..count]);
        Ok(count)
    }
}

/// Stands for code that is not the runtime's.
const UNKNOWN: &str = "[unknown code]";

/// Whether a thread stands still: it is in native code that waits, or that
/// reads what someone types.
fn idles(methods: &[Method], stack: &[usize]) -> bool {
    let mut last = stack.iter().rev().map(|at| &methods[*at]).filter(|method| !method.name.starts_with("IL_STUB"));
    let Some(first) = last.next() else { return false };
    let console = |method: &Method| method.space.contains("Console");
    first.waits() || (first.name.starts_with("Read") && (console(first) || last.take(3).any(console)))
}

/// Whether the time of a thread is shown.
pub fn counts(methods: &[Method], stack: &[usize], managed: bool, waiting: bool) -> bool {
    // The runtime only does this because it is measured.
    let extra = |at: &usize| methods[*at].name == "InitializeDefaultEventSources";
    let idle = !waiting && !managed && idles(methods, stack);
    !stack.is_empty() && !idle && !stack.iter().take(3).any(extra)
}

impl Trace {
    /// Reads until the program has said all.
    pub fn read(stream: impl Read) -> Result<Self> {
        let mut reading = Reading::default();
        let mut kept = Kept { stream, raw: Vec::new() };
        let ended = reading.all(&mut kept);
        match ended {
            // A program that was killed leaves what it had sent.
            Err(error) if reading.samples.is_empty() => Err(error),
            _ => Ok(Self { raw: kept.raw, ..reading.finish() }),
        }
    }

    /// Reads one from a file, as this and `dotnet-trace` write them.
    pub fn open(file: &Path) -> Result<Self> {
        let trace = Self::read(BufReader::new(std::fs::File::open(file)?))?;
        ensure!(!trace.samples.is_empty(), "It does not say where the program spent its time.");
        Ok(trace)
    }

    /// Of threads that did one thing after the other: the thread, the
    /// stack, whether it was in managed code, and how long.
    #[cfg(test)]
    pub fn of(methods: Vec<Method>, times: Vec<(u64, Vec<usize>, bool, u64)>) -> Self {
        let mut ends: HashMap<u64, u64> = HashMap::new();
        let mut trace = Self { methods, ..Default::default() };
        for (thread, stack, managed, time) in times {
            let end = ends.entry(thread).or_default();
            trace.samples.push(Sample { thread, stack: trace.stacks.len(), managed, start: *end, time });
            trace.stacks.push(stack);
            *end += time;
        }
        trace
    }
}

/// Blocks are padded by where they are in the stream.
struct Counted<R> {
    stream: R,
    at: usize,
}

impl<R: Read> Counted<R> {
    fn bytes(&mut self, count: usize) -> Result<Vec<u8>> {
        ensure!(count < 1 << 28, "a block that is too large");
        let mut bytes = vec![0; count];
        self.stream.read_exact(&mut bytes).context("the trace is cut off")?;
        self.at += count;
        Ok(bytes)
    }

    fn number(&mut self) -> Result<u32> {
        Ok(Bytes::new(&self.bytes(4)?).number(4) as u32)
    }
}

impl Reading<'_> {
    fn all(&mut self, stream: impl Read) -> Result<()> {
        let mut stream = Counted { stream, at: 0 };
        ensure!(stream.bytes(8)? == b"Nettrace", "this is no trace");
        let size = stream.number()? as usize;
        ensure!(stream.bytes(size)? == b"!FastSerialization.1", "a trace of an unknown kind");
        while self.object(&mut stream)? {}
        Ok(())
    }

    /// Reads the next object. There is none after the last.
    fn object(&mut self, stream: &mut Counted<impl Read>) -> Result<bool> {
        const BEGIN: u8 = 5;
        const END: u8 = 6;
        const NOTHING: u8 = 1;
        match stream.bytes(1)?[0] {
            NOTHING => return Ok(false),
            BEGIN => {}
            tag => bail!("an unknown tag: {tag}"),
        }
        ensure!(stream.bytes(2)? == [BEGIN, NOTHING], "an object without a type");
        stream.bytes(8)?;
        let size = stream.number()? as usize;
        let name = stream.bytes(size)?;
        stream.bytes(1)?;
        if name == b"Trace" {
            let data = stream.bytes(48)?;
            let mut bytes = Bytes::new(&data[24..]);
            self.frequency = bytes.number(8).max(1);
            self.wide = bytes.number(4) == 8;
        } else {
            let size = stream.number()? as usize;
            stream.bytes(stream.at.next_multiple_of(4) - stream.at)?;
            let block = stream.bytes(size)?;
            match &*name {
                b"StackBlock" => self.stacks(&block),
                b"EventBlock" | b"MetadataBlock" => self.events(&block, name == b"MetadataBlock"),
                // From here on numbers of stacks mean other ones.
                b"SPBlock" => self.recent.clear(),
                _ => {}
            }
        }
        ensure!(stream.bytes(1)? == [END], "an object without an end");
        Ok(true)
    }

    fn stacks(&mut self, block: &[u8]) {
        let mut bytes = Bytes::new(block);
        let (first, count) = (bytes.number(4) as u32, bytes.number(4) as u32);
        let size = if self.wide { 8 } else { 4 };
        for id in 0..count {
            let length = bytes.number(4) as usize;
            let stack: Vec<u64> = bytes.take(length).chunks_exact(size).map(|at| Bytes::new(at).number(size)).collect();
            if bytes.short {
                return;
            }
            let place = match self.known.get(&stack) {
                Some(place) => *place,
                None => {
                    self.stacks.push(stack.clone());
                    self.known.insert(stack, self.stacks.len() - 1);
                    self.stacks.len() - 1
                }
            };
            self.recent.insert(first.wrapping_add(id), place);
        }
    }

    fn events(&mut self, block: &[u8], describes: bool) {
        let mut bytes = Bytes::new(block);
        let size = bytes.number(2) as usize;
        let packed = bytes.number(2) & 1 != 0;
        bytes.take(size.saturating_sub(4));
        let mut header = Header::default();
        while !bytes.rest.is_empty() {
            match packed {
                true => header.read(&mut bytes),
                false => header.read_whole(&mut bytes),
            }
            let body = bytes.take(header.size);
            if bytes.short {
                return;
            }
            if !packed {
                bytes.take(header.size.next_multiple_of(4) - header.size);
            }
            let mut body = Bytes::new(body);
            if describes {
                let kind = body.number(4) as u32;
                let provider = body.text();
                self.kinds.insert(kind, (provider, body.number(4) as u32));
            } else {
                self.event(&header, body);
            }
        }
    }

    fn event(&mut self, header: &Header, mut body: Bytes) {
        let Some((provider, number)) = self.kinds.get(&header.kind) else { return };
        if let Some(hears) = &mut self.hears {
            return hears(provider, *number, if self.wide { 8 } else { 4 }, body);
        }
        match (&**provider, number) {
            (SAMPLES, 0) => {
                if let Some(stack) = self.recent.get(&header.stack) {
                    let managed = body.number(4) == 2;
                    self.samples.push(Seen { thread: header.thread, stack: *stack, time: header.time, managed });
                }
            }
            // A garbage collection starts and ends.
            (RUNTIME, 1) => {
                let (count, generation) = (body.number(4), body.number(4));
                let what = What::Collection { count, generation };
                self.marks.push(Mark { start: header.time, end: header.time, thread: header.thread, what });
            }
            (RUNTIME, 2) => {
                let ended = body.number(4);
                let same = |mark: &&mut Mark| matches!(mark.what, What::Collection { count, .. } if count == ended);
                if let Some(mark) = self.marks.iter_mut().rev().find(same) {
                    mark.end = header.time;
                }
            }
            (RUNTIME, 80) => {
                let what = What::Exception { kind: body.text(), message: body.text() };
                self.marks.push(Mark { start: header.time, end: header.time, thread: header.thread, what });
            }
            // Loaded, and there at the end.
            (RUNTIME, 143) | (RUNDOWN, 143 | 144) => {
                let (_, module, start) = (body.number(8), body.number(8), body.number(8));
                let (size, token, _) = (body.number(4), body.number(4) as u32, body.number(4));
                let (space, name, signature) = (body.text(), body.text(), body.text());
                let method = Method { space, name, takes: takes(&signature), module: None, token };
                self.methods.insert(start, (start + size, module, method));
            }
            (RUNTIME, 152) | (RUNDOWN, 153 | 154) => {
                let module = body.number(8);
                body.take(16);
                let path = body.text();
                if !path.is_empty() {
                    self.modules.insert(module, path.into());
                }
            }
            _ => {}
        }
    }

    fn finish(self) -> Trace {
        // The same method can have been compiled more than once.
        let mut all: Vec<Method> = vec![Method { name: UNKNOWN.into(), ..Default::default() }];
        let mut numbers: HashMap<(u64, u32, String), usize> = HashMap::new();
        let mut number = |module: u64, method: &Method| {
            let key = (module, method.token, format!("{}.{}({}", method.space, method.name, method.takes));
            *numbers.entry(key).or_insert_with(|| {
                all.push(Method { module: self.modules.get(&module).cloned(), ..method.clone() });
                all.len() - 1
            })
        };
        let mut seen: HashMap<usize, Vec<usize>> = HashMap::new();
        for sample in &self.samples {
            seen.entry(sample.stack).or_insert_with(|| {
                let mut names = Vec::new();
                for (at, address) in self.stacks[sample.stack].iter().enumerate().rev() {
                    // Where a call returns to can be past the end of a method.
                    let address = address.saturating_sub((at > 0) as u64);
                    let found = self.methods.range(..=address).next_back().filter(|(_, (end, ..))| address < *end);
                    let name = found.map_or(0, |(_, (_, module, method))| number(*module, method));
                    if name != 0 || names.last() != Some(&0) {
                        names.push(name);
                    }
                }
                names
            });
        }

        // A sample stands for the time until the next one of its thread.
        let mut threads: BTreeMap<u64, Vec<&Seen>> = BTreeMap::new();
        for sample in &self.samples {
            threads.entry(sample.thread).or_default().push(sample);
        }
        let mut steps: Vec<u64> =
            threads.values().flat_map(|all| all.windows(2).map(|two| two[1].time.saturating_sub(two[0].time))).collect();
        steps.sort();
        let usual = steps.get(steps.len() / 2).copied().unwrap_or(self.frequency / 1000);
        let marks = self.marks.iter().map(|mark| mark.start);
        let first = self.samples.iter().map(|sample| sample.time).chain(marks).min().unwrap_or(0);
        let nanos = |ticks: u64| (ticks as u128 * 1_000_000_000 / self.frequency as u128) as u64;
        let mut stacks: Vec<Vec<usize>> = Vec::new();
        let mut places: HashMap<usize, usize> = HashMap::new();
        for (stack, names) in seen {
            places.insert(stack, stacks.len());
            stacks.push(names);
        }
        let mut found = Vec::with_capacity(self.samples.len());
        for (thread, samples) in &threads {
            for (at, sample) in samples.iter().enumerate() {
                let step = samples.get(at + 1).map_or(usual, |next| next.time.saturating_sub(sample.time));
                // A number can be given to another thread later.
                let time = nanos(step.min(usual.saturating_mul(100)));
                let (stack, start) = (places[&sample.stack], nanos(sample.time - first));
                found.push(Sample { thread: *thread, stack, managed: sample.managed, start, time });
            }
        }
        let mut marks = self.marks;
        for mark in &mut marks {
            (mark.start, mark.end) = (nanos(mark.start - first), nanos(mark.end.saturating_sub(first)));
        }
        marks.sort_by_key(|mark| mark.start);
        Trace { methods: all, stacks, samples: found, marks, raw: Vec::new() }
    }
}

/// The parameters in `class System.String  (int32,class System.String)`.
fn takes(signature: &str) -> String {
    let inner = signature.split_once('(').map_or("", |(_, rest)| rest.strip_suffix(')').unwrap_or(rest));
    let mut found = String::new();
    let mut word = String::new();
    for letter in inner.chars().chain(['\0']) {
        if letter.is_alphanumeric() || "_.`!+/".contains(letter) {
            word.push(letter);
            continue;
        }
        let name = word.rsplit(['.', '+', '/']).next().unwrap_or_default();
        let generic;
        found += match name {
            "class" | "valuetype" | "value" | "instance" | "required_modifier" => "",
            "unsigned" => "u",
            "int8" => "sbyte",
            "int16" => "short",
            "int32" => "int",
            "int64" => "long",
            "float32" => "float",
            "float64" => "double",
            "uint8" => "byte",
            "uint16" => "ushort",
            "uint32" => "uint",
            "uint64" => "ulong",
            "String" => "string",
            "Object" => "object",
            "Boolean" => "bool",
            "wchar" => "char",
            // Parameters of the type, and of the method.
            "!0" | "!!0" => "T",
            name if name.starts_with('!') => {
                let number = name.trim_start_matches('!').parse().unwrap_or(0) + 1;
                generic = format!("T{number}");
                &generic
            }
            name => name.split('`').next().unwrap_or(name),
        };
        word.clear();
        match letter {
            ',' => found += ", ",
            ' ' | '\0' => {}
            letter => found.push(letter),
        }
    }
    found.replace("usbyte", "byte")
}

impl Method {
    /// The type and the name as they are in the source.
    pub fn shown(&self) -> String {
        if self.space.is_empty() {
            return self.name.clone();
        }
        let plain = |name: &str| name.split(['`', '[']).next().unwrap_or(name).to_string();
        let whole = self.space.split('[').next().unwrap_or(&self.space);
        let (_, types) = whole.rsplit_once('.').unwrap_or(("", whole));
        // What the compiler made stands for the method it was made from.
        let mut within = None;
        let mut names = Vec::new();
        for name in types.split(['+', '/']) {
            match origin(name) {
                Some(origin) => within = Some(origin),
                None if name.starts_with('<') => {}
                None => names.push(plain(name)),
            }
        }
        let Some(Origin { of, inner }) = origin(&self.name).or(within.filter(|_| self.name == "MoveNext")) else {
            return self.finish_name(names, &plain(&self.name));
        };
        names.push(of);
        names.extend(inner);
        names.join(".")
    }

    fn finish_name(&self, mut names: Vec<String>, name: &str) -> String {
        match name {
            ".ctor" | ".cctor" => {
                let last = names.last().cloned().unwrap_or_default();
                format!("{}{}", if name == ".cctor" { "static " } else { "new " }, last)
            }
            _ => {
                let accessor = |(prefix, end): &(&str, &str)| Some(format!("{}.{end}", name.strip_prefix(prefix)?));
                let known = [("get_", "get"), ("set_", "set"), ("add_", "add"), ("remove_", "remove")];
                names.push(known.iter().find_map(accessor).unwrap_or_else(|| name.into()));
                names.join(".")
            }
        }
    }

    pub fn namespace(&self) -> &str {
        let whole = self.space.split('[').next().unwrap_or_default();
        whole.split(['+', '/']).next().and_then(|name| name.rsplit_once('.')).map_or("", |(space, _)| space)
    }

    /// Whether a thread whose native code this called only waits.
    fn waits(&self) -> bool {
        const WAITS: [&str; 5] = ["Wait", "Sleep", "Join", "Poll", "GetQueuedCompletionStatus"];
        let own = ["System.", "Internal", "Interop", "Microsoft.Win32."].iter().any(|own| self.space.starts_with(own));
        own && WAITS.iter().any(|word| self.name.contains(word))
    }
}

/// The method that something was made from, and its own name if it has one.
struct Origin {
    of: String,
    inner: Option<String>,
}

fn origin(name: &str) -> Option<Origin> {
    let rest = name.strip_prefix('<')?;
    // `<<Main>$>g__Work|0_1` has another one inside.
    let end = match rest.starts_with('<') {
        true => rest.rfind('>')?,
        false => rest.find('>')?,
    };
    let (inner, rest) = (&rest[..end], &rest[end + 1..]);
    if inner.is_empty() {
        return None;
    }
    let (of, outer) = match origin(inner) {
        Some(origin) => (origin.of, origin.inner),
        None => (inner.strip_prefix("get_").or(inner.strip_prefix("set_")).unwrap_or(inner).to_string(), None),
    };
    let inner = if let Some(local) = rest.strip_prefix("g__") {
        Some(local.split('|').next().unwrap_or(local).to_string())
    } else {
        outer.or_else(|| rest.starts_with("b__").then(|| "lambda".to_string()))
    };
    Some(Origin { of, inner })
}

/// A method where it was called, or a thread.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    /// What it is, unless it is a thread.
    pub method: Option<usize>,
    pub name: String,
    /// In nanoseconds, with and without what it called.
    pub total: u64,
    pub own: u64,
    /// The slowest first.
    pub children: Vec<usize>,
}

/// What a trace says when it is added up.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub methods: Rc<Vec<Method>>,
    pub nodes: Vec<Node>,
    /// The threads, in `nodes`.
    pub roots: Vec<usize>,
    /// Each method once, wherever it was called, by its own time.
    pub spots: Vec<Node>,
    pub total: u64,
}

impl Report {
    /// Adds up the times, those where a thread only waited if they are
    /// asked for, and only those in a stretch of time if there is one.
    pub fn new(trace: &Trace, methods: Rc<Vec<Method>>, waiting: bool, within: Option<&Range<u64>>) -> Self {
        let mut report = Self { methods, ..Default::default() };
        let mut times: HashMap<(u64, usize, bool), u64> = HashMap::new();
        for Sample { thread, stack, managed, start, time } in &trace.samples {
            let time = match within {
                Some(within) => (start + time).min(within.end).saturating_sub(*start.max(&within.start)),
                None => *time,
            };
            if time > 0 {
                *times.entry((*thread, *stack, *managed)).or_default() += time;
            }
        }
        let mut times: Vec<_> = times.into_iter().map(|((a, b, c), time)| (a, &trace.stacks[b], c, time)).collect();
        times.sort();
        let mut under: HashMap<(usize, usize), usize> = HashMap::new();
        let mut spots: HashMap<usize, (u64, u64)> = HashMap::new();
        let mut threads: BTreeMap<u64, usize> = BTreeMap::new();
        for (thread, stack, managed, time) in &times {
            if !counts(&report.methods, stack, *managed, waiting) {
                continue;
            }
            let stack: &Vec<usize> = stack;
            let mut at = *threads.entry(*thread).or_insert_with(|| {
                report.nodes.push(Node { method: None, name: String::new(), total: 0, own: 0, children: Vec::new() });
                report.nodes.len() - 1
            });
            report.total += time;
            report.nodes[at].total += time;
            for method in stack {
                at = *under.entry((at, *method)).or_insert_with(|| {
                    let name = report.methods[*method].shown();
                    let new = report.nodes.len();
                    report.nodes.push(Node { method: Some(*method), name, total: 0, own: 0, children: Vec::new() });
                    report.nodes[at].children.push(new);
                    new
                });
                report.nodes[at].total += time;
            }
            report.nodes[at].own += time;
            // One that calls itself is there once.
            let mut once = stack.clone();
            once.sort();
            once.dedup();
            for method in once {
                spots.entry(method).or_default().0 += time;
            }
            spots.entry(stack[stack.len() - 1]).or_default().1 += time;
        }
        for (thread, at) in &threads {
            report.nodes[*at].name = report.thread(*thread, *at);
        }
        let times: Vec<u64> = report.nodes.iter().map(|node| node.total).collect();
        for node in &mut report.nodes {
            node.children.sort_by_key(|at| std::cmp::Reverse(times[*at]));
        }
        report.roots = threads.into_values().collect();
        report.roots.sort_by_key(|at| std::cmp::Reverse(times[*at]));
        report.spots = spots
            .into_iter()
            .map(|(method, (total, own))| {
                let name = report.methods[method].shown();
                Node { method: Some(method), name, total, own, children: Vec::new() }
            })
            .collect();
        report.spots.sort_by(|a, b| (b.own, b.total, &a.name).cmp(&(a.own, a.total, &b.name)));
        report
    }

    /// Says what a thread is by what it started with.
    fn thread(&self, id: u64, at: usize) -> String {
        // The runtime's own code comes before it.
        fn starts(report: &Report, at: usize, depth: usize, test: &dyn Fn(&Method) -> bool) -> bool {
            report.nodes[at].children.iter().any(|at| {
                let method = report.nodes[*at].method.map(|method| &report.methods[method]);
                method.is_some_and(test) || (depth > 0 && starts(report, *at, depth - 1, test))
            })
        }
        let starts = |test| starts(self, at, 2, test);
        if starts(&|method| matches!(&*method.name, "Main" | "<Main>$" | "<Main>" | "CallEntryPoint")) {
            format!("Main thread ({id})")
        } else if starts(&|method| method.space.contains("ThreadPool")) {
            format!("Thread pool ({id})")
        } else {
            format!("Thread ({id})")
        }
    }
}

/// Where the source of a method is: the file and the row.
pub fn source(module: &Path, token: u32) -> Option<(PathBuf, usize)> {
    let (file, line) = debugger::source(module, token)?;
    Some((file, line.saturating_sub(1) as usize))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn method(space: &str, name: &str) -> Method {
        Method { space: space.into(), name: name.into(), ..Default::default() }
    }

    /// Writes a trace as the runtime does.
    #[derive(Default)]
    struct Writer(Vec<u8>);

    impl Writer {
        fn object(&mut self, name: &str, body: &[u8]) {
            self.0.extend([5, 5, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
            self.0.extend((name.len() as u32).to_le_bytes());
            self.0.extend(name.as_bytes());
            self.0.push(6);
            if name != "Trace" {
                self.0.extend((body.len() as u32).to_le_bytes());
                self.0.resize(self.0.len().next_multiple_of(4), 0);
            }
            self.0.extend(body);
            self.0.push(6);
        }
    }

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
    }

    /// Events with short headers: their kind, thread, stack, how much later
    /// than the last one, and what they say.
    fn events(all: &[(u8, u8, u8, u8, Vec<u8>)]) -> Vec<u8> {
        let mut block = vec![4, 0, 1, 0];
        for (kind, thread, stack, later, body) in all {
            block.extend([0x80 | 1 | 4 | 8, *kind, *thread, *stack, *later]);
            block.extend([body.len() as u8 | 0x80, (body.len() >> 7) as u8]);
            block.extend(body);
        }
        block
    }

    fn written() -> Vec<u8> {
        let mut all = Writer(b"Nettrace\x14\0\0\0!FastSerialization.1".to_vec());
        let mut head = vec![0; 24];
        head.extend(1000u64.to_le_bytes());
        head.extend(8u32.to_le_bytes());
        head.resize(48, 0);
        all.object("Trace", &head);
        let kind = |number: u32, provider: &str, event: u32| {
            [number.to_le_bytes().to_vec(), utf16(provider), event.to_le_bytes().to_vec()].concat()
        };
        let kinds = [
            kind(1, SAMPLES, 0),
            kind(2, RUNDOWN, 144),
            kind(3, RUNDOWN, 154),
            kind(4, RUNTIME, 1),
            kind(5, RUNTIME, 2),
            kind(6, RUNTIME, 80),
        ];
        all.object("MetadataBlock", &events(&kinds.map(|body| (0, 0, 0, 0, body))));
        // Two stacks, the last call first: Work from Main, and Main alone.
        let mut stacks = [1u32.to_le_bytes(), 2u32.to_le_bytes(), 16u32.to_le_bytes()].concat();
        stacks.extend([0x2010u64, 0x1050].map(u64::to_le_bytes).concat());
        stacks.extend(8u32.to_le_bytes());
        stacks.extend(0x1010u64.to_le_bytes());
        all.object("StackBlock", &stacks);
        let managed = 2u32.to_le_bytes().to_vec();
        let samples = [(1, 7, 1, 1), (1, 7, 1, 1), (1, 7, 2, 1), (1, 7, 2, 1)];
        all.object("EventBlock", &events(&samples.map(|(a, b, c, d)| (a, b, c, d, managed.clone()))));
        let numbers = |all: &[u32]| all.iter().flat_map(|number| number.to_le_bytes()).collect::<Vec<u8>>();
        let thrown = [utf16("Shop.Empty"), utf16("nothing")].concat();
        let marks = [(4, 7, 0, 2, numbers(&[4, 1, 0, 0])), (6, 7, 0, 1, thrown), (5, 7, 0, 1, numbers(&[4, 1]))];
        all.object("EventBlock", &events(&marks));
        let named = |start: u64, token: u32, name: &str| {
            let numbers = [9u64, 5, start].map(u64::to_le_bytes).concat();
            // Main ends where the call in it returns to.
            let sizes = [0x50u32, token, 0].map(u32::to_le_bytes).concat();
            [numbers, sizes, utf16("Shop.Cart"), utf16(name), utf16("void  (int32,wchar[])")].concat()
        };
        let module = [5u64.to_le_bytes().to_vec(), vec![0; 16], utf16("C:/Shop.dll")].concat();
        let names = [(2, named(0x1000, 0x0600_0001, "Main")), (2, named(0x2000, 0x0600_0002, "Work")), (3, module)];
        all.object("EventBlock", &events(&names.map(|(kind, body)| (kind, 1, 0, 0, body))));
        all.0.push(1);
        all.0
    }

    #[test]
    fn a_trace_is_read() {
        let trace = Trace::read(&*written()).unwrap();
        assert_eq!(trace.raw, written());
        let collected = Mark { start: 1_000_000, end: 3_000_000, thread: 7, what: What::Collection { count: 4, generation: 1 } };
        let what = What::Exception { kind: "Shop.Empty".into(), message: "nothing".into() };
        assert_eq!(trace.marks, [collected, Mark { start: 2_000_000, end: 2_000_000, thread: 7, what }]);
        let part = Report::new(&trace, Rc::new(trace.methods.clone()), false, Some(&(500_000..2_500_000)));
        assert_eq!(part.total, 2_000_000);
        let own: Vec<_> = part.spots.iter().map(|node| (&*node.name, node.own)).collect();
        assert_eq!(own, [("Cart.Work", 1_500_000), ("Cart.Main", 500_000)]);
        let report = Report::new(&trace, Rc::new(trace.methods.clone()), false, None);
        assert_eq!(report.total, 4_000_000);
        let lines = |nodes: &[Node]| -> Vec<(String, u64, u64)> {
            nodes.iter().map(|node| (node.name.clone(), node.total / 1_000_000, node.own / 1_000_000)).collect()
        };
        let line = |name: &str, total, own| (name.to_string(), total, own);
        let thread = &report.nodes[report.roots[0]];
        assert_eq!(thread.name, "Main thread (7)");
        let main = &report.nodes[thread.children[0]];
        assert_eq!(lines(std::slice::from_ref(main)), [line("Cart.Main", 4, 2)]);
        assert_eq!(lines(&report.nodes[main.children[0]..][..1]), [line("Cart.Work", 2, 2)]);
        assert_eq!(lines(&report.spots), [line("Cart.Main", 4, 2), line("Cart.Work", 2, 2)]);
        let work = trace.methods.iter().find(|method| method.name == "Work").unwrap();
        assert_eq!((&*work.takes, work.token), ("int, char[]", 0x0600_0002));
        assert_eq!(work.module.as_deref(), Some(Path::new("C:/Shop.dll")));
    }

    #[test]
    fn a_trace_that_is_cut_off_says_what_it_can() {
        let whole = written();
        // Wherever that is, it never panics.
        for end in 0..whole.len() {
            let _ = Trace::read(&whole[..end]);
        }
        assert!(Trace::read(&whole[..whole.len() - 1]).is_ok());
        assert!(Trace::read(&whole[..100]).is_err());
        assert!(Trace::read(&b"something else entirely"[..]).is_err());
    }

    #[test]
    fn methods_have_the_names_of_the_source() {
        let shown = |space, name| method(space, name).shown();
        assert_eq!(shown("Shop.Cart", "Add"), "Cart.Add");
        assert_eq!(shown("Shop.Cart+Line", ".ctor"), "new Line");
        assert_eq!(shown("Shop.Cart", "get_Total"), "Cart.Total.get");
        assert_eq!(shown("System.Collections.Generic.List`1[System.__Canon]", "Sort"), "List.Sort");
        assert_eq!(shown("Shop.Cart+<PayAsync>d__3", "MoveNext"), "Cart.PayAsync");
        assert_eq!(shown("Shop.Cart+<>c", "<Sum>b__4_0"), "Cart.Sum.lambda");
        assert_eq!(shown("Program", "<<Main>$>g__Work|0_1"), "Program.Main.Work");
        assert_eq!(shown("Program+<<<Main>$>g__Work|0_1>d", "MoveNext"), "Program.Main.Work");
        assert_eq!(shown("Program", "<Main>$"), "Program.Main");
        assert_eq!(shown("System.Console", "<get_Out>g__EnsureInitialized|26_0"), "Console.Out.EnsureInitialized");
        assert_eq!(method("Shop.Cart+Line", "Add").namespace(), "Shop");
    }

    #[test]
    fn parameters_have_the_types_of_the_source() {
        assert_eq!(takes("instance void  (class System.String,unsigned int8[])"), "string, byte[]");
        assert_eq!(takes("void  (value class System.Span`1<!!0>,!1&)"), "Span<T>, T2&");
        assert_eq!(takes("void  ()"), "");
    }

    #[test]
    fn time_spent_waiting_counts_only_when_asked_for() {
        let methods = vec![
            method("Program", "Main"),
            method("System.Threading.Thread", "SleepInternal"),
            method("Shop.Queue", "WaitForNothing"),
            method("System.ConsolePal", "ReadLine"),
            method("Interop+Kernel32", "ReadFile"),
            method("System.IO.FileStream", "Read"),
        ];
        let measured = |stack: &[usize], managed, waiting| {
            let trace = Trace::of(Vec::new(), vec![(1, stack.to_vec(), managed, 5)]);
            Report::new(&trace, Rc::new(methods.clone()), waiting, None).total
        };
        // Asleep, at the start of a sleep, and in a method of the user.
        assert_eq!(measured(&[0, 1], false, false), 0);
        assert_eq!(measured(&[0, 1], false, true), 5);
        assert_eq!(measured(&[0, 1], true, false), 5);
        assert_eq!(measured(&[0, 2], false, false), 5);
        // What someone types, and what a disk says.
        assert_eq!(measured(&[0, 3, 4], false, false), 0);
        assert_eq!(measured(&[0, 5, 4], false, false), 5);
    }

    #[test]
    fn a_method_that_calls_itself_counts_once() {
        let trace = Trace::of(vec![method("A", "B")], vec![(1, vec![0, 0, 0], true, 6)]);
        let report = Report::new(&trace, Rc::new(trace.methods.clone()), false, None);
        assert_eq!((report.spots[0].total, report.spots[0].own), (6, 6));
    }

    #[test]
    #[ignore = "profiles the program in RIDERCRAFT_PROFILE"]
    fn a_real_program_is_measured() {
        let program = std::env::var("RIDERCRAFT_PROFILE").unwrap();
        let mut child = std::process::Command::new(program).env(WAIT, "1").spawn().unwrap();
        let (session, stream) = Session::start(child.id(), true).unwrap();
        let stop = std::env::var_os("RIDERCRAFT_PROFILE_STOP").is_some();
        let reader = std::thread::spawn(move || Trace::read(std::io::BufReader::new(stream)).unwrap());
        if stop {
            std::thread::sleep(Duration::from_secs(1));
            session.stop().unwrap();
        }
        let trace = reader.join().unwrap();
        println!("exit {:?}", if stop { child.kill().ok(); None } else { child.wait().ok() });
        let mut kinds: HashMap<(bool, String), u64> = HashMap::new();
        for Sample { stack, managed, time, .. } in &trace.samples {
            let last = *trace.stacks[*stack].last().unwrap();
            *kinds.entry((*managed, trace.methods[last].shown())).or_default() += time / 1000;
        }
        println!("{} marks: {:#?}", trace.marks.len(), &trace.marks[..trace.marks.len().min(12)]);
        let file = std::env::temp_dir().join(format!("ridercraft-{}.nettrace", std::process::id()));
        std::fs::write(&file, &trace.raw).unwrap();
        let again = Trace::open(&file).unwrap();
        std::fs::remove_file(&file).ok();
        assert_eq!((again.samples.len(), again.marks), (trace.samples.len(), trace.marks.clone()));
        println!("{kinds:#?}");
        for waiting in [true, false] {
            let report = Report::new(&trace, Rc::new(trace.methods.clone()), waiting, None);
            println!("== waiting {waiting} {} ms", report.total / 1_000_000);
            fn show(report: &Report, at: usize, depth: usize) {
                let node = &report.nodes[at];
                if depth > 14 || node.total < 5_000_000 {
                    return;
                }
                let method = node.method.map(|m| &report.methods[m]);
                println!(
                    "{:indent$}{} ({}) {} / {} ms {:?}",
                    "", node.name, method.map_or("", |m| &m.takes), node.total / 1_000_000, node.own / 1_000_000,
                    method.and_then(|m| source(m.module.as_ref()?, m.token)), indent = depth * 2,
                );
                node.children.iter().for_each(|at| show(report, *at, depth + 1));
            }
            report.roots.iter().for_each(|at| show(&report, *at, 0));
            for node in report.spots.iter().take(12) {
                println!("{} {} {}", node.own / 1_000_000, node.total / 1_000_000, node.name);
            }
        }
    }
}
