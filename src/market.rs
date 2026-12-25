//! The marketplace: a list of plugins at a URL that the user gives, and how
//! one of them comes from there. `docs/plugins.md` describes the list.

use std::{
    cmp::Ordering,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::{Context as _, Result, ensure};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use url::Url;

use crate::{
    debug::tool,
    dotnet,
    plugins::{API, Plugin},
};

/// How many seconds an answer may take in all.
const PATIENCE: &str = "120";
/// How long a list, a package and what is in one may be.
const LIST: u64 = 8 << 20;
const PACKAGE: u64 = 128 << 20;
const UNPACKED: u64 = 512 << 20;
const FILES: usize = 10_000;

#[derive(Deserialize)]
struct Index {
    plugins: Vec<serde_json::Value>,
}

/// A plugin that can be installed.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Offer {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    /// The zip file. In the list it can start at the list's own URL.
    pub download: String,
    /// The SHA-256 of that file, in hexadecimal digits.
    pub sha256: String,
    /// The version of what is said between a plugin and this program.
    pub api: Option<u32>,
}

impl Offer {
    pub fn title(&self) -> &str {
        if self.name.trim().is_empty() { &self.id } else { &self.name }
    }

    pub fn matches(&self, text: &str) -> bool {
        let all = [&self.id, &self.name, &self.description, &self.author].map(|one| one.to_lowercase());
        text.to_lowercase().split_whitespace().all(|word| all.iter().any(|one| one.contains(word)))
    }

    /// Whether it is later than the one that is installed.
    pub fn updates(&self, plugin: &Plugin) -> bool {
        plugin.id == self.id && compare(&self.version, &plugin.version) == Ordering::Greater
    }
}

/// Compares versions like `1.10.0` and `2.0-beta.1`.
pub fn compare(a: &str, b: &str) -> Ordering {
    fn split(version: &str) -> (Vec<u64>, Option<&str>) {
        let version = version.trim().trim_start_matches(['v', 'V']);
        let version = version.split('+').next().unwrap_or_default();
        let (numbers, early) = version.split_once('-').map_or((version, None), |(numbers, early)| (numbers, Some(early)));
        let mut numbers: Vec<_> = numbers.split('.').map(|number| number.parse().unwrap_or(0)).collect();
        while numbers.last() == Some(&0) {
            numbers.pop();
        }
        (numbers, early)
    }
    let ((a, early_a), (b, early_b)) = (split(a), split(b));
    a.cmp(&b).then_with(|| match (early_a, early_b) {
        (None, None) => Ordering::Equal,
        (None, _) => Ordering::Greater,
        (_, None) => Ordering::Less,
        (Some(a), Some(b)) => {
            let part = |text: &str| text.split('.').map(|one| (one.parse::<u64>().unwrap_or(u64::MAX), one.to_string())).collect::<Vec<_>>();
            part(a).cmp(&part(b))
        }
    })
}

/// Reads the list. Entries that are wrong are left out, and counted.
pub fn read(text: &str, from: &Url) -> Result<(Vec<Offer>, usize)> {
    let index: Index = serde_json::from_str(text.trim_start_matches('\u{feff}')).context("that is no list of plugins")?;
    let all = index.plugins.len();
    let usable = |offer: serde_json::Value| -> Option<Offer> {
        let mut offer: Offer = serde_json::from_value(offer).ok()?;
        let digits = offer.sha256.len() == 64 && offer.sha256.chars().all(|c| c.is_ascii_hexdigit());
        if offer.id.is_empty() || offer.version.is_empty() || offer.download.is_empty() || !digits {
            return None;
        }
        offer.download = from.join(&offer.download).ok()?.into();
        address(&offer.download).ok()?;
        Some(offer)
    };
    let mut offers: Vec<_> = index.plugins.into_iter().filter_map(usable).collect();
    let wrong = all - offers.len();
    offers.retain(|offer| offer.api.unwrap_or(API) <= API);
    // Only the latest of each.
    offers.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| compare(&b.version, &a.version)));
    offers.dedup_by(|later, first| later.id == first.id);
    offers.sort_by_key(|offer| offer.title().to_lowercase());
    Ok((offers, wrong))
}

