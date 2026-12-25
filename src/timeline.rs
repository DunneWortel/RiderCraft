//! When a program did what it did: how busy each thread was over time, and
//! the garbage collections and exceptions in it.

use std::{collections::BTreeMap, ops::Range};

use crate::profiler::{Method, Trace, counts};

/// Something that happened, in nanoseconds from the start.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub start: u64,
    pub end: u64,
    pub thread: u64,
    pub what: What,
}

#[derive(Clone, Debug, PartialEq)]
pub enum What {
    Collection { count: u64, generation: u64 },
    Exception { kind: String, message: String },
}

impl Mark {
    pub fn collects(&self) -> bool {
        matches!(self.what, What::Collection { .. })
    }

    pub fn text(&self) -> String {
        match &self.what {
            What::Collection { count, generation } => {
                let time = (self.end - self.start.min(self.end)) as f64 / 1e6;
                format!("Garbage collection #{count} of generation {generation}, {time:.1} ms")
            }
            What::Exception { kind, message } => {
                let line = message.lines().next().unwrap_or_default();
                format!("{kind}: {line}")
            }
        }
    }
}

/// Into how many parts the time is cut.
pub const PARTS: usize = 600;

/// How much of each part of the time a thread was busy, from 0 to 1.
#[derive(Clone, Debug, PartialEq)]
pub struct Lane {
    pub thread: u64,
    pub parts: Vec<f32>,
    /// All of that.
    pub time: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Timeline {
    /// The busiest first.
    pub lanes: Vec<Lane>,
    pub marks: Vec<Mark>,
    /// When the last thing happened.
    pub end: u64,
}

impl Timeline {
    pub fn new(trace: &Trace, methods: &[Method], waiting: bool) -> Self {
        let ends = trace.samples.iter().map(|sample| sample.start + sample.time);
        let end = ends.chain(trace.marks.iter().map(|mark| mark.end.max(mark.start))).max().unwrap_or(0);
        let size = (end.div_ceil(PARTS as u64)).max(1);
        let shown: Vec<[bool; 2]> = trace
            .stacks
            .iter()
            .map(|stack| [false, true].map(|managed| counts(methods, stack, managed, waiting)))
            .collect();
        let mut lanes: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        for sample in trace.samples.iter().filter(|sample| shown[sample.stack][sample.managed as usize]) {
            let parts = lanes.entry(sample.thread).or_insert_with(|| vec![0; PARTS]);
            let (mut at, end) = (sample.start, sample.start + sample.time);
            while at < end {
                let part = (at / size) as usize;
                let next = ((part as u64 + 1) * size).min(end);
                parts[part.min(PARTS - 1)] += next - at;
                at = next;
            }
        }
        let mut lanes: Vec<Lane> = lanes
            .into_iter()
            .map(|(thread, parts)| Lane {
                thread,
                time: parts.iter().sum(),
                parts: parts.iter().map(|time| (*time as f32 / size as f32).min(1.)).collect(),
            })
            .collect();
        lanes.sort_by_key(|lane| std::cmp::Reverse(lane.time));
        Self { lanes, marks: trace.marks.clone(), end }
    }

    /// How many collections and exceptions there are in a stretch.
    pub fn count(&self, within: &Range<u64>) -> (usize, usize) {
        let inside = self.marks.iter().filter(|mark| mark.start < within.end && mark.end >= within.start);
        let (collections, exceptions): (Vec<&Mark>, Vec<&Mark>) = inside.partition(|mark| mark.collects());
        (collections.len(), exceptions.len())
    }

    /// What happened at a time, or at most `reach` away. A short one
    /// comes before a long one around it.
    pub fn near(&self, time: u64, reach: u64) -> Option<&Mark> {
        let away = |mark: &Mark| mark.start.saturating_sub(time).max(time.saturating_sub(mark.end));
        let near = self.marks.iter().filter(|mark| away(mark) <= reach);
        near.min_by_key(|mark| (mark.end - mark.start.min(mark.end), away(mark)))
    }
}

#[cfg(test)]
mod tests {
    use super::{Mark, PARTS, Timeline, What};
    use crate::profiler::{Method, Trace};

    #[test]
    fn threads_are_busy_in_parts_of_the_time() {
        let method = |space: &str, name: &str| Method { space: space.into(), name: name.into(), ..Default::default() };
        let methods = vec![method("Program", "Main"), method("System.Threading.Thread", "SleepInternal")];
        let times = vec![(1, vec![0], true, 300), (1, vec![0, 1], false, 300), (2, vec![0], true, 150)];
        let mut trace = Trace::of(methods, times);
        let exception = What::Exception { kind: "Shop.Empty".into(), message: "none\nleft".into() };
        trace.marks = vec![
            Mark { start: 100, end: 200, thread: 1, what: What::Collection { count: 1, generation: 2 } },
            Mark { start: 150, end: 150, thread: 1, what: exception },
        ];
        let time = Timeline::new(&trace, &trace.methods, false);
        assert_eq!((time.end, PARTS), (600, 600));
        let busy: Vec<_> = time.lanes.iter().map(|lane| (lane.thread, lane.time, lane.parts.iter().sum::<f32>())).collect();
        assert_eq!(busy, [(1, 300, 300.), (2, 150, 150.)]);
        assert_eq!(time.lanes[0].parts[299..301], [1., 0.]);
        assert_eq!(Timeline::new(&trace, &trace.methods, true).lanes[0].time, 600);

        assert_eq!((time.count(&(0..120)), time.count(&(140..160)), time.count(&(300..600))), ((1, 0), (1, 1), (0, 0)));
        assert_eq!(time.near(152, 5).unwrap().text(), "Shop.Empty: none");
        assert!(time.near(110, 5).unwrap().text().starts_with("Garbage collection #1 of generation 2"));
        assert_eq!(time.near(400, 5), None);
        assert_eq!(Timeline::new(&Trace::default(), &[], false).end, 0);
    }
}
