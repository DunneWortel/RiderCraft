//! The package sources of NuGet, in the `NuGet.Config` files that hold them.
//! Files are changed in place, so that all else in them stays as it is.

use std::{
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail, ensure};
use roxmltree::{Document, Node};

const SOURCES: &str = "packageSources";
const DISABLED: &str = "disabledPackageSources";
const LOGINS: &str = "packageSourceCredentials";

const EMPTY: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<configuration>\n</configuration>\n";

/// Whom a file counts for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// It stands at the solution, or above it.
    Solution,
    User,
    /// Comes with other programs, and is not changed.
    Machine,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub name: String,
    /// A URL or a folder.
    pub url: String,
    pub on: bool,
    /// Who logs in, if a login is stored.
    pub user: Option<String>,
    /// Whether the file holds its password for all to read.
    pub bare: bool,
    pub file: PathBuf,
    pub scope: Scope,
}

/// Who logs in at a source.
#[derive(Clone, PartialEq)]
pub struct Login {
    pub user: String,
    pub password: String,
}

/// Where the files are for one solution.
#[derive(Clone, Debug, Default)]
pub struct Places {
    pub solution: Option<PathBuf>,
    /// The user's own file. There is none in tests that do not say so.
    pub user: Option<PathBuf>,
    /// The folder of the files that come with other programs.
    pub machine: Option<PathBuf>,
}

impl Places {
    /// The ones that count for this user.
    pub fn real(solution: Option<PathBuf>) -> Self {
        if cfg!(test) {
            return Self { solution, ..Self::default() };
        }
        let user = match cfg!(windows) {
            true => dirs::config_dir().map(|dir| dir.join("NuGet")),
            false => dirs::home_dir().map(|dir| dir.join(".nuget").join("NuGet")),
        };
        let machine = match cfg!(windows) {
            true => std::env::var_os("ProgramFiles(x86)").map(|dir| PathBuf::from(dir).join("NuGet").join("Config")),
            false => Some("/etc/opt/NuGet/Config".into()),
        };
        Self { solution, user: user.map(|dir| dir.join("NuGet.Config")), machine }
    }

    /// The files there are. The first one goes first.
    fn files(&self) -> Vec<(PathBuf, Scope)> {
        let mut all = Vec::new();
        // Tests keep to their own folder.
        let far = if cfg!(test) { 1 } else { usize::MAX };
        let above = self.solution.iter().flat_map(|dir| dir.ancestors().take(far));
        all.extend(above.filter_map(config_in).map(|file| (file, Scope::Solution)));
        all.extend(self.user.iter().filter(|file| file.is_file()).map(|file| (file.clone(), Scope::User)));
        let machine = self.machine.iter().filter_map(|dir| std::fs::read_dir(dir).ok()).flatten().flatten();
        let mut machine: Vec<_> = machine.map(|entry| entry.path()).collect();
        machine.retain(|file| file.extension().is_some_and(|kind| kind.eq_ignore_ascii_case("config")));
        machine.sort();
        all.extend(machine.into_iter().map(|file| (file, Scope::Machine)));
        // The solution may stand below the user's file.
        let mut seen: Vec<PathBuf> = Vec::new();
        all.retain(|(file, scope)| {
            let own = *scope == Scope::Solution && Some(file) == self.user.as_ref();
            let new = !own && !seen.contains(file);
            seen.push(file.clone());
            new
        });
        all
    }

    /// The file for new sources, which may have to be made.
    pub fn file(&self, scope: Scope) -> Result<PathBuf> {
        match scope {
            Scope::Solution => {
                let dir = self.solution.as_ref().context("No solution is open")?;
                Ok(config_in(dir).unwrap_or_else(|| dir.join("nuget.config")))
            }
            Scope::User => self.user.clone().context("There is no folder for the user's settings"),
            Scope::Machine => bail!("That file belongs to another program"),
        }
    }
}