/// A URL that nobody on the way can change: encrypted, or on this machine.
pub fn address(text: &str) -> Result<Url> {
    let url = Url::parse(text.trim()).with_context(|| format!("“{text}” is no URL"))?;
    let here = match url.host() {
        Some(url::Host::Domain(name)) => name == "localhost",
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    };
    ensure!(url.scheme() == "https" || url.scheme() == "http" && here, "“{text}” does not start with https://");
    Ok(url)
}

/// Fetches the list.
pub fn list(from: &str) -> Result<(Vec<Offer>, usize)> {
    let from = address(from)?;
    let text = String::from_utf8(get(&from, LIST)?).context("that is no list of plugins")?;
    read(&text, &from)
}

fn get(from: &Url, limit: u64) -> Result<Vec<u8>> {
    let mut curl = tool("curl");
    // First of all, without the user's own options.
    curl.args(["-q", "-fsSLg", "--max-time", PATIENCE, "--connect-timeout", "20"]);
    // Plain ones are only for this machine, and must not lead elsewhere.
    curl.args(match from.scheme() {
        "https" => ["--proto", "=https", "--max-redirs", "5"],
        _ => ["--noproxy", "*", "--max-redirs", "0"],
    });
    curl.args(["--max-filesize", &limit.to_string(), "--url", from.as_str()]);
    curl.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = dotnet::hidden(&mut curl).spawn().context("starting curl")?;
    let mut data = Vec::new();
    // Older ones do not mind the limit if nobody says how long the answer is.
    let output = child.stdout.take().context("no output")?;
    let read = output.take(limit + 1).read_to_end(&mut data);
    let done = child.wait_with_output()?;
    ensure!(data.len() as u64 <= limit, "fetching {from}: it is too large");
    ensure!(done.status.success(), "fetching {from}: {}", String::from_utf8_lossy(&done.stderr).trim());
    read?;
    Ok(data)
}

/// A folder that goes away with this.
#[derive(Debug)]
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A plugin that was fetched, checked and unpacked, but not installed. Its
/// files go away with this.
#[derive(Debug)]
pub struct Fetched {
    pub plugin: Plugin,
    _folder: Folder,
}

impl Fetched {
    pub fn folder(&self) -> &Path {
        &self.plugin.folder
    }
}


/// Fetches a plugin, and lets it through only if it is what the list says.
pub fn fetch(offer: &Offer) -> Result<Fetched> {
    let package = get(&address(&offer.download)?, PACKAGE)?;
    check(&package, &offer.sha256)?;
    // From here on it is deleted, whatever happens.
    let folder = Folder(fresh()?);
    unpack(&package, &folder.0)?;
    let plugin = Plugin::read(&root(&folder.0))?;
    let Plugin { id, version, .. } = &plugin;
    ensure!(*id == offer.id, "the list calls it {}, but it is {id}", offer.id);
    ensure!(*version == offer.version, "the list says version {}, but it is {version}", offer.version);
    Ok(Fetched { plugin, _folder: folder })
}

fn check(package: &[u8], wanted: &str) -> Result<()> {
    let found: String = Sha256::digest(package).iter().map(|byte| format!("{byte:02x}")).collect();
    ensure!(
        found.eq_ignore_ascii_case(wanted),
        "its checksum is not the one in the list, so it was damaged or changed on the way. Nothing was installed"
    );
    Ok(())
}

/// A new folder of its own for each, that no one else could have made.
fn fresh() -> Result<PathBuf> {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let next = || NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    loop {
        let folder = std::env::temp_dir().join(format!("ridercraft-plugin-{}-{}", std::process::id(), next()));
        match std::fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).with_context(|| format!("making {}", folder.display())),
        }
    }
}

