//! What stands for `{{name}}`: values of the file, of the chosen environment, made up ones, and parts of
//! answers to requests with a name.

use std::{collections::HashMap, path::Path};

use anyhow::{Context as _, Result};
use jiff::{Timestamp, ToSpan as _, ZonedDateTime};
use serde_json::Value;
use uuid::Uuid;

use super::Answer;
use crate::paint::holes;

/// Shared files, private ones, and Visual Studio's private ones. Later ones win.
const FILES: [&str; 3] = ["http-client.env.json", "http-client.private.env.json", "http-client.env.json.user"];
/// Values for every environment, as Visual Studio has them.
const SHARED: &str = "$shared";
/// Values may name others, but not each other forever.
const DEEPEST: usize = 10;

pub type Environments = Vec<(String, Vec<(String, String)>)>;

/// The environments for requests in `folder`: of the nearest files on the way up to `root`.
pub fn environments(folder: &Path, root: &Path) -> Result<Environments> {
    let mut found = Environments::new();
    for name in FILES {
        let places = folder.ancestors().take_while(|place| place.starts_with(root) || *place == folder);
        let Some(path) = places.map(|place| place.join(name)).find(|path| path.is_file()) else { continue };
        let read = || -> Result<Value> { Ok(serde_json::from_slice(&std::fs::read(&path)?)?) };
        let Value::Object(all) = read().with_context(|| format!("reading {}", path.display()))? else { continue };
        for (environment, values) in all {
            let at = found.iter().position(|(name, _)| *name == environment).unwrap_or_else(|| {
                found.push((environment, Vec::new()));
                found.len() - 1
            });
            flatten("", &values, &mut found[at].1);
        }
    }
    if let Some(at) = found.iter().position(|(name, _)| name == SHARED) {
        let (_, shared) = found.remove(at);
        for (_, values) in &mut found {
            values.splice(0..0, shared.iter().cloned());
        }
    }
    Ok(found)
}

/// Gives values in objects names with dots.
fn flatten(name: &str, value: &Value, into: &mut Vec<(String, String)>) {
    match value {
        Value::Object(fields) => {
            for (field, value) in fields {
                let name = if name.is_empty() { field.clone() } else { format!("{name}.{field}") };
                flatten(&name, value, into);
            }
        }
        _ if name.is_empty() => {}
        value => into.push((name.to_string(), plain(value))),
    }
}

/// Text without its quotes.
fn plain(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), str::to_string)
}

#[derive(Clone, Default)]
pub struct Values {
    /// Set in the file. The last with a name counts.
    pub own: Vec<(String, String)>,
    pub environment: Vec<(String, String)>,
    /// To the requests with a name.
    pub answers: HashMap<String, Answer>,
}

impl Values {
    /// The text with its variables filled in, or the first one that has no value.
    pub fn fill(&self, text: &str) -> Result<String, String> {
        self.fill_in(text, 0)
    }

    fn fill_in(&self, text: &str, deep: usize) -> Result<String, String> {
        let (mut filled, mut from) = (String::new(), 0);
        for hole in holes(text) {
            filled.push_str(&text[from..hole.start]);
            let name = text[hole.start + 2..hole.end - 2].trim();
            filled.push_str(&self.value(name, deep).ok_or_else(|| name.to_string())?);
            from = hole.end;
        }
        filled.push_str(&text[from..]);
        Ok(filled)
    }

    fn value(&self, name: &str, deep: usize) -> Option<String> {
        if let Some(dynamic) = name.strip_prefix('$') {
            return made_up(dynamic);
        }
        let last = |of: &[(String, String)]| of.iter().rev().find(|(own, _)| own == name).map(|(_, value)| value.clone());
        match last(&self.own).or_else(|| last(&self.environment)) {
            Some(_) if deep == DEEPEST => None,
            Some(value) => self.fill_in(&value, deep + 1).ok(),
            None => self.answered(name),
        }
    }

    /// `login.response.body.$.token` or `login.response.headers.Location`.
    fn answered(&self, name: &str) -> Option<String> {
        let (request, part) = name.split_once(".response.")?;
        let answer = self.answers.get(request)?;
        if let Some(header) = part.strip_prefix("headers.") {
            return answer.header(header).map(str::to_string);
        }
        let part = part.strip_prefix("body")?.trim_start_matches('.');
        let text = String::from_utf8_lossy(&answer.body);
        if matches!(part, "" | "*") {
            return Some(text.into_owned());
        }
        let body: Value = serde_json::from_str(&text).ok()?;
        let mut at = &body;
        for step in part.trim_start_matches('$').split(['.', '[']).filter(|step| !step.is_empty()) {
            let step = step.trim_end_matches(']').trim_matches(['\'', '"']);
            at = match at {
                Value::Array(all) => all.get(step.parse::<usize>().ok()?)?,
                other => other.get(step)?,
            };
        }
        Some(plain(at))
    }
}