/// The file in a folder, however its name is written.
fn config_in(dir: &Path) -> Option<PathBuf> {
    ["nuget.config", "NuGet.config", "NuGet.Config"].iter().map(|name| dir.join(name)).find(|file| file.is_file())
}

/// Reads all sources that count, each with the file it comes from. Files that
/// cannot be read are named too.
pub fn read(places: &Places) -> (Vec<Source>, Vec<String>) {
    let (mut wrong, mut texts) = (Vec::new(), Vec::new());
    for (file, scope) in places.files() {
        match std::fs::read_to_string(&file) {
            Ok(text) => texts.push((file, scope, text)),
            Err(error) => wrong.push(format!("{}: {error}", file.display())),
        }
    }
    let mut read = Vec::new();
    for (file, scope, text) in &texts {
        match Document::parse(plain(text)) {
            Ok(document) => read.push((file, *scope, document)),
            Err(error) => wrong.push(format!("{}: {error}", file.display())),
        }
    }
    (gather(&read), wrong)
}

fn gather(files: &[(&PathBuf, Scope, Document)]) -> Vec<Source> {
    let mut found: Vec<Source> = Vec::new();
    let (mut off, mut logins) = (HashMap::<String, bool>::new(), HashMap::<String, (String, bool)>::new());
    // From the farthest to the nearest, which has the last word.
    for (file, scope, document) in files.iter().rev() {
        for one in items(document, SOURCES) {
            match one.tag_name().name() {
                "clear" => found.clear(),
                "remove" => found.retain(|source| !same(&source.name, key(one))),
                _ => {
                    let source = Source {
                        name: key(one).to_string(),
                        url: one.attribute("value").unwrap_or_default().to_string(),
                        on: true,
                        user: None,
                        bare: false,
                        file: (*file).clone(),
                        scope: *scope,
                    };
                    found.retain(|old| !same(&old.name, &source.name));
                    found.push(source);
                }
            }
        }
        for one in items(document, DISABLED) {
            match one.tag_name().name() {
                "clear" => off.clear(),
                "remove" => drop(off.remove(&key(one).to_lowercase())),
                _ => drop(off.insert(key(one).to_lowercase(), one.attribute("value").is_none_or(|on| same(on, "true")))),
            }
        }
        for login in items(document, LOGINS) {
            let value = |name: &str| {
                let found = login.children().find(|one| one.is_element() && same(key(*one), name));
                found.and_then(|one| one.attribute("value"))
            };
            let bare = value("ClearTextPassword").is_some_and(|password| !is_variable(password));
            let user = value("Username").unwrap_or_default().to_string();
            logins.insert(decoded(login.tag_name().name()).to_lowercase(), (user, bare));
        }
    }
    for source in &mut found {
        let name = source.name.to_lowercase();
        source.on = !off.get(&name).copied().unwrap_or(false);
        if let Some((user, bare)) = logins.remove(&name) {
            (source.user, source.bare) = (Some(user), bare);
        }
    }
    found
}

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn key<'a>(one: Node<'a, '_>) -> &'a str {
    one.attribute("key").unwrap_or_default()
}