/// Unpacks a zip file, but nothing that would end up outside of the folder.
pub fn unpack(package: &[u8], to: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(Cursor::new(package)).context("it is no zip file")?;
    ensure!(zip.len() <= FILES, "it has too many files");
    let mut left = UNPACKED;
    for at in 0..zip.len() {
        let mut file = zip.by_index(at).context("the zip file is damaged")?;
        let place = file.enclosed_name().with_context(|| format!("“{}” would leave its folder", file.name()))?;
        ensure!(!file.is_symlink(), "“{}” is a link", file.name());
        let place = to.join(place);
        if file.is_dir() {
            std::fs::create_dir_all(&place)?;
            continue;
        }
        if let Some(dir) = place.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut out = std::fs::File::create_new(&place).with_context(|| format!("writing {}", place.display()))?;
        // What the file says about its size is not to be trusted.
        let written = std::io::copy(&mut file.by_ref().take(left + 1), &mut out).context("the zip file is damaged")?;
        left = left.checked_sub(written).context("it is too large")?;
        #[cfg(unix)]
        if let Some(mode) = file.unix_mode().filter(|mode| mode & 0o111 != 0) {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&place, std::fs::Permissions::from_mode(mode & 0o755))?;
        }
    }
    Ok(())
}

/// The plugin's folder: many zip files have everything in a folder of its own.
fn root(folder: &Path) -> PathBuf {
    if !folder.join("plugin.json").exists() {
        let mut inside = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path());
        if let (Some(only), None) = (inside.next(), inside.next())
            && only.is_dir()
        {
            return only;
        }
    }
    folder.to_path_buf()
}

/// What tests fetch from: a server on this machine, and zip files.
#[cfg(test)]
pub mod fake {
    use std::{
        io::{Cursor, Read, Write},
        net::TcpListener,
    };

    use sha2::{Digest as _, Sha256};

