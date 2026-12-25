//! Debugs real programs. This needs .NET SDKs, and `RIDERCRAFT_DBGSHIM` has to
//! say where dbgshim is:
//!
//!     cargo test -p ridercraft-debugger --test live -- --ignored

use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{OnceLock, mpsc},
    time::Duration,
};

use serde_json::{Value, json};

const SOURCES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/app");

#[derive(Clone, Copy, Debug, PartialEq)]
enum Net {
    /// Async methods are state machines.
    Ten,
    Eleven,
    /// The runtime does async methods itself.
    RuntimeAsync,
}
use Net::*;

const ALL: [Net; 3] = [Ten, Eleven, RuntimeAsync];

/// Builds the program, once for each kind.
fn program(net: Net) -> PathBuf {
    static BUILT: [OnceLock<PathBuf>; 3] = [const { OnceLock::new() }; 3];
    BUILT[net as usize].get_or_init(|| build(Path::new(SOURCES), net, &format!("{net:?}"))).clone()
}

fn build(sources: &Path, net: Net, name: &str) -> PathBuf {
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let mut command = Command::new("dotnet");
    command.arg("build").arg(sources).args(["-v", "q", "--nologo", "-c", "Debug"]);
    command.arg(format!("-p:Net={}", if net == Ten { "net10.0" } else { "net11.0" }));
    command.arg(format!("-p:RuntimeAsync={}", if net == RuntimeAsync { "on" } else { "off" }));
    command.arg(format!("-p:BaseIntermediateOutputPath={}/", out.join("obj").display()));
    command.arg(format!("-p:OutputPath={}/", out.join("bin").display()));
    let output = command.output().expect("dotnet");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    out.join("bin/App.dll")
}

/// The number of the line with a name, counted from 1.
fn line(name: &str) -> u64 {
    for file in ["Program.cs", "Edited.cs"] {
        let text = std::fs::read_to_string(Path::new(SOURCES).join(file)).unwrap();
        if let Some(at) = text.lines().position(|line| line.ends_with(&format!("// @{name}"))) {
            return at as u64 + 1;
        }
    }
    panic!("no line {name}");
}

struct Session {
    child: Child,
    input: ChildStdin,
    messages: mpsc::Receiver<Value>,
    events: Vec<Value>,
    output: String,
    /// What the program told only the debugger.
    log: String,
    number: i64,
    thread: u64,
    frame: u64,
}