fn plain(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

fn section<'a, 'input>(document: &'a Document<'input>, name: &str) -> Option<Node<'a, 'input>> {
    document.root_element().children().find(|one| one.is_element() && one.tag_name().name() == name)
}

fn items<'a, 'input>(document: &'a Document<'input>, name: &str) -> impl Iterator<Item = Node<'a, 'input>> {
    section(document, name).into_iter().flat_map(|section| section.children()).filter(|one| one.is_element())
}

/// Whether a password only names a variable of the environment.
pub fn is_variable(password: &str) -> bool {
    let name = password.strip_prefix('%').and_then(|rest| rest.strip_suffix('%'));
    name.is_some_and(|name| !name.is_empty() && !name.contains(['%', ' ']))
}

// Changing them

/// Adds a source to a file, which is made if there is none.
pub fn add(places: &Places, scope: Scope, name: &str, url: &str, login: Option<&Login>) -> Result<()> {
    let (name, url) = checked(name, url)?;
    ensure!(!read(places).0.iter().any(|old| same(&old.name, name)), "There is a source named {name} already");
    let entry = login.map(secret).transpose()?;
    change(&places.file(scope)?, |text| {
        let text = put(text, SOURCES, &add_line(&[("key", name), ("value", url)]))?;
        match &entry {
            Some(entry) => put_login(&text, name, entry),
            None => Ok(text),
        }
    })
}

fn checked<'a>(name: &'a str, url: &'a str) -> Result<(&'a str, &'a str)> {
    let (name, url) = (name.trim(), url.trim());
    ensure!(!name.is_empty(), "The source needs a name");
    ensure!(!url.is_empty(), "The source needs a URL or a folder");
    Ok((name, url))
}

/// Gives a source another name, place or login. Without a login it keeps the
/// one it has.
pub fn edit(places: &Places, old: &Source, name: &str, url: &str, login: Option<&Login>) -> Result<()> {
    let (name, url) = checked(name, url)?;
    ensure!(old.scope != Scope::Machine, "{} belongs to another program", old.file.display());
    let taken = read(places).0.iter().any(|one| same(&one.name, name) && !same(&one.name, &old.name));
    ensure!(!taken, "There is a source named {name} already");
    let entry = login.map(secret).transpose()?;
    for (file, scope) in places.files() {
        if scope == Scope::Machine {
            continue;
        }
        let own = file == old.file;
        change(&file, |text| {
            let mut text = text.to_string();
            if own {
                text = set(&text, SOURCES, &old.name, "value", url)?;
                text = set(&text, SOURCES, &old.name, "key", name)?;
            }
            text = set(&text, DISABLED, &old.name, "key", name)?;
            text = rename_login(&text, &old.name, name)?;
            match &entry {
                Some(entry) if own => put_login(&text, name, entry),
                Some(_) => take(&text, LOGINS, name),
                None => Ok(text),
            }
        })?;
    }
    Ok(())
}

/// Turns a source on or off, for the ones its file counts for.
pub fn turn(places: &Places, source: &Source, on: bool) -> Result<()> {
    for (file, scope) in places.files() {
        if scope != Scope::Machine {
            change(&file, |text| take(text, DISABLED, &source.name))?;
        }
    }
    let still_on = read(places).0.iter().any(|one| same(&one.name, &source.name) && one.on);
    if on == still_on {
        return Ok(());
    }
    // What another program's file says is answered in the user's.
    let file = if source.scope == Scope::Machine { places.file(Scope::User)? } else { source.file.clone() };
    let value = if on { "false" } else { "true" };
    change(&file, |text| put(text, DISABLED, &add_line(&[("key", &source.name), ("value", value)])))
}

/// Removes a source with its login.
pub fn remove(places: &Places, source: &Source) -> Result<()> {
    ensure!(source.scope != Scope::Machine, "{} belongs to another program. Turn the source off instead", source.file.display());
    for (file, scope) in places.files() {
        // A file below may have changed the same source, which goes with it;
        // one above has one of its own, whose login is in that file.
        if scope == Scope::Machine {
            continue;
        }
        let own = file == source.file;
        change(&file, |text| match own {
            true => take(&take(&take(text, SOURCES, &source.name)?, DISABLED, &source.name)?, LOGINS, &source.name),
            false => Ok(text.to_string()),
        })?;
    }
    Ok(())
}

/// Removes the login of a source.
pub fn forget_login(places: &Places, name: &str) -> Result<()> {
    let files = places.files().into_iter().filter(|(_, scope)| *scope != Scope::Machine);
    files.map(|(file, _)| change(&file, |text| take(text, LOGINS, name))).collect()
}

