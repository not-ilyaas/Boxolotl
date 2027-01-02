//! Tells whether a newer Boxolotl is out. It asks GitHub for the list of versions
//! at most once a day, unless the user turned that off. The request says nothing
//! about this Mac or its machines. Nothing is downloaded or installed until the
//! user says so.

mod install;
pub use install::{Outcome, after, started};
use install::{Place, version_of};

use crate::about::{SOURCE, about};
use crate::disk::Progress;
use crate::events::{self, Level};
use crate::store::{Paths, write_json};
use crate::{Error, Result, now_ms, web};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// A version without it is still being published.
const PACKAGE: &str = "Boxolotl-mac.tar.gz";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Update {
    /// The version's name on GitHub.
    pub tag: String,
    /// The same for people.
    pub version: String,
    pub notes: String,
    pub url: String,
    /// Of the file to install. GitHub works it out by itself.
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Known {
    checked_ms: u64,
    /// Whether that was also for beta versions.
    beta: Option<bool>,
    newest: Option<Update>,
    /// The user closed the message about this one.
    hidden: Option<String>,
    outcome: Option<Outcome>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Answer {
    pub update: Option<Update>,
    pub hidden: bool,
    /// Boxolotl can install it by itself.
    pub install: bool,
    /// It did so already, and only has to start again.
    pub ready: bool,
    /// How the last update went. Said once.
    pub outcome: Option<Outcome>,
}

/// The parts of a version, and the number of a test before it.
type Number = (u32, u32, u32, u32);
/// The finished version comes after all of its tests.
const FINISHED: u32 = u32::MAX;

/// Reads `v0.2.0` and `v0.2.0-test.30`, and nothing else.
fn number(tag: &str) -> Option<Number> {
    let digits = |s: &str| s.parse::<u32>().ok().filter(|n| n.to_string() == s);
    let (version, test) = match tag.strip_prefix('v')?.split_once("-test.") {
        Some((v, t)) => (v, digits(t).filter(|t| *t != FINISHED)?),
        None => (tag.strip_prefix('v')?, FINISHED),
    };
    let mut parts = version.split('.').map(digits);
    let n = (parts.next()??, parts.next()??, parts.next()??, test);
    parts.next().is_none().then_some(n)
}

fn mine() -> Number {
    let a = about();
    let (x, y, z, _) = number(&format!("v{}", a.version)).unwrap_or_default();
    (x, y, z, a.test.unwrap_or(FINISHED))
}

fn update(tag: &str, notes: &str, sum: Option<&str>) -> Option<Update> {
    let hex = |s: &&str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    Some(Update {
        tag: tag.to_owned(),
        version: version_of(tag)?,
        notes: notes.replace('\r', "").trim().chars().take(20_000).collect(),
        // Not the address in the list, so that nobody can send people elsewhere.
        url: format!("https://{SOURCE}/releases/tag/{tag}"),
        sha256: sum.and_then(|s| s.strip_prefix("sha256:")).filter(hex).map(str::to_lowercase),
    })
}

/// Whether beta versions are offered, too. That is the user's choice.
pub fn beta(paths: &Paths) -> Result<bool> {
    wants_beta(paths, mine())
}

fn wants_beta(paths: &Paths, mine: Number) -> Result<bool> {
    Ok(paths.settings()?.beta_updates.unwrap_or(mine.3 != FINISHED))
}

/// Whether a version is worth telling. Nobody is sent back to an older one.
fn fits(n: Number, mine: Number, beta: bool) -> bool {
    n > mine && (beta || n.3 == FINISHED)
}

/// The newest version in GitHub's list that is newer than ours.
fn newest(list: &str, mine: Number, beta: bool) -> Result<Option<Update>> {
    let all: Vec<Value> =
        serde_json::from_str(list).map_err(|_| Error::new("download", "GitHub sent something unexpected. Try again later."))?;
    let good = |r: &&Value| r["draft"] != true && (r["prerelease"] != true || beta);
    let found = all.iter().filter(good).filter_map(|r| {
        let file = r["assets"].as_array()?.iter().find(|a| a["name"] == PACKAGE && a["state"] == "uploaded")?;
        let tag = r["tag_name"].as_str()?;
        let n = number(tag).filter(|n| fits(*n, mine, beta))?;
        Some((n, update(tag, r["body"].as_str().unwrap_or(""), file["digest"].as_str())?))
    });
    Ok(found.max_by_key(|(n, _)| *n).map(|(_, u)| u))
}

/// Where the list is. The preview must not ask for it, only for a list of its own.
fn address() -> Option<String> {
    if cfg!(target_os = "macos") && std::env::var_os("BOXOLOTL_PREVIEW").is_none() {
        let name = SOURCE.trim_start_matches("github.com/");
        // The most it gives at once: the list does not start with the newest.
        return Some(format!("https://api.github.com/repos/{name}/releases?per_page=100"));
    }
    std::env::var("BOXOLOTL_RELEASES").ok()
}

/// The file of a version. That of the preview is next to its list.
fn package(tag: &str) -> Option<String> {
    let list = address()?;
    if list.starts_with("https://api.github.com/") {
        return Some(format!("https://{SOURCE}/releases/download/{tag}/{PACKAGE}"));
    }
    Some(format!("{}/{PACKAGE}", list.rsplit_once('/')?.0))
}

/// `now`: the user wants to know, so it asks in any case and says what is wrong.
pub fn check(paths: &Paths, now: bool) -> Result<Answer> {
    let mut a = look(paths, now, mine(), now_ms(), || {
        let from = address().ok_or_else(|| Error::unsupported("The preview does not look for new versions."))?;
        web::text(&from).map_err(|e| Error::new("download", format!("Boxolotl could not look for new versions. {}", e.message)))
    })?;
    if let (Some(u), Ok(place)) = (&a.update, Place::here()) {
        a.install = u.sha256.is_some();
        a.ready = place.ready().as_ref() == Some(&u.tag);
    }
    // Only the window asks by itself, and only it should be told.
    if !now && known(paths).outcome.is_some() {
        change(paths, |k| a.outcome = k.outcome.take())?;
    }
    Ok(a)
}

fn known(paths: &Paths) -> Known {
    let text = std::fs::read(paths.updates_file()).unwrap_or_default();
    serde_json::from_slice(&text).unwrap_or_default()
}

fn change(paths: &Paths, f: impl FnOnce(&mut Known)) -> Result<()> {
    let _l = paths.lock()?;
    let mut k = known(paths);
    f(&mut k);
    write_json(&paths.updates_file(), &k)
}

/// The version that was found last, if it is this one and can be installed.
pub fn wanted(paths: &Paths, tag: &str) -> Result<Update> {
    Place::here()?;
    let beta = beta(paths)?;
    known(paths)
        .newest
        .filter(|u| u.tag == tag && u.sha256.is_some() && number(tag).is_some_and(|n| fits(n, mine(), beta)))
        .ok_or_else(|| Error::state("Look for new versions again first."))
}

/// Whether this program is the window. The command must not update under it.
fn alone(place: &Place) -> Result<bool> {
    let window = std::env::current_exe()?.file_name().is_some_and(|n| n == "boxolotl-app");
    if !window && place.is_open() {
        return Err(Error::state("Boxolotl is open. Quit it first, or update it there."));
    }
    Ok(window)
}

/// Loads a version and tries it, without changing the one that is installed.
pub fn prepare(paths: &Paths, u: &Update, p: &mut Progress) -> Result<()> {
    let from = package(&u.tag).ok_or_else(|| Error::unsupported("The preview does not install new versions."))?;
    let place = Place::here()?;
    alone(&place)?;
    place.prepare(paths, u, &from, p)
}

/// Puts the prepared version in place. The window has to close when this is done.
pub fn finish(paths: &Paths, tag: &str) -> Result<()> {
    let place = Place::here()?;
    let window = alone(&place)?;
    place.finish(paths, tag, window)?;
    if window { Ok(()) } else { remember(paths, tag, true) }
}

fn remember(paths: &Paths, tag: &str, worked: bool) -> Result<()> {
    let version = version_of(tag).ok_or_else(|| Error::invalid("That is not a version."))?;
    let (level, text) = if worked {
        (Level::Info, format!("Boxolotl was updated to {version}."))
    } else {
        (Level::Warning, format!("Boxolotl {version} did not open, so the version before it is back."))
    };
    events::append(&paths.events(), level, None, text);
    change(paths, |k| {
        k.outcome = Some(Outcome { version, worked });
        if !worked {
            k.hidden = Some(tag.to_owned());
        }
    })
}

fn look(paths: &Paths, now: bool, mine: Number, time: u64, list: impl FnOnce() -> Result<String>) -> Result<Answer> {
    let (wanted, beta) = (paths.settings()?.check_updates, wants_beta(paths, mine)?);
    let mut known = known(paths);
    // After another choice, the last answer says too little.
    let old = known.checked_ms > time || time - known.checked_ms >= DAY_MS || known.beta != Some(beta);
    if now || (wanted && old) {
        match list().and_then(|l| newest(&l, mine, beta)) {
            Ok(n) => {
                change(paths, |k| (k.checked_ms, k.beta, k.newest) = (time, Some(beta), n.clone()))?;
                known.newest = n;
            }
            Err(e) if now => return Err(e),
            // Without internet, for example. The window asks again in an hour.
            Err(_) => {}
        }
    }
    // It may have been installed since, or the choice is another one now.
    let update = known.newest.filter(|u| (wanted || now) && number(&u.tag).is_some_and(|n| fits(n, mine, beta)));
    let hidden = update.as_ref().is_some_and(|u| known.hidden.as_ref() == Some(&u.tag));
    Ok(Answer { update, hidden, ..Answer::default() })
}

/// Does not mention this version again by itself.
pub fn hide(paths: &Paths, tag: &str) -> Result<()> {
    number(tag).ok_or_else(|| Error::invalid("That is not a version."))?;
    change(paths, |k| k.hidden = Some(tag.to_owned()))
}

/// Shows the version's page in the browser.
pub fn open(tag: &str) -> Result<()> {
    let u = update(tag, "", None).ok_or_else(|| Error::invalid("That is not a version."))?;
    if !cfg!(target_os = "macos") {
        return Err(Error::unsupported(format!("Open {} in a browser.", u.url)));
    }
    let ok = std::process::Command::new("/usr/bin/open").arg(&u.url).status().is_ok_and(|s| s.success());
    if ok { Ok(()) } else { Err(Error::new("open", format!("The browser did not open. The address is {}", u.url))) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TEST_30: Number = (0, 1, 0, 30);
    const DONE: Number = (0, 1, 0, FINISHED);

    fn release(tag: &str) -> Value {
        json!({
            "tag_name": tag, "draft": false, "prerelease": tag.contains('-'), "body": "- **New:** things\r\n",
            "html_url": "https://example.org/elsewhere", "assets": [{"name": PACKAGE, "state": "uploaded"}],
        })
    }
    /// What somebody hears who never chose between release and beta.
    fn tag(list: &[Value], mine: Number) -> Option<String> {
        newest(&json!(list).to_string(), mine, mine.3 != FINISHED).unwrap().map(|u| u.tag)
    }

    #[test]
    fn versions_are_read_strictly() {
        assert_eq!(number("v0.1.0-test.30"), Some(TEST_30));
        assert_eq!(number("v0.1.0"), Some(DONE));
        assert!(number("v0.1.0-test.9") < number("v0.1.0-test.30") && Some(TEST_30) < number("v0.1.0"));
        assert!(number("v0.1.0") < number("v0.1.1-test.1") && number("v0.9.0") < number("v0.10.0"));
        for bad in ["", "v", "0.1.0", "v1.2", "v1.2.3.4", "v1.2.x", "v01.2.3", "v1.2.3-beta", "v1.2.3-test.", "v1.2.3/../x", "v+1.2.3"] {
            assert_eq!(number(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_newest_version_that_fits_is_offered() {
        let all = ["v0.1.0-test.31", "v0.1.0-test.32", "v0.1.0-test.4", "latest"].map(release);
        assert_eq!(tag(&all, TEST_30).unwrap(), "v0.1.0-test.32");
        // Whoever has a finished version hears nothing of tests.
        assert_eq!(tag(&all, (0, 0, 9, FINISHED)), None);
        let done = [release("v0.1.0"), release("v0.1.0-test.40")];
        assert_eq!(tag(&done, TEST_30).unwrap(), "v0.1.0");
        assert_eq!(tag(&done, DONE), None);
        for (key, value) in [("draft", json!(true)), ("assets", json!([])), ("assets", json!([{"name": PACKAGE, "state": "new"}]))] {
            let mut r = release("v0.2.0");
            r[key] = value;
            assert_eq!(tag(&[r], TEST_30), None, "{key}");
        }
        assert!(newest("<html>", DONE, false).is_err());
        let u = newest(&json!([release("v0.1.0-test.31")]).to_string(), TEST_30, true).unwrap().unwrap();
        assert_eq!((u.version.as_str(), u.notes.as_str()), ("0.1.0 beta 31", "- **New:** things"));
        assert_eq!(u.url, "https://github.com/not-ilyaas/Boxolotl/releases/tag/v0.1.0-test.31");
    }

    #[test]
    fn release_or_beta_is_the_users_choice() {
        let root = std::env::temp_dir().join(format!("boxolotl-channel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths::at(root.clone());
        paths.ensure().unwrap();
        let asked = std::cell::Cell::new(0);
        let list = || {
            asked.set(asked.get() + 1);
            Ok(json!(["v0.1.1", "v0.2.0-test.2", "v0.2.0-test.1", "v0.1.0"].map(release)).to_string())
        };
        let offline = || Err(Error::new("download", "no internet"));
        let time = 5 * DAY_MS;
        let heard = |mine: Number| look(&paths, false, mine, time, list).unwrap().update.map(|u| u.tag);
        let choose = |beta: bool| {
            let mut s = paths.settings().unwrap();
            s.beta_updates = Some(beta);
            write_json(&paths.settings_file(), &s).unwrap();
        };

        assert_eq!((heard(DONE).as_deref(), asked.get()), (Some("v0.1.1"), 1));
        // It does not wait for the next day, but it does not ask every time either.
        choose(true);
        assert_eq!((heard(DONE).as_deref(), asked.get()), (Some("v0.2.0-test.2"), 2));
        assert_eq!((heard(DONE).as_deref(), asked.get()), (Some("v0.2.0-test.2"), 2));
        // The beta that it knows is gone at once, also without internet.
        choose(false);
        assert!(look(&paths, false, DONE, time, offline).unwrap().update.is_none());
        assert_eq!((heard(DONE).as_deref(), asked.get()), (Some("v0.1.1"), 3));
        // Whoever has a beta keeps it until a newer version is finished.
        assert_eq!(heard((0, 2, 0, 1)), None);
        assert_eq!(heard((0, 1, 1, 3)).as_deref(), Some("v0.1.1"));
        choose(true);
        assert_eq!(heard((0, 2, 0, 1)).as_deref(), Some("v0.2.0-test.2"));
        // A finished version is for everybody.
        let both = json!(["v0.2.0", "v0.2.0-test.2"].map(release)).to_string();
        assert_eq!(newest(&both, (0, 2, 0, 1), true).unwrap().unwrap().tag, "v0.2.0");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn it_asks_once_a_day_and_only_when_allowed() {
        let root = std::env::temp_dir().join(format!("boxolotl-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths::at(root.clone());
        paths.ensure().unwrap();
        let asked = std::cell::Cell::new(0);
        let list = || {
            asked.set(asked.get() + 1);
            Ok(json!([release("v0.1.0-test.31")]).to_string())
        };
        let offline = || Err(Error::new("download", "no internet"));
        let at = |time: u64| look(&paths, false, TEST_30, time, list).unwrap();

        // Without internet it says nothing, and tries again the next time.
        assert!(look(&paths, false, TEST_30, 5 * DAY_MS, offline).unwrap().update.is_none());
        assert_eq!(look(&paths, true, TEST_30, 5 * DAY_MS, offline).unwrap_err().message, "no internet");
        assert_eq!(at(5 * DAY_MS).update.unwrap().tag, "v0.1.0-test.31");
        assert!(at(6 * DAY_MS - 1).update.is_some() && asked.get() == 1);
        assert!(at(6 * DAY_MS).update.is_some() && asked.get() == 2);
        // Somebody set the clock back.
        assert!(at(DAY_MS).update.is_some() && asked.get() == 3);

        hide(&paths, "v0.1.0-test.31").unwrap();
        assert!(at(3 * DAY_MS).hidden && asked.get() == 4);
        assert!(hide(&paths, "../x").is_err());
        // After the installation there is nothing to say.
        assert!(look(&paths, false, (0, 1, 0, 31), 3 * DAY_MS, list).unwrap().update.is_none());

        let mut s = paths.settings().unwrap();
        s.check_updates = false;
        write_json(&paths.settings_file(), &s).unwrap();
        assert!(at(9 * DAY_MS).update.is_none() && asked.get() == 4);
        assert!(look(&paths, true, TEST_30, 9 * DAY_MS, list).unwrap().update.is_some() && asked.get() == 5);
        std::fs::remove_dir_all(root).unwrap();
    }
}