/// A number below `end`, by chance.
fn chance(end: u64) -> u64 {
    // The low half has two bits that are always the same, at its top.
    (Uuid::new_v4().as_u128() as u64 & (u64::MAX >> 2)) % end.max(1)
}

fn letters(count: Option<&str>, from: &str) -> Option<String> {
    let from: Vec<char> = from.chars().collect();
    let count = count.map_or(Some(10), |count| count.parse::<usize>().ok()).filter(|count| *count <= 100_000)?;
    Some((0..count).map(|_| from[chance(from.len() as u64) as usize]).collect())
}

const LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const DIGITS: &str = "0123456789";

/// Values that differ each time: Rider's, and those of Visual Studio, whose arguments stand behind a space.
fn made_up(name: &str) -> Option<String> {
    let name = name.trim();
    let end = name.find(['(', ' ']).unwrap_or(name.len());
    let (word, rest) = name.split_at(end);
    let rest = rest.trim().trim_start_matches('(').trim_end_matches(')');
    let given: Vec<&str> = rest.split([',', ' ']).map(str::trim).filter(|one| !one.is_empty()).collect();
    let whole = |usual: (i64, i64)| -> Option<i64> {
        let number = |at: usize, usual| given.get(at).map_or(Some(usual), |one: &&str| one.parse::<i64>().ok());
        let (from, to) = match given.len() {
            1 => (0, number(0, usual.1)?),
            _ => (number(0, usual.0)?, number(1, usual.1)?),
        };
        Some(from + chance(to.checked_sub(from).filter(|size| *size > 0)? as u64) as i64)
    };
    if let Some(name) = word.strip_prefix("env.") {
        return std::env::var(name).ok();
    }
    match word {
        "uuid" | "guid" | "random.uuid" => Some(Uuid::new_v4().to_string()),
        "timestamp" | "datetime" | "localDatetime" if !given.is_empty() => moment(word, &given),
        "timestamp" => Some(Timestamp::now().as_second().to_string()),
        "isoTimestamp" | "datetime" => Some(Timestamp::now().strftime("%Y-%m-%dT%H:%M:%SZ").to_string()),
        "localDatetime" => Some(ZonedDateTime::now().strftime("%Y-%m-%dT%H:%M:%S%:z").to_string()),
        "randomInt" | "random.integer" => whole((0, 1000)).map(|number| number.to_string()),
        "random.float" => {
            let number = |at: usize, usual| given.get(at).map_or(Some(usual), |one: &&str| one.parse::<f64>().ok());
            let (from, to) = (number(0, 0.)?, number(1, 1000.)?);
            Some((from + (to - from) * (chance(1 << 53) as f64 / (1u64 << 53) as f64)).to_string())
        }
        "random.alphabetic" => letters(given.first().copied(), LETTERS),
        "random.alphanumeric" => letters(given.first().copied(), &format!("{LETTERS}{DIGITS}_")),
        "random.numeric" => letters(given.first().copied(), DIGITS),
        "random.hexadecimal" => letters(given.first().copied(), "0123456789ABCDEF"),
        "random.email" => Some(format!("{}@example.com", letters(Some("8"), LETTERS)?.to_lowercase())),
        "processEnv" => std::env::var(given.first()?).ok(),
        _ => None,
    }
}

