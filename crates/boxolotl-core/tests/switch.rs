//! Runs a real switch with real sockets, and a made-up network outside.
#![cfg(unix)]

use boxolotl_core::model::{PortPolicy, Switch, SwitchKind};
use boxolotl_core::net::daemon::{Inlet, Port, Uplink, plug, serve};
use boxolotl_core::store::Paths;
use boxolotl_core::{Error, Result};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;
use uuid::Uuid;

struct Outside(Sender<Vec<u8>>);
impl Uplink for Outside {
    fn send(&self, frame: &[u8]) {
        let _ = self.0.send(frame.to_vec());
    }
}

struct Net {
    paths: Paths,
    switch: Switch,
}
impl Drop for Net {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.paths.root());
    }
}

impl Net {
    fn start(connect: impl FnOnce(Inlet) -> Result<Option<Box<dyn Uplink>>> + Send + 'static) -> Self {
        // Short, because a socket's path has room for about 100 letters.
        let id = Uuid::new_v4();
        let paths = Paths::at(std::env::temp_dir().join(format!("bx-{}", &id.simple().to_string()[..8])));
        paths.ensure().unwrap();
        let switch = Switch { id, name: "Test".into(), notes: String::new(), kind: SwitchKind::Private, interface: None };
        let (p, s) = (paths.clone(), switch.clone());
        std::thread::spawn(move || serve(&p, &s, connect).unwrap());
        // `plug` would start a switch of its own if this one is not there yet.
        let socket = paths.run_dir().join(format!("c-{}.sock", &id.simple().to_string()[..12]));
        while !socket.exists() {
            std::thread::sleep(Duration::from_millis(5));
        }
        Self { paths, switch }
    }
    fn plug(&self, last: u8, policy: &PortPolicy) -> Result<Port> {
        let p = plug(&self.paths, Path::new("/nonexistent"), &self.switch, Uuid::new_v4(), &format!("02:00:00:00:00:{last:02x}"), policy)?;
        p.socket.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        Ok(p)
    }
}

fn frame(to: u8, from: u8, text: &str) -> Vec<u8> {
    let mac = |last| if last == 0xff { [0xff; 6] } else { [2, 0, 0, 0, 0, last] };
    let mut f = [&mac(to)[..], &mac(from), &[0x88, 0xb5], text.as_bytes()].concat();
    f.resize(60, 0);
    f
}
fn get(p: &Port) -> Option<Vec<u8>> {
    let mut b = [0; 2000];
    p.socket.recv(&mut b).ok().map(|n| b[..n].to_vec())
}
fn vlan(n: u16) -> PortPolicy {
    PortPolicy { vlan: Some(n), ..PortPolicy::default() }
}

#[test]
fn machines_reach_each_other_and_the_outside() {
    let (to_us, outside): (_, Receiver<Vec<u8>>) = channel();
    let (give, take) = channel();
    let net = Net::start(move |inlet| {
        give.send(inlet).unwrap();
        Ok(Some(Box::new(Outside(to_us))))
    });
    let inlet = take.recv().unwrap();
    let a = net.plug(1, &vlan(7)).unwrap();
    let b = net.plug(2, &vlan(7)).unwrap();
    let c = net.plug(3, &PortPolicy::default()).unwrap();

    let hello = frame(0xff, 1, "hello");
    a.socket.send(&hello).unwrap();
    assert_eq!(get(&b).unwrap(), hello);
    assert_eq!(get(&c), None, "another VLAN");
    let out = outside.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!((&out[12..16], &out[16..], out.len()), (&[0x81, 0, 0, 7][..], &hello[12..], 64));

    // The answer comes back with a tag, which the machine never sees.
    let answer = frame(1, 9, "answer");
    inlet.receive(&[&answer[..12], &[0x81, 0, 0, 7], &answer[12..]].concat());
    assert_eq!(get(&a).unwrap(), answer);
    assert_eq!(get(&b), None, "not for this one");
    inlet.receive(&frame(0xff, 9, "plain"));
    assert_eq!(get(&c).unwrap(), frame(0xff, 9, "plain"));

    // New rules count at once.
    a.set_policy(&PortPolicy::default()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    a.socket.send(&frame(0xff, 1, "moved")).unwrap();
    assert_eq!(get(&c).unwrap(), frame(0xff, 1, "moved"));
    assert_eq!(get(&b), None);
    assert_eq!(outside.recv_timeout(Duration::from_secs(1)).unwrap(), frame(0xff, 1, "moved"));

    // An unplugged adapter is gone.
    drop(c);
    std::thread::sleep(Duration::from_millis(100));
    a.socket.send(&frame(3, 1, "anybody?")).unwrap();
    assert_eq!(outside.recv_timeout(Duration::from_secs(1)).unwrap(), frame(3, 1, "anybody?"));
}

/// Two machines that talk, one is moved to a VLAN, then the other follows.
#[test]
fn a_vlan_separates_two_machines_until_both_are_in_it() {
    let net = Net::start(|_| Ok(None));
    let a = net.plug(1, &PortPolicy::default()).unwrap();
    let b = net.plug(2, &PortPolicy::default()).unwrap();
    let talk = |text: &str| {
        // First a question to everyone, then an answer to the one who asked.
        a.socket.send(&frame(0xff, 1, text)).unwrap();
        if get(&b).is_none() {
            return false;
        }
        b.socket.send(&frame(1, 2, text)).unwrap();
        get(&a).is_some()
    };
    let rules = |p: &Port, policy: PortPolicy| {
        p.set_policy(&policy).unwrap();
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(talk("no VLAN"));
    rules(&a, vlan(10));
    assert!(!talk("only one in VLAN 10"));
    rules(&b, vlan(10));
    assert!(talk("both in VLAN 10"));
    rules(&a, PortPolicy::default());
    assert!(!talk("only the other in VLAN 10"));
    rules(&b, PortPolicy::default());
    assert!(talk("no VLAN again"));

    // Plugged in with different rules from the start.
    let c = net.plug(3, &vlan(10)).unwrap();
    a.socket.send(&frame(0xff, 1, "anybody?")).unwrap();
    assert!(get(&b).is_some());
    assert_eq!(get(&c), None);
}

#[test]
fn a_switch_says_why_it_does_not_work() {
    let net = Net::start(|_| Err(Error::unsupported("This needs macOS 26.")));
    let e = net.plug(1, &PortPolicy::default()).err().unwrap();
    assert_eq!(e.message, "This needs macOS 26.");
}