/// Changes a file's text, if that makes a difference.
fn change(file: &Path, with: impl FnOnce(&str) -> Result<String>) -> Result<()> {
    let old = match std::fs::read_to_string(file) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).with_context(|| format!("reading {}", file.display())),
    };
    let text = old.as_deref().unwrap_or(EMPTY);
    let mark = &text[..text.len() - plain(text).len()];
    let new = with(plain(text)).with_context(|| format!("changing {}", file.display()))?;
    if new == plain(text) {
        return Ok(());
    }
    Document::parse(&new).context("the file would be damaged")?;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, format!("{mark}{new}")).with_context(|| format!("writing {}", file.display()))
}

fn escaped(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn add_line(attributes: &[(&str, &str)]) -> String {
    let all = attributes.iter().map(|(name, value)| format!(" {name}=\"{}\"", escaped(value)));
    format!("<add{} />", all.collect::<String>())
}

/// Puts an element at the end of a section, which is made if there is none.
fn put(text: &str, name: &str, element: &str) -> Result<String> {
    let document = Document::parse(text)?;
    let end = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let element = element.replace('\n', end);
    let root = document.root_element();
    let (into, element) = match section(&document, name) {
        Some(section) => (section, format!("    {element}{end}")),
        None => (root, format!("  <{name}>{end}    {element}{end}  </{name}>{end}")),
    };
    let range = into.range();
    let whole = &text[range.clone()];
    let tag = into.tag_name().name();
    if whole.ends_with("/>") {
        // It was closed at once.
        let open = whole.trim_end_matches("/>").trim_end();
        let indent = if into == root { "" } else { "  " };
        return Ok(replaced(text, range, &format!("{open}>{end}{element}{indent}</{tag}>")));
    }
    let close = range.start + whole.rfind("</").context("an element without an end")?;
    // Before the spaces that indent the end.
    let line = text[..close].trim_end_matches([' ', '\t']).len();
    if text[..line].ends_with('\n') {
        return Ok(replaced(text, line..line, &element));
    }
    let indent = if into == root { "" } else { "  " };
    Ok(replaced(text, close..close, &format!("{end}{element}{indent}")))
}

fn replaced(text: &str, range: Range<usize>, with: &str) -> String {
    [&text[..range.start], with, &text[range.end..]].concat()
}

/// The entry of a source in a section.
fn entry<'a, 'input>(document: &'a Document<'input>, section: &str, name: &str) -> Option<Node<'a, 'input>> {
    items(document, section).filter(|one| !matches!(one.tag_name().name(), "clear" | "remove")).find(|one| match section {
        LOGINS => same(&decoded(one.tag_name().name()), name),
        _ => same(key(*one), name),
    })
}

/// Takes the entry of a source out of a section, with its line.
fn take(text: &str, section: &str, name: &str) -> Result<String> {
    let document = Document::parse(text)?;
    let Some(found) = entry(&document, section, name) else { return Ok(text.to_string()) };
    let mut range = found.range();
    let before = text[..range.start].trim_end_matches([' ', '\t']);
    let after = text[range.end..].trim_start_matches([' ', '\t']);
    if before.ends_with('\n') && (after.starts_with('\n') || after.starts_with("\r\n")) {
        range = before.len()..text.len() - after.trim_start_matches('\r').len() + 1;
    }
    Ok(replaced(text, range, ""))
}

/// Gives an attribute of a source's entry another value.
fn set(text: &str, section: &str, name: &str, attribute: &str, value: &str) -> Result<String> {
    let document = Document::parse(text)?;
    let Some(found) = entry(&document, section, name) else { return Ok(text.to_string()) };
    let Some(old) = found.attribute_node(attribute) else { return Ok(text.to_string()) };
    if old.value() == value {
        return Ok(text.to_string());
    }
    Ok(replaced(text, old.range_value(), &escaped(value)))
}

// Logins

/// The name of an element cannot have everything that a source's name can.
fn encoded(name: &str) -> String {
    let mut out = String::new();
    for (at, c) in name.chars().enumerate() {
        let plain = c.is_alphabetic() || c == '_' || (at > 0 && (c.is_numeric() || matches!(c, '-' | '.')));
        match plain {
            true => out.push(c),
            false => out.push_str(&format!("_x{:04X}_", c as u32)),
        }
    }
    out
}

fn decoded(name: &str) -> String {
    let (mut out, mut rest) = (String::new(), name);
    while let Some(at) = rest.find("_x") {
        let code = rest.get(at + 2..at + 6).and_then(|code| u32::from_str_radix(code, 16).ok()).and_then(char::from_u32);
        match code.filter(|_| rest[at + 6..].starts_with('_')) {
            Some(c) => {
                out.push_str(&rest[..at]);
                out.push(c);
                rest = &rest[at + 7..];
            }
            None => {
                out.push_str(&rest[..at + 2]);
                rest = &rest[at + 2..];
            }
        }
    }
    out + rest
}

/// The lines of a login, with the password locked up.
fn secret(login: &Login) -> Result<[String; 2]> {
    let user = login.user.trim();
    ensure!(!user.is_empty(), "The login needs a user name");
    ensure!(!login.password.is_empty(), "The login needs a password");
    let password = match is_variable(&login.password) {
        true => add_line(&[("key", "ClearTextPassword"), ("value", &login.password)]),
        false => add_line(&[("key", "Password"), ("value", &lock(&login.password)?)]),
    };
    Ok([add_line(&[("key", "Username"), ("value", user)]), password])
}

fn put_login(text: &str, name: &str, lines: &[String; 2]) -> Result<String> {
    let (tag, [user, password]) = (encoded(name), lines);
    put(&take(text, LOGINS, name)?, LOGINS, &format!("<{tag}>\n      {user}\n      {password}\n    </{tag}>"))
}

fn rename_login(text: &str, old: &str, new: &str) -> Result<String> {
    if old == new {
        return Ok(text.to_string());
    }
    let document = Document::parse(text)?;
    let Some(found) = entry(&document, LOGINS, old) else { return Ok(text.to_string()) };
    let (tag, new) = (found.tag_name().name(), encoded(new));
    let whole = &text[found.range()];
    let inside = whole.strip_prefix(&format!("<{tag}")).context("an element without its name")?;
    let renamed = match inside.trim_end_matches('>').trim_end().strip_suffix(&format!("</{tag}")) {
        Some(inside) => format!("<{new}{inside}</{new}>"),
        None => format!("<{new}{inside}"),
    };
    Ok(replaced(text, found.range(), &renamed))
}

/// Locks a password up for this user of Windows, as NuGet does it.
#[cfg(windows)]
fn lock(password: &str) -> Result<String> {
    Ok(base64(&windows::protect(password.as_bytes())?))
}

/// NuGet can only do so on Windows.
#[cfg(not(windows))]
fn lock(_: &str) -> Result<String> {
    bail!("NuGet keeps passwords as plain text here. Put it in a variable of the environment and type %NAME% instead")
}

#[cfg(windows)]
fn base64(bytes: &[u8]) -> String {
    const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for part in bytes.chunks(3) {
        let all = part.iter().fold(0u32, |all, byte| all << 8 | u32::from(*byte)) << (8 * (3 - part.len()));
        for at in 0..4 {
            match at <= part.len() {
                true => out.push(SIGNS[(all >> (18 - 6 * at)) as usize & 63] as char),
                false => out.push('='),
            }
        }
    }
    out
}

#[cfg(windows)]
mod windows {
    use std::{ffi::c_void, io, ptr};

    use anyhow::{Context as _, Result};

    #[repr(C)]
    struct Blob {
        length: u32,
        data: *mut u8,
    }

    impl Blob {
        /// Windows only reads what is given to it, although it asks for more.
        fn of(bytes: &[u8]) -> Self {
            Self { length: bytes.len() as u32, data: bytes.as_ptr().cast_mut() }
        }
    }

    /// What NuGet mixes in.
    const SALT: &[u8] = b"NuGet";
    /// Never show a window.
    const QUIET: u32 = 1;

    type Act = unsafe extern "system" fn(
        *const Blob,
        *const c_void,
        *const Blob,
        *const c_void,
        *const c_void,
        u32,
        *mut Blob,
    ) -> i32;

    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptProtectData(
            data: *const Blob,
            about: *const c_void,
            salt: *const Blob,
            reserved: *const c_void,
            prompt: *const c_void,
            flags: u32,
            out: *mut Blob,
        ) -> i32;
        #[cfg(test)]
        fn CryptUnprotectData(
            data: *const Blob,
            about: *const c_void,
            salt: *const Blob,
            reserved: *const c_void,
            prompt: *const c_void,
            flags: u32,
            out: *mut Blob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }

    fn act(with: Act, bytes: &[u8]) -> Result<Vec<u8>> {
        let mut out = Blob { length: 0, data: ptr::null_mut() };
        let (data, salt) = (Blob::of(bytes), Blob::of(SALT));
        // SAFETY: the blobs point at slices that outlive the call, and what
        // comes back is copied before it is freed.
        unsafe {
            if with(&data, ptr::null(), &salt, ptr::null(), ptr::null(), QUIET, &mut out) == 0 {
                return Err(io::Error::last_os_error()).context("Windows did not lock the password up");
            }
            let copy = std::slice::from_raw_parts(out.data, out.length as usize).to_vec();
            LocalFree(out.data.cast());
            Ok(copy)
        }
    }

    pub fn protect(bytes: &[u8]) -> Result<Vec<u8>> {
        act(CryptProtectData, bytes)
    }

    #[cfg(test)]
    pub fn unprotect(bytes: &[u8]) -> Result<Vec<u8>> {
        act(CryptUnprotectData, bytes)
    }
}

// The local caches

/// A folder where NuGet keeps what it downloaded.
#[derive(Clone, Debug, PartialEq)]
pub struct Cache {
    /// As `dotnet nuget locals` calls it.
    pub name: String,
    pub path: PathBuf,
    /// In bytes, once it was counted.
    pub size: Option<u64>,
}

impl Cache {
    pub fn title(&self) -> &str {
        match self.name.as_str() {
            "http-cache" => "Answers of the sources",
            "global-packages" => "Packages",
            "temp" => "Temporary files",
            "plugins-cache" => "Answers of login plugins",
            other => other,
        }
    }

    /// Deletes what is in it.
    pub fn clear(&self) -> Result<()> {
        ensure!(!cfg!(test), "tests do not clear what the user has");
        crate::dotnet::ask(&["nuget", "locals", &self.name, "--clear"], &std::env::temp_dir()).map(drop)
    }
}

/// The caches there are, with their sizes. Takes a while.
pub fn caches() -> Result<Vec<Cache>> {
    ensure!(!cfg!(test), "tests do not look at what the user has");
    let mut all = read_caches(&crate::dotnet::ask(&["nuget", "locals", "all", "--list"], &std::env::temp_dir())?);
    for one in &mut all {
        one.size = Some(size(&one.path));
    }
    Ok(all)
}

/// Reads lines like `http-cache: C:\…`, with `info : ` before them in older ones.
fn read_caches(text: &str) -> Vec<Cache> {
    let lines = text.lines().map(|line| line.trim().trim_start_matches("info :").trim());
    let read = lines.filter_map(|line| {
        let (name, path) = line.split_once(": ")?;
        (!name.contains(' ')).then(|| Cache { name: name.into(), path: path.trim().into(), size: None })
    });
    read.collect()
}

pub fn size(dir: &Path) -> u64 {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let sizes = entries.map(|entry| match entry.metadata() {
        Ok(data) if data.is_dir() => size(&entry.path()),
        Ok(data) if data.is_file() => data.len(),
        _ => 0,
    });
    sizes.sum()
}

/// "1.4 GB".
pub fn bytes(count: u64) -> String {
    let units = [("GB", 1e9), ("MB", 1e6), ("KB", 1e3)];
    let found = units.into_iter().find(|(_, unit)| count as f64 >= *unit);
    found.map_or(format!("{count} bytes"), |(name, unit)| format!("{:.1} {name}", count as f64 / unit))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{
        Cache, Login, Places, Scope, Source, add, bytes, decoded, edit, encoded, forget_login, read, read_caches, remove,
        turn,
    };

    const USER: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<configuration>
  <packageSources>
    <add key="nuget.org" value="https://api.nuget.org/v3/index.json" protocolVersion="3" />
    <!-- Ours. -->
    <add key="Our feed" value="https://example.test/v3/index.json" />
  </packageSources>
  <packageSourceCredentials>
    <Our_x0020_feed>
      <add key="Username" value="ada" />
      <add key="ClearTextPassword" value="open" />
    </Our_x0020_feed>
  </packageSourceCredentials>
  <config>
    <add key="globalPackagesFolder" value="D:\packages" />
  </config>
</configuration>
"#;

    struct Sample(PathBuf);

    impl Sample {
        fn new(name: &str) -> (Self, Places) {
            let dir = std::env::temp_dir().join(format!("ridercraft-sources-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for part in ["user", "solution", "machine"] {
                std::fs::create_dir_all(dir.join(part)).unwrap();
            }
            std::fs::write(dir.join("user/NuGet.Config"), USER).unwrap();
            let machine = r#"<configuration><packageSources><add key="Offline" value="C:\offline" /></packageSources></configuration>"#;
            std::fs::write(dir.join("machine/Offline.config"), machine).unwrap();
            let places = Places {
                solution: Some(dir.join("solution")),
                user: Some(dir.join("user/NuGet.Config")),
                machine: Some(dir.join("machine")),
            };
            (Self(dir), places)
        }

        fn user(&self) -> String {
            std::fs::read_to_string(self.0.join("user/NuGet.Config")).unwrap()
        }
    }

    impl Drop for Sample {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn told(places: &Places) -> Vec<String> {
        let (all, wrong) = read(places);
        assert!(wrong.is_empty(), "{wrong:?}");
        all.iter().map(|one| format!("{}{} {:?}", if one.on { "" } else { "-" }, one.name, one.scope)).collect()
    }

    fn one(places: &Places, name: &str) -> Source {
        read(places).0.into_iter().find(|one| one.name == name).unwrap()
    }

    #[test]
    fn sources_come_from_all_files() {
        let (sample, places) = Sample::new("read");
        assert_eq!(told(&places), ["Offline Machine", "nuget.org User", "Our feed User"]);
        let feed = one(&places, "Our feed");
        assert_eq!((feed.user.as_deref(), feed.bare), (Some("ada"), true));
        // The solution's file has the last word.
        let own = r#"<configuration><packageSources><clear /><add key="Local" value="packages" /></packageSources></configuration>"#;
        std::fs::write(sample.0.join("solution/nuget.config"), own).unwrap();
        assert_eq!(told(&places), ["Local Solution"]);
        std::fs::write(sample.0.join("solution/nuget.config"), "<configuration>").unwrap();
        let (all, wrong) = read(&places);
        assert_eq!((all.len(), wrong.len()), (3, 1));
    }

    #[test]
    fn sources_are_added_changed_and_removed() {
        let (sample, places) = Sample::new("change");
        add(&places, Scope::Solution, "A & B", "https://a.test/index.json?x=1&y=2", None).unwrap();
        let file = std::fs::read_to_string(sample.0.join("solution/nuget.config")).unwrap();
        assert_eq!(file, "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<configuration>\n  <packageSources>\n    \
            <add key=\"A &amp; B\" value=\"https://a.test/index.json?x=1&amp;y=2\" />\n  </packageSources>\n</configuration>\n");
        assert_eq!(one(&places, "A & B").url, "https://a.test/index.json?x=1&y=2");
        assert!(add(&places, Scope::User, "a & b", "x", None).unwrap_err().to_string().contains("already"));
        assert!(add(&places, Scope::User, " ", "x", None).is_err());

        // All else in the file stays.
        let feed = one(&places, "Our feed");
        edit(&places, &feed, "Feed 2", "https://two.test", None).unwrap();
        let new = USER.replace("Our feed", "Feed 2").replace("https://example.test/v3/index.json", "https://two.test");
        assert_eq!(sample.user(), new.replace("Our_x0020_feed", "Feed_x0020_2"));
        assert_eq!(one(&places, "Feed 2").user.as_deref(), Some("ada"));

        forget_login(&places, "feed 2").unwrap();
        assert_eq!(one(&places, "Feed 2").user, None);
        remove(&places, &one(&places, "Feed 2")).unwrap();
        let text = sample.user();
        assert!(!text.contains("Feed") && !text.contains("open") && text.contains("<!-- Ours. -->") && text.contains("globalPackagesFolder"));
        assert!(remove(&places, &one(&places, "Offline")).is_err());
        assert_eq!(told(&places), ["Offline Machine", "nuget.org User", "A & B Solution"]);
    }

    #[test]
    fn sources_are_turned_off_and_on() {
        let (sample, places) = Sample::new("turn");
        for name in ["nuget.org", "Offline"] {
            turn(&places, &one(&places, name), false).unwrap();
            assert!(!one(&places, name).on);
        }
        assert!(sample.user().contains(r#"<add key="Offline" value="true" />"#));
        for name in ["nuget.org", "Offline"] {
            turn(&places, &one(&places, name), true).unwrap();
            assert!(one(&places, name).on);
        }
        assert!(!sample.user().contains(r#"value="true""#));
    }

    #[test]
    fn passwords_are_not_written_as_they_are() {
        let (sample, places) = Sample::new("login");
        let login = |password: &str| Login { user: "ada".into(), password: password.into() };
        add(&places, Scope::User, "Token", "https://t.test", Some(&login("%FEED_TOKEN%"))).unwrap();
        let token = one(&places, "Token");
        assert_eq!((token.user.as_deref(), token.bare), (Some("ada"), false));
        let locked = edit(&places, &one(&places, "Our feed"), "Our feed", "https://t.test", Some(&login("s3cret")));
        assert_eq!(locked.is_ok(), cfg!(windows), "{locked:?}");
        assert!(!sample.user().contains("s3cret"));
        #[cfg(windows)]
        {
            assert!(!sample.user().contains("open") && !one(&places, "Our feed").bare);
            let locked = super::windows::protect(b"s3cret").unwrap();
            assert_eq!(super::windows::unprotect(&locked).unwrap(), b"s3cret");
            assert_eq!([&b"a"[..], b"ab", b"abc"].map(super::base64), ["YQ==", "YWI=", "YWJj"]);
        }
    }

    #[test]
    fn names_fit_in_elements() {
        for name in ["Our feed", "1st", "a_x_b", "ünter/ß"] {
            assert_eq!(decoded(&encoded(name)), name);
        }
        assert_eq!(encoded("Our feed"), "Our_x0020_feed");
    }

    #[test]
    fn caches_are_read() {
        let all = read_caches("http-cache: C:\\a b\\v3\ninfo : temp: /tmp/x\nSomething else: no\n");
        let cache = |name: &str, path: &str| Cache { name: name.into(), path: path.into(), size: None };
        assert_eq!(all, [cache("http-cache", "C:\\a b\\v3"), cache("temp", "/tmp/x")]);
        assert_eq!([999, 1_500, 2_340_000_000].map(bytes), ["999 bytes", "1.5 KB", "2.3 GB"]);
    }
}
