//! The ports of this Mac that lead to the machine.

use crate::engine::Engine;
use boxolotl_core::Result;
use boxolotl_core::ipc::PortState;
use boxolotl_core::model::{Forward, Nic};
use boxolotl_core::net::relay::{Find, Relay};
use std::sync::{Mutex, MutexGuard};
use uuid::Uuid;

/// One adapter that has forwarded ports, and its place in the machine.
pub struct Adapter<'a> {
    pub place: usize,
    pub nic: &'a Nic,
    pub find: Find,
}

enum Way {
    Closed,
    /// QEMU does it itself.
    Engine,
    Relay(Relay),
}

struct Entry {
    place: usize,
    nic: Uuid,
    rule: Forward,
    way: Way,
    problem: Option<String>,
}

#[derive(Default)]
pub struct Ports(Mutex<Vec<Entry>>);

impl Ports {
    fn list(&self) -> MutexGuard<'_, Vec<Entry>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Opens what is missing and closes what is no longer wanted. Returns what
    /// went wrong and is news.
    pub fn set(&self, wanted: &[Adapter], engine: &dyn Engine) -> Vec<String> {
        let mut list = self.list();
        // Closing comes first, because a rule may want the port of another one.
        list.retain_mut(|e| {
            let keep = wanted.iter().any(|a| a.nic.id == e.nic && a.nic.forwards.contains(&e.rule));
            if !keep && matches!(e.way, Way::Engine) {
                let _ = engine.forward(e.place, &e.rule, false);
            }
            keep
        });
        let mut news = Vec::new();
        for a in wanted {
            for rule in &a.nic.forwards {
                let i = list.iter().position(|e| e.nic == a.nic.id && e.rule == *rule).unwrap_or_else(|| {
                    let new = Entry { place: a.place, nic: a.nic.id, rule: rule.clone(), way: Way::Closed, problem: None };
                    list.push(new);
                    list.len() - 1
                });
                let e = &mut list[i];
                if !matches!(e.way, Way::Closed) {
                    continue;
                }
                match open(a, rule, engine) {
                    Ok(way) => (e.way, e.problem) = (way, None),
                    Err(why) => {
                        if e.problem.as_ref() != Some(&why.message) {
                            news.push(why.message.clone());
                        }
                        e.problem = Some(why.message);
                    }
                }
            }
        }
        news
    }

    pub fn status(&self) -> Vec<PortState> {
        let state = |e: &Entry| PortState {
            nic: e.nic,
            rule: e.rule.clone(),
            problem: match &e.way {
                // By now it may be better. The next visitor finds out.
                Way::Relay(r) => r.trouble().map(|t| format!("The last visit failed. {t}")),
                _ => e.problem.clone(),
            },
        };
        self.list().iter().map(state).collect()
    }
}

fn open(a: &Adapter, rule: &Forward, engine: &dyn Engine) -> Result<Way> {
    match engine.forward(a.place, rule, true) {
        Some(r) => r.map(|()| Way::Engine),
        None => {
            allow_many_connections();
            Relay::open(rule, a.find.clone()).map(Way::Relay)
        }
    }
}

/// macOS starts programs with room for 256 open files, and every connection
/// needs two.
fn allow_many_connections() {
    #[cfg(unix)]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            // SAFETY: both calls only use the structure, which is ours.
            unsafe {
                if libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut l) == 0 && l.rlim_cur < 4096 {
                    l.rlim_cur = l.rlim_max.min(4096);
                    libc::setrlimit(libc::RLIMIT_NOFILE, &raw const l);
                }
            }
        });
    }
}