    /// Answers with what each path has, and returns its URL.
    pub fn serve(files: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut asked = Vec::new();
                let mut part = [0; 1024];
                while !asked.windows(4).any(|end| end == b"\r\n\r\n") {
                    match stream.read(&mut part) {
                        Ok(count @ 1..) => asked.extend(&part[..count]),
                        _ => break,
                    }
                }
                let asked = String::from_utf8_lossy(&asked).into_owned();
                let path = asked.split(' ').nth(1).unwrap_or_default().trim_start_matches('/');
                let found = files.iter().find(|(name, _)| *name == path);
                let (status, body) = found.map_or(("404 Not Found", &b""[..]), |(_, body)| ("200 OK", body));
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(body));
            }
        });
        url
    }

    pub fn pack(files: &[(&str, &str)]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, text) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    pub fn checksum(package: &[u8]) -> String {
        Sha256::digest(package).iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering::{Equal, Greater, Less};

    use serde_json::json;
    use url::Url;

    use super::{Offer, address, compare, fake, fetch, list, read, unpack};

    #[test]
    fn versions_have_an_order() {
        let all = [("1.10", "1.9", Greater), ("1.0", "1", Equal), ("v2.0.0", "2.0.0+7", Equal), ("1.0-beta.2", "1.0", Less)];
        for (a, b, order) in all.into_iter().chain([("1.0-beta.10", "1.0-beta.2", Greater), ("0.9", "1.0-a", Less)]) {
            assert_eq!(compare(a, b), order, "{a} {b}");
        }
    }

    #[test]
    fn a_list_is_read() {
        let sum = "0".repeat(64);
        let offer = |id: &str, version: &str, download: &str| json!({ "id": id, "name": id, "version": version, "download": download, "sha256": sum });
        let mut future = offer("future", "1", "f.zip");
        future["api"] = json!(99);
        let text = json!({ "plugins": [
            offer("b", "1.9", "b-9.zip"), offer("b", "1.10", "b-10.zip"), offer("a", "1", "https://other.test/a.zip"), future,
            offer("plain", "1", "http://other.test/p.zip"), { "id": "none", "version": "1", "download": "x.zip" }, 7,
        ]});
        let (offers, wrong) = read(&text.to_string(), &Url::parse("https://market.test/v1/index.json").unwrap()).unwrap();
        let told: Vec<_> = offers.iter().map(|one| (one.id.as_str(), one.download.as_str())).collect();
        assert_eq!(told, [("a", "https://other.test/a.zip"), ("b", "https://market.test/v1/b-10.zip")]);
        assert_eq!(wrong, 3);
        assert!(offers[0].matches("A") && !offers[0].matches("a zebra"));
    }

    #[test]
    fn addresses_are_safe() {
        for good in ["https://a.test/i.json", "http://127.0.0.1:8080/i.json", "http://localhost/i.json", "http://[::1]/"] {
            assert!(address(good).is_ok(), "{good}");
        }
        for bad in ["http://a.test/i.json", "file:///i.json", "i.json", "", "http://localhost.a.test/"] {
            assert!(address(bad).is_err(), "{bad}");
        }
    }

    fn manifest(id: &str) -> String {
        json!({ "id": id, "version": "1.2", "run": ["none"] }).to_string()
    }

    #[test]
    fn only_what_the_list_says_is_let_through() {
        let good = fake::pack(&[("helper-1.2/plugin.json", &manifest("helper")), ("helper-1.2/bin/run.txt", "x")]);
        let sum = fake::checksum(&good);
        let entry = |id: &str, sum: &str, file: &str| json!({ "id": id, "version": "1.2", "download": file, "sha256": sum });
        let index = json!({ "plugins": [
            entry("helper", &sum, "good.zip"), entry("changed", &sum, "changed.zip"),
            entry("other", &sum, "good.zip"), entry("gone", &sum, "gone.zip"),
        ]});
        let changed = fake::pack(&[("plugin.json", &manifest("changed"))]);
        let files = vec![("index.json", index.to_string().into_bytes()), ("good.zip", good), ("changed.zip", changed)];
        let url = fake::serve(files);
        let (offers, _) = list(&format!("{url}index.json")).unwrap();
        let get = |id: &str| fetch(offers.iter().find(|one| one.id == id).unwrap());

        let fetched = get("helper").unwrap();
        let folder = fetched.folder().to_path_buf();
        assert_eq!((fetched.plugin.id.as_str(), folder.join("bin/run.txt").is_file()), ("helper", true));
        drop(fetched);
        assert!(!folder.exists());

        for (id, why) in [("changed", "checksum"), ("other", "but it is helper"), ("gone", "404")] {
            let error = format!("{:#}", get(id).unwrap_err());
            assert!(error.contains(why), "{error}");
        }
        assert!(list(&url).is_err());
    }

    #[test]
    fn nothing_is_unpacked_elsewhere() {
        let dir = super::fresh().unwrap();
        for name in ["../out.txt", "a/../../out.txt"] {
            let error = unpack(&fake::pack(&[(name, "x")]), &dir).unwrap_err().to_string();
            assert!(error.contains("leave its folder"), "{error}");
        }
        assert!(unpack(b"no zip", &dir).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_later_version_is_an_update() {
        let folder = super::fresh().unwrap();
        std::fs::write(folder.join("plugin.json"), manifest("helper")).unwrap();
        let plugin = crate::plugins::Plugin::read(&folder).unwrap();
        let offer = |id: &str, version: &str| Offer { id: id.into(), version: version.into(), ..Offer::default() };
        assert!(offer("helper", "1.10").updates(&plugin));
        assert!(!offer("helper", "1.2.0").updates(&plugin) && !offer("else", "2").updates(&plugin));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