impl Session {
    fn new() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ridercraft-debugger"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let (sender, messages) = mpsc::channel();
        std::thread::spawn(move || {
            loop {
                let mut head = String::new();
                if out.read_line(&mut head).unwrap_or(0) == 0 {
                    return;
                }
                let length = head.trim().rsplit(' ').next().unwrap().parse().unwrap();
                out.read_line(&mut head).unwrap();
                let mut body = vec![0; length];
                out.read_exact(&mut body).unwrap();
                if sender.send(serde_json::from_slice(&body).unwrap()).is_err() {
                    return;
                }
            }
        });
        let input = child.stdin.take().unwrap();
        let mut session = Self {
            child,
            input,
            messages,
            events: Vec::new(),
            output: String::new(),
            log: String::new(),
            number: 0,
            thread: 0,
            frame: 0,
        };
        session.ask("initialize", json!({}));
        session
    }

    /// Starts the program with breakpoints on named lines.
    fn start(net: Net, args: &[&str], marks: &[&str]) -> Self {
        let marks = marks.iter().map(|name| json!({ "line": line(name) })).collect();
        Self::start_with(net, args, marks, &["user-unhandled"])
    }

    fn start_with(net: Net, args: &[&str], marks: Vec<Value>, filters: &[&str]) -> Self {
        let program = program(net);
        let mut session = Self::new();
        session.ask("launch", json!({ "program": program, "args": args }));
        session.set("Program.cs", marks);
        session.ask("setExceptionBreakpoints", json!({ "filters": filters }));
        session.ask("configurationDone", json!({}));
        session
    }

    fn set(&mut self, file: &str, marks: Vec<Value>) -> Value {
        let path = Path::new(SOURCES).join(file);
        self.ask("setBreakpoints", json!({ "source": { "path": path }, "breakpoints": marks }))
    }

    fn try_ask(&mut self, command: &str, arguments: Value) -> Result<Value, String> {
        self.number += 1;
        let body = json!({ "seq": self.number, "type": "request", "command": command, "arguments": arguments });
        let body = body.to_string();
        write!(self.input, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        loop {
            let message = self.message(command);
            if message["request_seq"] == self.number {
                return match message["success"] == true {
                    true => Ok(message["body"].clone()),
                    false => Err(message["message"].as_str().unwrap_or_default().to_string()),
                };
            }
            self.events.push(message);
        }
    }

    #[track_caller]
    fn ask(&mut self, command: &str, arguments: Value) -> Value {
        match self.try_ask(command, arguments) {
            Ok(body) => body,
            Err(error) => panic!("{command}: {error}"),
        }
    }

    fn message(&mut self, wait_for: &str) -> Value {
        let message = self.messages.recv_timeout(Duration::from_secs(20));
        let message = message.unwrap_or_else(|_| panic!("no {wait_for}; the program wrote {:?}", self.output));
        if message["event"] == "output" {
            let into = if message["body"]["category"] == "debug" { &mut self.log } else { &mut self.output };
            *into += message["body"]["output"].as_str().unwrap();
        }
        message
    }

    fn event(&mut self, names: &[&str]) -> Value {
        loop {
            let event = match self.events.is_empty() {
                true => self.message(names[0]),
                false => self.events.remove(0),
            };
            // What the debugger itself tells comes at any time, so nothing waits for it.
            if names.iter().any(|name| event["event"] == *name) && event["body"]["category"] != "debug" {
                return event;
            }
        }
    }

    /// Why and where the program stops next: `step middle`, or `exited 7`.
    fn stop(&mut self) -> String {
        let event = self.event(&["stopped", "exited"]);
        if event["event"] == "exited" {
            return format!("exited {}", event["body"]["exitCode"]);
        }
        self.thread = event["body"]["threadId"].as_u64().unwrap();
        let top = self.stack().remove(0);
        self.frame = top["id"].as_u64().unwrap();
        format!("{} {}", event["body"]["reason"].as_str().unwrap(), place(&top))
    }

    fn stack(&mut self) -> Vec<Value> {
        let body = self.ask("stackTrace", json!({ "threadId": self.thread }));
        body["stackFrames"].as_array().unwrap().clone()
    }

    fn go(&mut self, command: &str) -> String {
        self.ask(command, json!({ "threadId": self.thread }));
        self.stop()
    }

    fn eval(&mut self, code: &str) -> String {
        self.eval_in(code, "repl")
    }

    fn eval_in(&mut self, code: &str, context: &str) -> String {
        let ask = json!({ "expression": code, "frameId": self.frame, "context": context });
        match self.try_ask("evaluate", ask) {
            Ok(body) => body["result"].as_str().unwrap().to_string(),
            Err(error) => format!("! {error}"),
        }
    }

    fn vars(&mut self, reference: &Value) -> Vec<(String, String)> {
        let body = self.ask("variables", json!({ "variablesReference": reference }));
        let text = |value: &Value| value.as_str().unwrap().to_string();
        body["variables"].as_array().unwrap().iter().map(|v| (text(&v["name"]), text(&v["value"]))).collect()
    }

    fn locals(&mut self) -> Vec<(String, String)> {
        let scopes = self.ask("scopes", json!({ "frameId": self.frame }));
        self.vars(&scopes["scopes"][0]["variablesReference"])
    }

    fn children(&mut self, code: &str) -> Vec<(String, String)> {
        let body = self.ask("evaluate", json!({ "expression": code, "frameId": self.frame, "context": "watch" }));
        self.vars(&body["variablesReference"])
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The name of the line a frame is on, or its number.
fn place(frame: &Value) -> String {
    let number = frame["line"].as_u64().unwrap();
    let Some(path) = frame["source"]["path"].as_str() else {
        return "outside".into();
    };
    let text = std::fs::read_to_string(path).unwrap();
    let line = text.lines().nth(number as usize - 1).unwrap_or_default();
    line.rsplit_once("// @").map_or(number.to_string(), |(_, name)| name.to_string())
}

fn places(stack: &[Value]) -> Vec<String> {
    stack.iter().filter(|frame| frame["source"].is_object()).map(place).collect()
}

fn pairs(all: &[(&str, &str)]) -> Vec<(String, String)> {
    all.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect()
}

/// Runs a test for each kind of program at the same time.
fn each(nets: &[Net], test: impl Fn(Net) + Sync) {
    std::thread::scope(|scope| {
        for net in nets {
            let test = &test;
            std::thread::Builder::new().name(format!("{net:?}")).spawn_scoped(scope, move || test(*net)).unwrap();
        }
    });
}

macro_rules! check {
    ($net:expr, $session:expr, $($command:literal => $expected:expr),* $(,)?) => {
        $(assert_eq!($session.go($command), $expected, "{:?}, {}", $net, $command);)*
    };
}

#[test]
#[ignore]
fn a_program_in_a_terminal_reads_what_is_typed() {
    for net in [Ten, Eleven] {
        let mut s = Session::new();
        let terminal = json!({ "columns": 80, "rows": 24 });
        s.ask("launch", json!({ "program": program(net), "args": ["read"], "terminal": terminal }));
        s.set("Program.cs", vec![json!({ "line": line("read") })]);
        s.ask("configurationDone", json!({}));
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while !s.output.contains("name?") {
            assert!(std::time::Instant::now() < end, "{:?}", s.output);
            let message = s.message("question");
            s.events.push(message);
        }
        s.ask("resize", json!({ "columns": 100, "rows": 30 }));
        s.ask("type", json!({ "text": "Ada\r" }));
        assert_eq!(s.stop(), "breakpoint read");
        assert_eq!(s.eval("name"), "\"Ada\"");
        assert_eq!(s.go("continue"), "exited 7");
        // The terminal may skip a blank instead of writing it.
        let output = s.output.replace("\u{1b}[1C", " ");
        assert!(output.contains("Hello Ada €") && output.contains("done"), "{output:?}");
    }
}

#[test]
#[ignore]
fn values_are_shown_and_expressions_evaluated() {
    each(&ALL, |net| {
        let mut s = Session::start(net, &["values"], &["values", "primary", "print"]);
        assert_eq!(s.stop(), "breakpoint values");
        let expected = [
            ("people.Count", "2"),
            ("people[0].Name", "\"Ann\""),
            ("people.Where(p => p.Age > 40).Count()", "1"),
            ("people.Count()", "2"),
            ("people.Any(x => x.Age > 40)", "true"),
            ("people.Select(p => p.Name).First()", "\"Ann\""),
            ("people.OrderByDescending(p => p.Age).First().Name", "\"Bob\""),
            ("people.Sum(p => p.Age)", "73"),
            ("nums.Length", "3"),
            ("nums[1]", "4"),
            ("nums[^1]", "5"),
            ("grid[1, 0]", "3"),
            ("maybe.HasValue", "true"),
            ("maybe", "7"),
            ("maybe + 1", "8"),
            ("nothing", "null"),
            ("nothing ?? 3", "3"),
            ("f", "9.9"),
            ("price", "12.50"),
            ("price * 2", "25.00"),
            ("money", "Money 5 EUR"),
            ("money.Amount * 2", "10"),
            ("(people[0] with { Age = 1 }).Age", "1"),
            ("$\"{money.Amount} x\"", "\"5 x\""),
            ("nums is int[]", "true"),
            ("boxed is int n && n > 4", "true"),
            ("(int)boxed", "5"),
            ("color == Color.Green", "true"),
            ("color", "Green"),
            ("color.ToString()", "\"Green\""),
            ("map[\"one\"]", "1"),
            ("new Person(\"Z\", 1).Name", "\"Z\""),
            ("(object)f", "9.9"),
            ("typeof(int).Name", "\"Int32\""),
            ("pair", "(1, \"b\")"),
            ("pair.Item2", "\"b\""),
            ("money?.Unit", "\"EUR\""),
            ("1 > 0 ? 5 : 6", "5"),
            ("System.Math.Max(3, 4)", "4"),
            ("Math.Sqrt(16)", "4"),
            ("string.Join(\",\", nums)", "\"3,4,5\""),
            ("when.Year", "2024"),
            ("twice(5)", "15"),
            ("Double(4)", "8"),
            ("Shop.Shops", "1"),
            ("nameof(people)", "\"people\""),
            ("color switch { Color.Red => 1, _ => 2 }", "2"),
            ("f.ToString(\"F2\")", "\"9.90\""),
            ("nums[0].ToString(\"D3\")", "\"003\""),
            ("nums[0].Equals(3)", "true"),
            // Patterns
            ("people[0] is { Name: \"Ann\", Age: > 30 and < 40 }", "true"),
            ("people[0] is Person(var who, _) && who == \"Ann\"", "true"),
            ("people[0] is Person(\"Ann\", 31)", "true"),
            ("people[1] is Person(\"Ann\", _) || nums is [3, ..]", "true"),
            ("nums[0] is 3 && nums[1] is 4", "true"),
            ("people[0] is { Name.Length: 3 } p ? p.Age : 0", "31"),
            ("nums is [3, .., var last] ? last : 0", "5"),
            ("nums is [_, _]", "false"),
            ("pair is (1, \"b\" or \"c\")", "true"),
            ("boxed is not string", "true"),
            ("boxed is int and > 5", "false"),
            ("maybe is null", "false"),
            ("nothing is null", "true"),
            ("nums.Length switch { < 3 => \"few\", 3 when maybe > 5 => \"some\", _ => \"many\" }", "\"some\""),
            // Strings
            ("\"ab\"u8.Length", "2"),
            ("\"é\"u8[0]", "195"),
            ("$\"{f:F2}|{nums[0],3}|{color,-6}|{when:yyyy-MM-dd}\"", "\"9.90|  3|Green |2024-05-06\""),
            ("$\"\"\"a \"{nums[0]}\" b\"\"\"", "\"a \\\"3\\\" b\""),
            // Ranges
            ("nums[1..].Length", "2"),
            ("nums[..^1][0]", "3"),
            ("\"hello\"[1..^1]", "\"ell\""),
            ("\"hello\"[^1]", "'o'"),
            ("nums[1..2]", "int[1]"),
            // Nullable values and types
            ("boxed as string", "null"),
            ("boxed as int?", "5"),
            ("boxed as string ?? \"none\"", "\"none\""),
            ("people[0]?.Name?.Length", "3"),
            ("calls.Who?.Name", "null"),
            ("calls.Who?.Name ?? \"nobody\"", "\"nobody\""),
            ("default(int)", "0"),
            ("maybe == default", "false"),
            ("typeof(List<>).Name", "\"List`1\""),
            ("nameof(System.Collections.Generic.List<int>.Count)", "\"Count\""),
            ("sizeof(int)", "4"),
            ("sizeof(Metres)", "8"),
            ("(int)(Metres)4", "4"),
            ("((Metres)3).Value", "3"),
            ("unchecked((byte)300)", "44"),
            ("unchecked(int.MaxValue + 1)", "-2147483648"),
            // Calls
            ("Calls.Same<long>(5)", "5"),
            ("Calls.Same(\"x\")", "\"x\""),
            ("Calls.Kind<int>()", "\"Int32\""),
            ("Calls.Halve(9, out var half) ? 0 : half", "4"),
            ("int.TryParse(\"12\", out int got) ? got + 1 : 0", "13"),
            ("Calls.Tell(\"a\")", "\"aa!\""),
            ("Calls.Tell(\"a\", end: \"?\")", "\"aa?\""),
            ("Calls.Tell(times: 3, what: \"b\")", "\"bbb!\""),
            ("Calls.Total([1, ..nums])", "13"),
            ("\"ab\".Twice()", "\"abab\""),
            ("people[0].Label", "\"Ann31\""),
            // New values
            ("new Money { Amount = 3, Unit = \"x\" }.Amount", "3"),
            ("new List<int> { 1, 2, 3 }.Count", "3"),
            ("new Dictionary<string, int> { [\"a\"] = 1, [\"b\"] = 2 }[\"b\"]", "2"),
            ("new Dictionary<string, int> { { \"a\", 7 } }[\"a\"]", "7"),
            ("new Calls { Who = new(\"Z\", 9), Seen = { 1, 2 }, Named = { [\"q\"] = 4 } }.Named[\"q\"]", "4"),
            ("new Calls { Who = new(\"Z\", 9) }.Who.Age", "9"),
            ("new[] { 1, 2.5 }[0]", "1"),
            ("new int[2, 3].Length", "6"),
            ("new[,] { { 1, 2 }, { 3, 4 } }[1, 0]", "3"),
            ("new int[2][].Length", "2"),
            ("((List<int>)[1, 2, 3]).Count", "3"),
            ("[1, 2, ..nums]", "int[5]"),
            // Tuples
            ("named.Name", "\"d\""),
            ("(a: 1, b: 2).b", "2"),
            ("calls.Limits().High", "9"),
            ("orders[1].Who", "\"Bob\""),
            ("(1, 2, 3, 4, 5, 6, 7, 8, 9).Item9", "9"),
            ("(1, 2) == (1, 2)", "true"),
            ("new { nums.Length, Two = 2 }.Length", "3"),
            // Queries
            ("people.Select((p, at) => p.Name + at).Last()", "\"Bob1\""),
            ("people.Where(p => { var old = p.Age > 40; return old; }).Single().Name", "\"Bob\""),
            ("nums.Select(twice).Sum()", "36"),
            ("nums.Select(Double).Max()", "10"),
            ("orders.GroupBy(o => o.Who).Select(g => (g.Key, Sum: g.Sum(o => o.Sum))).First().Sum", "11"),
            ("orders.OrderBy(o => o.Who).ThenByDescending(o => o.Sum).First().Sum", "6"),
            ("people.ToDictionary(p => p.Name, p => p.Age)[\"Bob\"]", "42"),
            ("nums.Aggregate((a, b) => a * b)", "60"),
            ("nums.Aggregate(\"\", (a, b) => a + b)", "\"345\""),
            ("nums.Zip(people, (n, p) => p.Name + n).Last()", "\"Bob4\""),
            ("nums.Average()", "4"),
            ("(from p in people where p.Age > 1 orderby p.Age descending select p.Name).First()", "\"Bob\""),
            ("(from o in orders group o by o.Who into g select g.Key + g.Count()).First()", "\"Ann2\""),
            ("(from n in nums from p in people let x = n * p.Age select x).Count()", "6"),
            (
                "(from p in people join o in orders on p.Name equals o.Who select o.Sum).Sum()",
                "18",
            ),
        ];
        let wrong: Vec<_> = expected
            .iter()
            .map(|(code, value)| (*code, s.eval(code), *value))
            .filter(|(_, got, value)| got != value)
            .collect();
        assert!(wrong.is_empty(), "{net:?}: {wrong:#?}");
        assert!(s.eval("people[5]").contains("ArgumentOutOfRangeException"));
        assert!(s.eval("missing").starts_with("! "));
        let fails = [
            ("checked(int.MaxValue + 1)", "OverflowException"),
            ("checked((byte)300)", "OverflowException"),
            ("calls.Who ?? throw new Exception(\"no one\")", "no one"),
            ("people.Nothing()", "has no Nothing"),
            ("people.FindLastIndex(p => true)", "a lambda cannot be passed to the program"),
            ("Calls.Tell(whom: \"a\")", "parameter"),
            ("new(1)", "what type"),
        ];
        for (code, why) in fails {
            let said = s.eval(code);
            assert!(said.starts_with("! ") && said.contains(why), "{net:?}: {code}: {said}");
        }

        let raw = ("Raw View", "");
        assert_eq!(s.children("people"), pairs(&[("[0]", "{Person}"), ("[1]", "{Person}"), raw]));
        assert_eq!(s.children("map"), pairs(&[("[\"one\"]", "1"), ("[\"two\"]", "2"), raw]));
        assert_eq!(s.children("nums"), pairs(&[("[0]", "3"), ("[1]", "4"), ("[2]", "5")]));
        assert_eq!(s.children("money"), pairs(&[("Amount", "5"), ("Unit", "\"EUR\"")]));
        assert_eq!(s.children("people[0]"), pairs(&[("Name", "\"Ann\""), ("Age", "31")]));

        // A watch must not change the program, but whoever asks may.
        assert!(s.eval_in("money.Amount = 9", "watch").starts_with("! "));
        assert_eq!(s.eval("money.Amount"), "5");
        assert_eq!(s.eval("money.Amount = 9"), "9");
        assert!(s.eval_in("Calls.Raise(ref nums[0])", "watch").starts_with("! "));
        let changes = [
            ("Calls.Raise(ref nums[1])", "nums[1]", "14"),
            ("Calls.Raise(ref nums[1], by: -10)", "nums[1]", "4"),
            ("maybe = null", "maybe", "null"),
            ("maybe ??= 3", "maybe", "3"),
            ("(nums[1], nums[2]) = (nums[2], nums[1])", "nums[1]", "5"),
            ("nums[2]++", "nums[2]", "5"),
            ("nums[1] -= 1", "nums[1]", "4"),
            ("calls.Who = new(\"Q\", 2)", "calls.Who.Name", "\"Q\""),
            ("map[\"three\"] = 3", "map[\"three\"]", "3"),
        ];
        for (code, then, value) in changes {
            let said = s.eval(code);
            assert_eq!(s.eval(then), value, "{net:?}: {code}: {said}");
        }
        let scopes = s.ask("scopes", json!({ "frameId": s.frame }));
        let locals = scopes["scopes"][0]["variablesReference"].clone();
        for (name, value) in [("maybe", "8"), ("color", "Color.Red"), ("price", "1.5m")] {
            s.ask("setVariable", json!({ "variablesReference": locals, "name": name, "value": value }));
        }
        let nums = s.ask("evaluate", json!({ "expression": "nums", "frameId": s.frame }))["variablesReference"].clone();
        s.ask("setVariable", json!({ "variablesReference": nums, "name": "[0]", "value": "nums[2] + 1" }));
        assert!(
            s.try_ask("setVariable", json!({ "variablesReference": nums, "name": "[0]", "value": "\"x\"" })).is_err()
        );

        check!(net, s, "continue" => "breakpoint primary");
        assert_eq!(s.eval("title"), "\"abc\"");
        assert_eq!(s.eval("title.Length + n"), "6");
        assert_eq!(s.eval("this.Sold"), "3");
        assert_eq!(s.eval("Sold = 4"), "4");
        assert_eq!(s.eval("Sold"), "4");
        check!(net, s, "continue" => "breakpoint print", "continue" => "exited 7");
        assert!(s.output.contains("6 9 8 Red Ann 1.5 4"), "{}", s.output);
    });
}

#[test]
#[ignore]
fn steps_go_over_into_and_out() {
    each(&[Ten, Eleven], |net| {
        let mut s = Session::start(net, &["steps"], &["steps"]);
        assert_eq!(s.stop(), "breakpoint steps");
        let inside = format!("step {}", line("double") - 1);
        check!(net, s, "next" => "step over", "next" => "step into", "stepIn" => *inside);
        check!(net, s, "next" => "step double", "stepOut" => "step into");
        check!(net, s, "stepIn" => *inside, "stepOut" => "step into", "next" => "step through");
        // `Through` asks to be left out, but not what it calls.
        check!(net, s, "stepIn" => *inside, "stepOut" => "step through", "next" => "step foreach");
    });
}

#[test]
#[ignore]
fn breakpoints_count_check_and_write() {
    let mark = |more: Value| {
        let mut mark = json!({ "line": line("loop") });
        mark.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        vec![mark]
    };
    each(&[Ten], |net| {
        let stops = |more: Value| {
            let mut s = Session::start_with(net, &["loop"], mark(more), &[]);
            let mut found = Vec::new();
            while s.stop() == "breakpoint loop" {
                found.push(s.eval("i"));
                s.ask("continue", json!({ "threadId": s.thread }));
            }
            (found.join(" "), s.output.clone())
        };
        assert_eq!(stops(json!({ "condition": "i % 2 == 1" })).0, "1 3 5");
        assert_eq!(stops(json!({ "hitCondition": "3" })).0, "2");
        assert_eq!(stops(json!({ "hitCondition": ">= 5" })).0, "4 5");
        assert_eq!(stops(json!({ "hitCondition": "% 2" })).0, "1 3 5");
        assert_eq!(stops(json!({ "condition": "i > 1", "hitCondition": "2" })).0, "3");
        let (none, output) = stops(json!({ "logMessage": "i is {i} {{x}}" }));
        assert_eq!(none, "");
        assert!(output.contains("i is 0 {x}\n") && output.contains("i is 5 {x}\n"), "{output}");
    });
}

#[test]
#[ignore]
fn messages_for_the_debugger_arrive() {
    each(&ALL, |net| {
        let mut s = Session::start(net, &["log"], &["log"]);
        assert_eq!(s.stop(), "breakpoint log");
        let (own, told): (Vec<_>, Vec<_>) = s.log.lines().partition(|line| {
            ["Loaded module '", "Symbols for module '", "Started thread ", "Ended thread "]
                .iter()
                .any(|start| line.starts_with(start))
        });
        assert_eq!(told, ["counted", "half Sales: a line", "Stock: é is low"]);
        assert!(own.iter().any(|line| line.starts_with("Started thread ")), "{own:?}");
        let about = |start: &str, end: &str| own.iter().any(|line| line.starts_with(start) && line.contains(end));
        assert!(about("Loaded module '", "System.Private.CoreLib.dll' in application domain "), "{own:?}");
        assert!(about("Symbols for module '", "System.Private.CoreLib.dll' were not found"), "{own:?}");
        assert!(about("Symbols for module '", ".pdb'"), "{own:?}");
        assert_eq!(s.eval("Told(5)"), "5");
        s.ask("continue", json!({ "threadId": s.thread }));
        assert_eq!(s.stop(), "exited 7");
        let told: Vec<_> = s.log.lines().filter(|line| line.starts_with("told ")).collect();
        assert_eq!(told, ["told 5", "told 1"], "{}", s.log);
        assert!(s.output.contains("printed") && !s.output.contains("told"), "{}", s.output);
    });
}

#[test]
#[ignore]
fn breakpoints_go_away_and_wait_for_others() {
    each(&[Ten], |net| {
        let at = |name: &str, more: Value| {
            let mut mark = json!({ "line": line(name) });
            mark.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            mark
        };
        let stops = |marks: Vec<Value>| {
            let mut s = Session::start_with(net, &["loop"], marks, &[]);
            let mut found = Vec::new();
            loop {
                match s.stop().as_str() {
                    "breakpoint loop" => found.push(format!("i{}", s.eval("i"))),
                    "breakpoint double" => found.push(format!("x{}", s.eval("x"))),
                    _ => break,
                }
                s.ask("continue", json!({ "threadId": s.thread }));
            }
            found.join(" ")
        };
        assert_eq!(stops(vec![at("loop", json!({ "once": true, "condition": "i > 1" }))]), "i2");
        let after = |again: bool| {
            let path = Path::new(SOURCES).join("Program.cs");
            json!({ "after": { "path": path, "line": line("loop"), "again": again } })
        };
        // The other one stops too, only writes, or is gone after its first hit.
        let third = json!({ "condition": "i == 3" });
        assert_eq!(stops(vec![at("loop", third), at("double", after(false))]), "i3 x3 x4 x5");
        let writes = json!({ "condition": "i % 2 == 1", "logMessage": "odd" });
        assert_eq!(stops(vec![at("loop", writes), at("double", after(true))]), "x1 x3 x5");
        let once = json!({ "once": true });
        assert_eq!(stops(vec![at("loop", once), at("double", after(true))]), "i0 x0");
        assert_eq!(stops(vec![at("double", after(false))]), "");
        // It is told, so that it can be taken off the editor.
        let mut s = Session::start_with(net, &["loop"], vec![at("loop", json!({ "once": true }))], &[]);
        assert_eq!(s.event(&["breakpoint"])["body"]["reason"], "changed");
        assert_eq!(s.event(&["breakpoint"])["body"]["reason"], "removed");
    });
}

#[test]
#[ignore]
fn tasks_and_memory_are_shown() {
    each(&ALL, |net| {
        let mut s = Session::start(net, &["tasks"], &["tasks"]);
        assert_eq!(s.stop(), "breakpoint tasks");
        let tasks = s.ask("tasks", json!({}))["tasks"].as_array().unwrap().clone();
        let find = |status: &str| {
            let task = tasks.iter().find(|task| task["status"] == status && task["source"].is_object());
            task.unwrap_or_else(|| panic!("{net:?}: no {status} in {tasks:#?}"))
        };
        assert_eq!(place(find("Blocked")), "blocks", "{net:?}");
        assert!(find("Blocked")["threadId"].is_u64());
        assert_eq!(place(find("Awaiting")), "waits", "{net:?}");
        assert_eq!(find("Awaiting")["name"], "Program.Waits()", "{net:?}");
        assert_eq!(place(find("Created")), "created", "{net:?}");
        // What is awaited leads to who awaits it.
        let of = |task: &Value| task["address"].clone();
        let source = tasks.iter().find(|task| task["next"].as_array().unwrap().contains(&of(find("Awaiting"))));
        let source = source.unwrap_or_else(|| panic!("{net:?}: {tasks:#?}"));
        assert_eq!((&source["status"], &source["name"]), (&json!("Promised"), &json!("TaskCompletionSource.Task")));
        let names = |task: &Value| {
            let frames = task["frames"].as_array().unwrap().iter();
            frames.map(|frame| frame["name"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        };
        assert_eq!(names(find("Awaiting")), ["Program.Waits()"], "{net:?}");
        assert_eq!(names(find("Blocked")).last().unwrap(), "Program.Tasks.AnonymousMethod()", "{net:?}");
        let child = tasks.iter().find(|task| task["parent"].is_string()).unwrap();
        assert!(names(child).contains(&"Program.Rests()".to_string()), "{net:?}: {child:#?}");
        let parent = tasks.iter().find(|task| task["address"] == child["parent"]).unwrap();
        assert_eq!(parent["status"], "Waiting for children", "{net:?}");
        assert_eq!(child["next"], json!([parent["address"]]), "{net:?}");
        // The numbers are those the program would give them.
        for (name, status) in [("blocked", "Blocked"), ("created", "Created")] {
            let id = s.eval(&format!("{name}.Id"));
            let again = s.ask("tasks", json!({}))["tasks"].as_array().unwrap().clone();
            assert!(again.iter().any(|task| task["status"] == status && task["id"].to_string() == id), "{again:#?}");
        }

        let ask = json!({ "expression": "nums", "frameId": s.frame, "context": "watch" });
        let place = s.ask("evaluate", ask)["memoryReference"].clone();
        let ask = json!({ "memoryReference": place, "offset": 8, "count": 20 });
        let read = s.ask("readMemory", ask)["data"].as_str().unwrap().to_string();
        // How many there are, and then the numbers.
        let numbers = debugger::decode(&read).unwrap();
        let numbers: Vec<u32> = numbers.chunks(4).map(|four| u32::from_le_bytes(four.try_into().unwrap())).collect();
        assert_eq!(numbers, [3, 0, 1, 2, 258], "{net:?}");
        let ask = json!({ "memoryReference": place, "offset": 24, "data": debugger::encode(&[7, 0, 0, 0]) });
        assert_eq!(s.ask("writeMemory", ask)["bytesWritten"], 4);
        assert_eq!(s.eval("nums[2]"), "7", "{net:?}");
        let nothing = s.ask("readMemory", json!({ "memoryReference": "0x10", "count": 32 }));
        assert_eq!((nothing["data"].as_str(), nothing["unreadableBytes"].as_u64()), (Some(""), Some(32)));
        check!(net, s, "continue" => "exited 7");
    });
}

#[test]
#[ignore]
fn modules_are_described_and_get_their_symbols() {
    each(&ALL, |net| {
        // The symbols are where the assembly does not say.
        let from = program(net).parent().unwrap().to_path_buf();
        let home = from.with_file_name("moved");
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        for file in ["App.runtimeconfig.json", "App.deps.json"] {
            std::fs::copy(from.join(file), home.join(file)).unwrap();
        }
        let mut assembly = std::fs::read(from.join("App.dll")).unwrap();
        let at = assembly.windows(8).position(|bytes| bytes == b"App.pdb\0").unwrap();
        assembly[at] = b'Z';
        std::fs::write(home.join("App.dll"), assembly).unwrap();
        let mut s = Session::new();
        s.ask("launch", json!({ "program": home.join("App.dll"), "args": ["wait"] }));
        s.set("Program.cs", vec![json!({ "line": line("wait") })]);
        s.ask("configurationDone", json!({}));
        s.event(&["output"]);
        s.ask("pause", json!({ "threadId": 0 }));
        s.thread = s.event(&["stopped"])["body"]["threadId"].as_u64().unwrap();
        let modules = s.ask("modules", json!({}))["modules"].as_array().unwrap().clone();
        let find = |name: &str| modules.iter().find(|module| module["assembly"] == name).unwrap().clone();
        let core = find("System.Private.CoreLib");
        let major = if net == Ten { "10.0.0.0" } else { "11.0.0.0" };
        assert_eq!((&core["version"], &core["loadOrder"]), (&json!(major), &json!(1)), "{net:?}");
        assert_eq!(core["appDomain"], "clrhost", "{net:?}");
        let server = &core["symbolServer"];
        assert_eq!(server["name"], "System.Private.CoreLib.pdb");
        assert!(server["key"].as_str().unwrap().ends_with("ffffffff") && server["key"].as_str().unwrap().len() == 40);
        assert!(server["checksum"].as_str().unwrap().starts_with("SHA256:"));
        assert!(core["symbolFilePath"].is_null());
        let app = find("App");
        assert_eq!((&app["version"], &app["isUserCode"]), (&json!("1.0.0.0"), &json!(false)));
        assert!(app["symbolFilePath"].is_null());
        assert_eq!(app["symbolServer"]["name"], "Zpp.pdb");
        let pdb = from.join("App.pdb");
        let mut load = |module: &Value, path: Option<&Path>| {
            s.try_ask("loadSymbols", json!({ "moduleId": module["id"], "path": path }))
        };
        // Those of another module do not fit.
        let error = load(&core, Some(&pdb)).unwrap_err();
        assert!(error.contains("another build"), "{error}");
        let error = load(&app, None).unwrap_err();
        assert!(error.contains("No symbols of App"), "{error}");
        let again = load(&app, Some(&pdb)).unwrap();
        assert_eq!((&again["symbolFilePath"], &again["isUserCode"]), (&json!(pdb), &json!(true)));
        // The breakpoint has a place now.
        assert_eq!(s.go("continue"), "breakpoint wait", "{net:?}");
    });
}

#[test]
#[ignore]
fn objects_are_counted_by_class() {
    each(&ALL, |net| {
        let mut s = Session::start(net, &["values"], &["values"]);
        s.stop();
        let people = |s: &mut Session| {
            let classes = s.ask("heapClasses", json!({}))["classes"].as_array().unwrap().clone();
            assert!(classes.iter().any(|class| class["name"] == "System.String"), "{net:?}: {classes:#?}");
            assert!(classes.iter().any(|class| class["name"] == "System.String[]"), "{net:?}: {classes:#?}");
            classes.into_iter().find(|class| class["name"] == "Person").unwrap()
        };
        let before = people(&mut s);
        s.eval("new Person(\"Cy\", 5)");
        let class = people(&mut s);
        assert_eq!(before["id"], class["id"]);
        let count = class["count"].as_u64().unwrap();
        assert_eq!(count, before["count"].as_u64().unwrap() + 1, "{net:?}");
        assert_eq!(class["bytes"].as_u64().unwrap() % count, 0);

        let ask = json!({ "class": class["id"], "start": 0, "count": 100 });
        let all = s.ask("heapObjects", ask)["variables"].as_array().unwrap().clone();
        assert_eq!(all.len() as u64, count);
        assert!(all[0]["name"].as_str().unwrap().starts_with("@0x"));
        let ask = json!({ "class": class["id"], "start": 1, "count": 1 });
        let second = s.ask("heapObjects", ask)["variables"].as_array().unwrap().clone();
        assert_eq!((second.len(), &second[0]["value"]), (1, &all[1]["value"]));
        // Any of them can be shown.
        let classes = s.ask("heapClasses", json!({}))["classes"].as_array().unwrap().clone();
        for class in classes {
            let ask = json!({ "class": class["id"], "start": 0, "count": 100 });
            let shown = s.ask("heapObjects", ask)["variables"].as_array().unwrap().clone();
            assert!(!shown.is_empty(), "{net:?}: {class}");
        }
        // They can be looked into.
        let mut names = Vec::new();
        for person in &all {
            let ask = json!({ "variablesReference": person["variablesReference"] });
            let parts = s.ask("variables", ask)["variables"].as_array().unwrap().clone();
            names.extend(parts.iter().filter(|part| part["name"] == "Name").map(|part| part["value"].to_string()));
        }
        for name in ["Ann", "Bob", "Cy"] {
            assert!(names.iter().any(|known| known.contains(name)), "{net:?}: {names:?}");
        }
    });
}

#[test]
#[ignore]
fn a_program_that_waits_for_a_debugger_is_ended() {
    let start = |mode: &str| {
        let mut child = Command::new("dotnet").arg(program(Ten)).arg(mode).stdout(Stdio::piped()).spawn().unwrap();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut String::new()).unwrap();
        child
    };
    let mut child = start("greets");
    let mut s = Session::new();
    s.ask("attach", json!({ "processId": child.id(), "greets": true }));
    s.set("Program.cs", vec![json!({ "line": line("greeted") })]);
    s.ask("configurationDone", json!({}));
    // Its own stop is not shown.
    assert_eq!(s.stop(), "breakpoint greeted");
    let threads = s.ask("threads", json!({}))["threads"].as_array().unwrap().clone();
    let main: Vec<u64> =
        threads.iter().filter(|t| t["name"] == "Main Thread").filter_map(|t| t["id"].as_u64()).collect();
    assert_eq!(json!(main), json!([s.thread]), "{threads:?}");
    s.ask("disconnect", json!({ "terminateDebuggee": true }));
    assert!(child.wait().unwrap().code().is_some());

    let mut other =
        Command::new("cmd").args(["/c", "pause"]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    let mut s = Session::new();
    let error = s.try_ask("attach", json!({ "processId": other.id() })).unwrap_err();
    let _ = other.kill();
    let _ = other.wait();
    assert!(error.contains("does not run .NET"), "{error}");
}

#[test]
#[ignore]
fn steps_go_through_await() {
    each(&ALL, |net| {
        let mut s = Session::start(net, &["async"], &["middle"]);
        assert_eq!(s.stop(), "breakpoint middle");
        check!(net, s, "next" => "step await", "next" => "step after");
        assert_eq!(s.eval("m"), "12");
        check!(net, s, "next" => "step return", "next" => "step end");
        // The method that waited is next.
        check!(net, s, "next" => "step outer", "next" => "step outerafter");
        assert_eq!(s.eval("b"), "14");
        check!(net, s, "continue" => "exited 7");
    });
}

#[test]
#[ignore]
fn steps_go_into_and_out_of_async_methods() {
    each(&ALL, |net| {
        let mut s = Session::start(net, &["async"], &["await"]);
        assert_eq!(s.stop(), "breakpoint await");
        let into = s.go("stepIn");
        assert_eq!(into, format!("step {}", line("delay") - 1), "{net:?}");
        check!(net, s, "next" => "step delay", "next" => "step inner");
        check!(net, s, "stepOut" => "step await", "next" => "step after");
        check!(net, s, "stepOut" => "step outer", "stepOut" => "step main");
    });
}

#[test]
#[ignore]
fn a_step_stays_with_its_own_run() {
    each(&ALL, |net| {
        let mut s = Session::start(net, &["twice"], &["twice"]);
        assert_eq!(s.stop(), "breakpoint twice");
        let v = s.eval("v");
        s.set("Program.cs", vec![]);
        check!(net, s, "next" => "step twiceafter");
        assert_eq!(s.eval("v"), v, "{net:?}");

        let mut s = Session::start(net, &["quick"], &["quick"]);
        assert_eq!(s.stop(), "breakpoint quick");
        check!(net, s, "next" => "step quickafter");
        assert_eq!(s.eval("q"), "4");
    });
}

#[test]
#[ignore]
fn the_stack_shows_who_waits() {
    each(&ALL, |net| {
        let mut s = Session::start(net, &["async"], &["inner"]);
        assert_eq!(s.stop(), "breakpoint inner");
        let stack = s.stack();
        assert_eq!(places(&stack), ["inner", "await", "outer", "main"], "{net:?}");
        s.frame = stack.iter().find(|frame| place(frame) == "await").unwrap()["id"].as_u64().unwrap();
        assert_eq!(s.eval("m"), "10", "{net:?}");
        assert!(s.locals().contains(&("v".into(), "1".into())), "{net:?}");
    });
}

#[test]
#[ignore]
fn exceptions_stop_the_program() {
    each(&[Ten, Eleven], |net| {
        let start = |how: &str, filters: &[&str]| Session::start_with(net, &["throw", how], vec![], filters);
        let mut s = start("caught", &["user-unhandled"]);
        assert_eq!(s.stop(), "exited 7");
        let mut s = start("caught", &["all"]);
        assert_eq!(s.stop(), "exception caught");
        let info = s.ask("exceptionInfo", json!({ "threadId": s.thread }));
        assert_eq!(info["exceptionId"], "System.InvalidOperationException");
        assert_eq!(info["description"], "boom");
        assert_eq!(info["details"]["innerException"][0]["message"], "inner");
        assert_eq!(s.eval("$exception.Message"), "\"boom\"");
        check!(net, s, "continue" => "exited 7");
        let mut s = start("framework", &["user-unhandled"]);
        assert_eq!(s.stop(), "exited 7");
        let mut s = start("user", &["user-unhandled"]);
        assert_eq!(s.stop(), "exception user");
        check!(net, s, "continue" => "exited 7");
        let mut s = start("never", &[]);
        assert_eq!(s.stop(), "exception never");
        assert!(s.go("continue").starts_with("exited"));
        let mut s = Session::start_with(net, &["asyncthrow"], vec![], &["all"]);
        assert_eq!(s.stop(), "exception fails");
    });
}

#[test]
#[ignore]
fn a_running_program_is_taken_over_and_let_go() {
    each(&ALL, |net| {
        let mut child = Command::new("dotnet").arg(program(net)).arg("wait").stdout(Stdio::piped()).spawn().unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        out.read_line(&mut String::new()).unwrap();
        let mut s = Session::new();
        s.ask("attach", json!({ "processId": child.id() }));
        s.set("Program.cs", vec![json!({ "line": line("wait") })]);
        s.ask("configurationDone", json!({}));
        assert_eq!(s.stop(), "breakpoint wait");
        s.set("Program.cs", vec![]);
        s.ask("continue", json!({ "threadId": s.thread }));
        s.ask("pause", json!({ "threadId": 0 }));
        assert!(s.stop().starts_with("pause "));
        let threads = s.ask("threads", json!({}));
        // The main thread has a name of its own here, so none is called that.
        let named = |name: &str| threads["threads"].as_array().unwrap().iter().filter(|t| t["name"] == name).count();
        assert_eq!((named("waiter"), named("Main Thread")), (1, 0), "{threads}");
        s.ask("disconnect", json!({ "terminateDebuggee": false }));
        std::thread::sleep(Duration::from_millis(500));
        let alone = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert!(alone, "{net:?}");
    });
}

#[test]
#[ignore]
fn the_program_jumps_to_another_line() {
    each(&ALL, |net| {
        let mut s = Session::start(net, &["steps"], &["through"]);
        assert_eq!(s.stop(), "breakpoint through");
        let path = Path::new(SOURCES).join("Program.cs");
        let ask = json!({ "source": { "path": path }, "line": line("over") });
        let target = s.ask("gotoTargets", ask)["targets"][0]["id"].clone();
        s.ask("goto", json!({ "threadId": s.thread, "targetId": target }));
        assert_eq!(s.stop(), "goto over");
        assert_eq!(s.eval("a"), "8");
        check!(net, s, "next" => "step into");
        assert_eq!(s.eval("a"), "16");
    });
}

/// A copy of the program that a test may change while it runs.
struct Copy {
    net: Net,
    sources: PathBuf,
    count: usize,
}

impl Copy {
    fn new(net: Net, name: &str) -> (Self, PathBuf) {
        let name = format!("{name}{net:?}");
        let sources = Path::new(env!("CARGO_TARGET_TMPDIR")).join(&name).join("src");
        std::fs::create_dir_all(&sources).unwrap();
        for file in ["App.csproj", "Program.cs", "Edited.cs"] {
            std::fs::copy(Path::new(SOURCES).join(file), sources.join(file)).unwrap();
        }
        let program = build(&sources, net, &name);
        (Self { net, sources, count: 0 }, program)
    }

    fn file(&self) -> PathBuf {
        self.sources.join("Edited.cs")
    }

    /// Changes the text and compiles it. Every edit is one that a person
    /// makes in an editor.
    fn change(&mut self, edits: &[(&str, &str)]) -> PathBuf {
        let mut text = std::fs::read_to_string(self.file()).unwrap();
        for (before, after) in edits {
            assert_eq!(text.matches(before).count(), 1, "{before}");
            text = text.replace(before, after);
        }
        std::fs::write(self.file(), text).unwrap();
        self.count += 1;
        let out = self.sources.with_file_name("new").join(self.count.to_string());
        let mut command = Command::new("dotnet");
        command.arg("msbuild").arg(&self.sources).args(["-t:Compile", "-v:q", "--nologo", "-p:Configuration=Debug"]);
        command.arg(format!("-p:Net={}", if self.net == Ten { "net10.0" } else { "net11.0" }));
        command.arg(format!("-p:RuntimeAsync={}", if self.net == RuntimeAsync { "on" } else { "off" }));
        command.arg(format!("-p:BaseIntermediateOutputPath={}/", self.sources.with_file_name("obj").display()));
        command.arg(format!("-p:IntermediateOutputPath={}/", out.display()));
        let output = command.output().expect("dotnet");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
        out.join("App.dll")
    }

    fn line(&self, name: &str) -> u64 {
        let text = std::fs::read_to_string(self.file()).unwrap();
        text.lines().position(|line| line.ends_with(&format!("// @{name}"))).unwrap() as u64 + 1
    }
}

impl Session {
    fn start_copy(copy: &Copy, program: PathBuf, scenario: &str, marks: &[&str]) -> Self {
        let mut session = Self::new();
        session.ask("launch", json!({ "program": program, "args": [scenario] }));
        session.mark(copy, marks);
        session.ask("setExceptionBreakpoints", json!({ "filters": ["user-unhandled"] }));
        session.ask("configurationDone", json!({}));
        session
    }

    fn reload(&mut self, copy: &mut Copy, edits: &[(&str, &str)]) -> Result<(u64, u64), String> {
        let assembly = copy.change(edits);
        let body = self.try_ask("hotReload", json!({ "assemblies": [assembly] }))?;
        self.frame = self.stack()[0]["id"].as_u64().unwrap();
        Ok((body["changed"].as_u64().unwrap(), body["added"].as_u64().unwrap()))
    }

    fn mark(&mut self, copy: &Copy, names: &[&str]) {
        let marks: Vec<Value> = names.iter().map(|name| json!({ "line": copy.line(name) })).collect();
        self.ask("setBreakpoints", json!({ "source": { "path": copy.file() }, "breakpoints": marks }));
    }
}

#[test]
#[ignore]
fn code_changes_while_the_program_runs() {
    each(&ALL, |net| {
        let (mut copy, program) = Copy::new(net, "Edit");
        let mut s = Session::start_copy(&copy, program, "edit", &["got"]);
        assert_eq!(s.stop(), "breakpoint got");
        assert_eq!(s.eval("got"), "10");

        // A method that does not run now gets another variable.
        let edit = [("        int sum = a + b;\n", "        int more = 100;\n        int sum = a + b + more;\n")];
        assert_eq!(s.reload(&mut copy, &edit), Ok((1, 0)), "{net:?}");
        s.mark(&copy, &["got"]);
        assert_eq!(s.eval("got"), "10");
        assert_eq!(s.eval("Add(1, 2)"), "103");
        check!(net, s, "continue" => "breakpoint got");
        assert_eq!(s.eval("got"), "111");

        // The method that runs.
        let edit = [(
            "            int slow =",
            "            string text = $\"text {got}\";\n            Console.WriteLine(text); // @text\n            int slow =",
        )];
        assert_eq!(s.reload(&mut copy, &edit), Ok((1, 0)), "{net:?}");
        s.mark(&copy, &["got", "text"]);
        assert_eq!(place(&s.stack()[0]), "got");
        check!(net, s, "continue" => "breakpoint text");
        assert_eq!(s.eval("text"), "\"text 111\"");
        assert_eq!(s.eval("i"), "1");
        assert_eq!(s.eval("got"), "111");

        // Everything that can be new.
        let edit = [
            (
                "        return \"\";",
                "        int by = 2;\n        var all = new List<int> { 1, 2, 3, 4, 5 };\n        return Format(new Pair(n, new Holder { Size = 4 }.Show(all)), all.Select(x => x * by).Sum()); // @more",
            ),
            (
                "    static async Task<int> Slow",
                "    static int calls;\n\n    static string Format(Pair pair, int sum)\n    {\n        calls++;\n        return $\"{pair} {sum} {calls}\"; // @format\n    }\n\n    static async Task<int> Slow",
            ),
            ("public class Holder", "public record Pair(int First, string Second);\n\npublic class Holder"),
            ("n => n < Size)", "n => n < Size && n > Low)"),
            ("    public int Size = 3;", "    public int Size = 3;\n\n    public int Low { get; set; } = 1;"),
        ];
        let (changed, added) = s.reload(&mut copy, &edit).unwrap_or_else(|error| panic!("{net:?}: {error}"));
        assert!(changed >= 2 && added > 10, "{net:?}: {changed} {added}");
        s.mark(&copy, &["format"]);
        check!(net, s, "continue" => "breakpoint format");
        assert_eq!(s.eval("pair"), "{Pair}");
        assert_eq!(s.eval("sum"), "30");
        assert_eq!(s.eval("calls"), "1");
        check!(net, s, "stepOut" => "step more", "next" => "step 15");
        assert_eq!(s.eval("by"), "2");

        // What came with an edit is changed by the next.
        let edit = [
            ("x => x * by", "x => x * by + n"),
            ("{sum} {calls}\"", "{sum} {calls} {pair.Second.Length}\""),
            ("        await Task.Delay(1);", "        await Task.Delay(1);\n        twice++;"),
        ];
        assert_eq!(s.reload(&mut copy, &edit).map(|(changed, _)| changed >= 2), Ok(true), "{net:?}");
        s.mark(&copy, &["slow", "end"]);
        s.go("continue");
        s.go("continue");
        assert_eq!(s.go("continue"), "breakpoint slow", "{net:?}");
        assert_eq!(s.eval("twice"), "7", "{net:?}");
        check!(net, s, "continue" => "breakpoint end");
        assert_eq!(s.eval("slow"), "7", "{net:?}");
        assert!(s.output.contains("Second = 2,3 } 45 2 3"), "{net:?}: {}", s.output);

        // Nothing but other line numbers.
        let edit = [("public static class Edited", "// A comment.\n\npublic static class Edited")];
        assert_eq!(s.reload(&mut copy, &edit), Ok((0, 0)), "{net:?}");
        let top = s.stack().remove(0);
        assert_eq!(top["line"], copy.line("end"), "{net:?}");

        // What the runtime cannot do is said, and does no harm.
        let edit = [("public class Holder", "public class Holder : List<int>")];
        let error = s.reload(&mut copy, &edit).unwrap_err();
        assert!(error.contains("restart"), "{error}");
        s.mark(&copy, &[]);
        assert_eq!(s.go("continue"), "exited 7", "{net:?}");
        assert!(s.output.contains("slow 39"), "{net:?}: {}", s.output);
    });
}

/// Writes down what a program can see about its own types and members.
const LOOK: &str = r#"
        const System.Reflection.BindingFlags all = (System.Reflection.BindingFlags)60;
        var say = typeof(Told).GetMethod("Say", all)!;
        var about = typeof(Told).GetCustomAttributes(false).Concat(say.GetCustomAttributes(false));
        var texts = about.Select(a => a is System.ComponentModel.DescriptionAttribute d ? d.Description : a is ObsoleteAttribute o ? o.Message : null);
        var takes = say.GetParameters().Select(p => $"{p.Name}={p.DefaultValue}");
        var levels = Enum.GetValues<Level>().Select(level => $"{level}{level:D}");
        return string.Join(" ", texts.Where(t => t != null).Concat(takes).Concat(levels)) + " " + Told.Say();
"#;

#[test]
#[ignore]
fn what_is_said_about_members_changes() {
    each(&ALL, |net| {
        let (mut copy, program) = Copy::new(net, "Said");
        let mut s = Session::start_copy(&copy, program, "edit", &["got"]);
        assert_eq!(s.stop(), "breakpoint got");
        let edit = [("        return \"\";\n", LOOK)];
        s.reload(&mut copy, &edit).unwrap_or_else(|error| panic!("{net:?}: {error}"));
        assert_eq!(s.eval("More(1)"), "\"old gone soon times=2 Low1 High2 2 10 2\"", "{net:?}");

        // Another text, one that comes, one that goes, a name and values.
        let edit = [
            ("[System.ComponentModel.Description(\"old\")]", "[System.ComponentModel.Description(\"new\"), System.ComponentModel.Category(\"kind\")]"),
            ("    [Obsolete(\"gone soon\")]\n", ""),
            ("Say(int times = 2) => $\"{times} ", "Say(int count = 3) => $\"{count} "),
            ("const int Most = 10", "const int Most = 11"),
            ("High = 2 }", "High = 4 }"),
        ];
        s.reload(&mut copy, &edit).unwrap_or_else(|error| panic!("{net:?}: {error}"));
        assert_eq!(s.eval("More(1)"), "\"new count=3 Low1 High4 3 11 4\"", "{net:?}");
        assert_eq!(s.eval("typeof(Told).IsDefined(typeof(ObsoleteAttribute), false)"), "false", "{net:?}");

        // Members of all kinds, in types with and without type parameters.
        let edit = [
            ("        yield return 1;\n", "        yield return 1;\n        foreach (int n in new[] { 5, 6 }) yield return n * 2;\n"),
            (
                "    internal const int Most",
                "    internal event Action<string>? Heard;\n    internal string Last { get; private set; } = \"none\";\n\
                 \x20   internal enum Kind { One, Two }\n    internal struct Spot { public int X; public Kind Of; }\n\
                 \x20   internal async Task<string> Hear(string text)\n    {\n        Heard += t => Last = t + text.Length;\n\
                 \x20       await Task.Yield();\n        Heard?.Invoke(text);\n        return $\"{Last} {new Spot { X = 3, Of = Kind.Two }.Of}\";\n    }\n\
                 \x20   internal static string Of<T>(T one) => $\"{typeof(T).Name} {one}\";\n    internal const int Most",
            ),
            ("$\"{typeof(T).Name}\"", "$\"{typeof(T).Name} {Value} {++asked} {more ??= 5}\""),
            ("    public T? Value;\n", "    public T? Value;\n    static int asked;\n    int? more;\n"),
        ];
        s.reload(&mut copy, &edit).unwrap_or_else(|error| panic!("{net:?}: {error}"));
        assert_eq!(s.eval("string.Join(\",\", Told.Count())"), "\"1,10,12\"", "{net:?}");
        assert_eq!(s.eval("new Told().Hear(\"abc\").Result"), "\"abc3 Two\"", "{net:?}");
        assert_eq!(s.eval("Told.Of(5)"), "\"Int32 5\"", "{net:?}");
        assert_eq!(s.eval("new Box<int>().Tell()"), "\"Int32 0 1 5\"", "{net:?}");
        assert_eq!(s.eval("new Box<string>().Tell()"), "\"String  1 5\"", "{net:?}");

        // What needs a restart is named, and what was there still runs.
        let restarts = [
            ("class Told\n", "sealed class Told\n", "changing the modifiers of Told"),
            ("internal static string Say(", "public static string Say(", "changing the modifiers of Told.Say"),
            ("    public int Size = 3;", "    public long Size = 3;", "Holder.Size"),
            ("public class Box<T>", "public class Box<T> where T : new()", "changing the type parameters of Box"),
            ("    public T? Value;\n", "    public T? Value;\n    static int Two() => 2;\n", "adding Box"),
            ("    static int turns;", "    [ThreadStatic] static int turns;", "changing [ThreadStatic] of Edited.turns"),
        ];
        for (before, after, message) in restarts {
            let error = s.reload(&mut copy, &[(before, after)]).expect_err(message);
            assert!(error.contains(message) && error.contains("restart"), "{net:?}: {error}");
            copy.change(&[(after, before)]);
        }
        s.mark(&copy, &[]);
        assert_eq!(s.go("continue"), "exited 7", "{net:?}");
    });
}

#[test]
#[ignore]
fn steps_go_on_in_changed_code() {
    each(&ALL, |net| {
        let (mut copy, program) = Copy::new(net, "Busy");
        let mut s = Session::start_copy(&copy, program, "busy", &["first"]);
        assert_eq!(s.stop(), "breakpoint first");
        // The method that runs, a lambda, one that waits, and a generic one.
        let edit = [
            (
                "        int first = 0; // @first\n",
                "        int first = 0; // @first\n        int between = first + 40; // @between\n",
            ),
            ("int sum = n + from;", "int sum = n + from + 1000;"),
            (
                "        text += got; // @woke\n",
                "        text += got; // @woke\n        text += \" after \"; // @after\n",
            ),
            (
                "return first ? one : other;",
                "ReadOnlySpan<int> odd = [1, 3, 5, 7, 9];\n        return first && odd.Length == 4 ? one : other;",
            ),
        ];
        let (changed, _) = s.reload(&mut copy, &edit).unwrap_or_else(|error| panic!("{net:?}: {error}"));
        assert!(changed >= 4, "{net:?}: {changed}");
        s.mark(&copy, &["lambda"]);
        assert_eq!(s.eval("source.Task.IsCompleted"), "false", "{net:?}");
        check!(net, s, "next" => "step between");
        // The object that keeps the variables is older than this one.
        assert_eq!(s.eval("between"), "0", "{net:?}");
        assert!(s.locals().contains(&("between".into(), "0".into())), "{net:?}: {:?}", s.locals());
        check!(net, s, "next" => "step plus");
        assert_eq!(s.eval("between"), "40", "{net:?}");
        check!(net, s, "next" => "breakpoint lambda", "stepOut" => "step plus", "next" => "step second");
        assert_eq!(s.eval("second"), "1002", "{net:?}");
        check!(net, s, "continue" => "breakpoint lambda", "continue" => "exited 7");
        // The one that was waiting in the old code goes on in the new.
        let lines: Vec<_> = s.output.lines().collect();
        assert_eq!(lines, ["other", "before 5 after 1002", "before 5 after ", "1003", "done"], "{net:?}");
    });
}

#[test]
#[ignore]
fn a_running_program_and_waiting_callers_change() {
    each(&ALL, |net| {
        let (mut copy, program) = Copy::new(net, "Again");
        let mut s = Session::start_copy(&copy, program, "again", &["gone"]);
        while !s.output.contains("ready") {
            s.event(&["output"]);
        }
        let assembly = copy.change(&[("return false; // @done", "return turns > 5; // @done")]);
        s.ask("hotReload", json!({ "assemblies": [assembly] }));
        assert_eq!(s.stop(), "breakpoint gone", "{net:?}");
        // The line it is at goes away, and so does one in the caller.
        let edit = [
            ("        Console.WriteLine(\"gone\"); // @gone\n", ""),
            (
                "        string text = \"outside\";\n",
                "        string text = \"outside\";\n        text += \" more\";\n",
            ),
            ("Console.WriteLine(text); // @back", "Console.WriteLine(text + n); // @back"),
            (
                "        Console.WriteLine(\"left\"); // @left\n",
                "        int turn = 9;\n        Console.WriteLine($\"left {turn}\"); // @left\n",
            ),
        ];
        assert_eq!(s.reload(&mut copy, &edit), Ok((3, 0)), "{net:?}");
        s.mark(&copy, &["back", "left"]);
        let lines: Vec<u64> = s.stack().iter().take(3).map(|frame| frame["line"].as_u64().unwrap()).collect();
        assert_eq!(lines, [copy.line("kept"), copy.line("call"), copy.line("again")], "{net:?}");
        s.go("next");
        assert!(s.output.trim_end().ends_with("\n3") && !s.output.contains("gone"), "{net:?}: {}", s.output);
        let mut nexts = || {
            s.go("next");
            s.stack()[0]["line"].as_u64().unwrap()
        };
        let (call, back, again, left) = (copy.line("call"), copy.line("back"), copy.line("again"), copy.line("left"));
        assert_eq!([(); 6].map(|_| nexts()), [call, back, back + 1, again, left - 1, left], "{net:?}");
        s.mark(&copy, &[]);
        assert_eq!(s.go("continue"), "exited 7", "{net:?}");
        assert!(s.output.contains("outside3") && s.output.contains("left 9"), "{net:?}: {}", s.output);
    });
}