/// `$datetime iso8601 -1 d` and `$timestamp 2 h`.
fn moment(word: &str, given: &[&str]) -> Option<String> {
    let (form, shift) = if word == "timestamp" { ("", given) } else { (given[0], &given[1..]) };
    let now = ZonedDateTime::now();
    let now = if word == "datetime" { now.with_time_zone(jiff::tz::TimeZone::UTC) } else { now };
    let at = match shift {
        [] => now,
        [count, unit] => {
            let count: i32 = count.parse().ok()?;
            let span = match *unit {
                "ms" => i64::from(count).milliseconds(),
                "s" => count.seconds(),
                "m" => count.minutes(),
                "h" => count.hours(),
                "d" => count.days(),
                "w" => count.weeks(),
                "M" => count.months(),
                "y" => count.years(),
                _ => return None,
            };
            now.checked_add(span).ok()?
        }
        _ => return None,
    };
    let zone = if word == "datetime" { "Z" } else { "%:z" };
    match form.trim_matches(['"', '\'']) {
        "" => Some(at.timestamp().as_second().to_string()),
        "iso8601" => Some(at.strftime(&format!("%Y-%m-%dT%H:%M:%S{zone}")).to_string()),
        "rfc1123" => Some(at.strftime("%a, %d %b %Y %H:%M:%S GMT").to_string()).filter(|_| word == "datetime"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Values, environments};
    use crate::http::Answer;

    fn pairs(of: &[(&str, &str)]) -> Vec<(String, String)> {
        of.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect()
    }

    #[test]
    fn fills_in_values() {
        let mut values = Values {
            own: pairs(&[("host", "a"), ("url", "http://{{host}}/{{id}}"), ("host", "b"), ("round", "{{round}}")]),
            environment: pairs(&[("host", "env"), ("id", "7")]),
            ..Values::default()
        };
        assert_eq!(values.fill("GET {{url}}?{{ id }}"), Ok("GET http://b/7?7".into()));
        assert_eq!(values.fill("{{none}}"), Err("none".into()));
        assert!(values.fill("{{round}}").is_err());
        assert_eq!(values.fill("{{open"), Ok("{{open".into()));
        let body = br#"{"token": "abc", "items": [{"id": 3}]}"#.to_vec();
        let answer = Answer { body, headers: pairs(&[("Location", "/x")]), ..Answer::default() };
        values.answers.insert("login".into(), answer);
        assert_eq!(values.fill("{{login.response.body.$.token}}{{login.response.headers.location}}"), Ok("abc/x".into()));
        assert_eq!(values.fill("{{login.response.body.$.items[0].id}}"), Ok("3".into()));
        assert!(values.fill("{{login.response.body.$.items[1].id}}").is_err());
    }

    #[test]
    fn makes_values_up() {
        let values = Values::default();
        let get = |name: &str| values.fill(&format!("{{{{{name}}}}}")).unwrap();
        assert_eq!(get("$uuid").len(), 36);
        assert_ne!(get("$guid"), get("$random.uuid"));
        for _ in 0..50 {
            assert!((5..8).contains(&get("$random.integer(5, 8)").parse::<i64>().unwrap()));
            assert!((-3..0).contains(&get("$randomInt -3 0").parse::<i64>().unwrap()));
            assert!((0..1000).contains(&get("$randomInt").parse::<i64>().unwrap()));
            assert!((1. ..2.).contains(&get("$random.float(1, 2)").parse::<f64>().unwrap()));
        }
        assert_eq!(get("$random.alphabetic(12)").len(), 12);
        assert!(get("$random.hexadecimal(4)").chars().all(|c| c.is_ascii_hexdigit()));
        assert!(get("$random.email").ends_with("@example.com"));
        let (now, later): (i64, i64) = (get("$timestamp").parse().unwrap(), get("$timestamp 1 h").parse().unwrap());
        assert!((3599..=3602).contains(&(later - now)));
        assert!(get("$isoTimestamp").ends_with('Z') && get("$datetime iso8601 -1 d").ends_with('Z'));
        for wrong in ["$nothing", "$random.integer(3, 3)", "$random.integer(a)", "$datetime odd", "$timestamp 1 q"] {
            assert!(values.fill(&format!("{{{{{wrong}}}}}")).is_err(), "{wrong}");
        }
    }

    #[test]
    fn reads_environments() {
        let root = std::env::temp_dir().join(format!("ridercraft-env-{}", std::process::id()));
        let inner = root.join("a/b");
        std::fs::create_dir_all(&inner).unwrap();
        assert!(environments(&inner, &root).unwrap().is_empty());
        let public = r#"{"$shared": {"v": 1, "host": "s"}, "dev": {"host": "d", "deep": {"x": true}}, "live": {}}"#;
        std::fs::write(root.join("http-client.env.json"), public).unwrap();
        std::fs::write(root.join("a/http-client.private.env.json"), r#"{"dev": {"key": "secret"}}"#).unwrap();
        let found = environments(&inner, &root).unwrap();
        assert_eq!(found[0], ("dev".into(), pairs(&[("v", "1"), ("host", "s"), ("host", "d"), ("deep.x", "true"), ("key", "secret")])));
        assert_eq!(found[1].0, "live");
        std::fs::write(root.join("a/http-client.private.env.json"), "{").unwrap();
        assert!(environments(&inner, &root).unwrap_err().to_string().contains("private"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
