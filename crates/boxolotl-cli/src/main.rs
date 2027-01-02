//! The `boxolotl` command: everything the app can do, for scripts and for
//! managing other Macs over SSH.

use boxolotl_core::manager::Manager;
use boxolotl_core::{Error, Result};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{IsTerminal, Read, Write};
use std::process::ExitCode;
use std::time::Duration;

const HELP: &str = "\
Boxolotl: virtual machines on your Mac

  boxolotl list                          All machines
  boxolotl info <vm>                     One machine in detail
  boxolotl new <name> --guest linux|mac_os|windows|other
        [--disk <GB>] [--import-disk <file>] [--iso <file>] [--restore-image <file>|latest]
        [--cpus <n>] [--memory <GB>] [--switch <name>] [--bios]
        [--drivers <file>]               Windows: the disc virtio-win.iso
        [--skip-windows-check]           Windows 11 without a TPM and Secure Boot,
                                         which Microsoft does not support
  boxolotl new <name> --ready ubuntu|fedora --user <name>
        [--ssh-key <file.pub>] [--keyboard <us, de, ...>] [--disk <GB>] ...
        [--desktop]                      Installs one at the first start
        Linux without an installation. It asks for a password, or reads it from
        a pipe
  boxolotl new <name> --template <template> [--cpus <n>] [--memory <GB>] [--switch <name>]
  boxolotl set <vm> <setting>=<value>...
        Any setting shown by info --json, such as processor.weight=50,
        nics.0.policy.max_mbps=100 or drives.0.max_iops=500
  boxolotl forward <vm>                  Ports of this Mac that lead to a machine
        on a NAT switch
  boxolotl forward <vm> <Mac's port>:<machine's port> [--udp] [--local]
        Also while it runs. With --local, no other device can use it
  boxolotl forward <vm> <Mac's port> --remove [--udp]
  boxolotl start|connect|pause|resume|reset|save <vm>...
  boxolotl screen-sharing <vm>           Show a QEMU machine in Screen Sharing
  boxolotl shutdown <vm>...              Ask the guest to shut down
  boxolotl off <vm>...                   Pull the plug
  boxolotl discard <vm>                  Delete the saved state
  boxolotl clone <vm> <new name>
  boxolotl templates                     Machines kept as the start of new ones
  boxolotl template-save <vm> [name]     Keep a copy of a machine that is off
  boxolotl template-rename <template> <new name>
  boxolotl template-delete <template>    Machines made from it stay
  boxolotl export <vm> <folder>
  boxolotl import <folder> [--copy]      From Boxolotl, or an export from Hyper-V:
        [--guest linux|windows|other] [--arch arm64|x86_64]
  boxolotl move <vm> <folder>
  boxolotl delete <vm> [--keep-disks]    Move it to the Trash
  boxolotl copy <file> <vm>:<path>       Copy a file into the guest
  boxolotl drives                        USB drives of this Mac
  boxolotl connect-drive <vm> <drive> [--read-only]
        A running machine gets the whole drive. macOS asks for a password
  boxolotl disconnect-drive <vm> <drive> Eject it in the machine first

  boxolotl checkpoints <vm>
  boxolotl checkpoint <vm> [name] [--kind production|standard]
  boxolotl apply <vm> <checkpoint>       Go back to a checkpoint
  boxolotl forget <vm> <checkpoint> [--tree]

  boxolotl send <vm> <mac>               Move it to another Mac, even while it runs
  boxolotl replicate <vm> <mac> [--every <minutes>] [--points <hours>]
  boxolotl replicate <vm>                Send the changes now
  boxolotl replica <vm> pause|resume|stop
  boxolotl replica <vm> hand-over        Go on at the other Mac, without loss
  boxolotl replica <vm> test|failover [--point <n>]     On the replica's Mac;
        point 1 is the newest of the older states
  boxolotl replica <vm> cancel|complete|accept

  boxolotl switches
  boxolotl switch-add <name> --kind nat|internal|private|external [--interface en0]
  boxolotl switch-delete <name>

  boxolotl disk info|compact <file>
  boxolotl disk create <file> --size <GB> [--fixed]
  boxolotl disk create <file> --parent <file>           Only the differences
  boxolotl disk resize <file> --size <GB>
  boxolotl disk convert <from> <to> [--fixed]
        New files get their format from the ending: img, vhd or vhdx
  boxolotl disk merge <file>             Merge a differencing disk into its parent
  boxolotl disk reconnect <file> <parent> [--any]

  boxolotl events                        boxolotl host
  boxolotl update                        Is a newer Boxolotl out? Asks GitHub
  boxolotl update --install              Install it. Machines have to be off or saved
  boxolotl update --channel release|beta
        Only finished versions, or also those that are still being tested. Boxolotl
        remembers this, and Settings has the same choice
  boxolotl autostart                     Start the machines that start by themselves

Commands that delete or replace something ask first.

Options for every command:
  --yes              Do not ask
  --on user@mac      Do it on another Mac that has Boxolotl, over SSH
  --json             Print the raw answer
";

struct Args {
    words: Vec<String>,
    options: HashMap<String, String>,
}

/// Options that stand alone. All others take a value.
const FLAGS: [&str; 16] = [
    "yes", "json", "copy", "keep-disks", "tree", "fixed", "bios", "any", "skip-windows-check", "desktop", "udp", "local",
    "remove", "read-only", "install", "help",
];
const VALUES: [&str; 24] = [
    "on", "guest", "arch", "disk", "import-disk", "iso", "restore-image", "cpus", "memory", "switch", "kind", "interface",
    "size", "parent", "every", "points", "point", "drivers", "ready", "user", "ssh-key", "keyboard", "template",
    "channel",
];

impl Args {
    fn read(raw: impl Iterator<Item = String>) -> Result<Self> {
        let mut a = Self { words: Vec::new(), options: HashMap::new() };
        let mut raw = raw;
        while let Some(w) = raw.next() {
            match w.strip_prefix("--") {
                Some("") => a.words.extend(raw.by_ref()),
                Some(o) if FLAGS.contains(&o) => drop(a.options.insert(o.into(), String::new())),
                Some(o) if VALUES.contains(&o) => {
                    let v = raw.next().ok_or_else(|| Error::invalid(format!("--{o} needs a value.")))?;
                    a.options.insert(o.into(), v);
                }
                Some(o) => return Err(Error::invalid(format!("Unknown option --{o}. See boxolotl --help."))),
                None if w == "-h" => drop(a.options.insert("help".into(), String::new())),
                None => a.words.push(w),
            }
        }
        Ok(a)
    }
    fn word(&self, i: usize, what: &str) -> Result<&str> {
        self.words.get(i).map(String::as_str).ok_or_else(|| Error::invalid(format!("Which {what}? See boxolotl --help.")))
    }
    fn get(&self, o: &str) -> Option<&str> {
        self.options.get(o).map(String::as_str)
    }
    fn has(&self, o: &str) -> bool {
        self.options.contains_key(o)
    }
    fn number(&self, o: &str) -> Result<Option<u64>> {
        self.get(o)
            .map(|v| v.parse().map_err(|_| Error::invalid(format!("--{o} needs a whole number, not \"{v}\"."))))
            .transpose()
    }
}

/// The drive with this name, or with macOS's name for it.
fn drive(all: &Value, wanted: &str) -> Result<Value> {
    let is = |v: &Value| v.as_str().is_some_and(|x| x.eq_ignore_ascii_case(wanted));
    let all: Vec<&Value> = all.as_array().into_iter().flatten().filter(|d| is(&d["id"]) || is(&d["name"])).collect();
    match all[..] {
        [d] => Ok(d.clone()),
        [] => Err(Error::not_found(format!("There is no drive called \"{wanted}\". See boxolotl drives."))),
        _ => Err(Error::invalid(format!("Several drives are called \"{wanted}\". Use the first column of boxolotl drives."))),
    }
}

/// Asks before something is lost. Without a person to answer, only --yes will do.
fn sure(a: &Args, question: &str) -> Result<()> {
    if a.has("yes") {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return Err(Error::new("unconfirmed", format!("{question} Add --yes if you are sure.")));
    }
    eprint!("{question} [y/N] ");
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    match answer.trim().to_lowercase().as_str() {
        "y" | "yes" => Ok(()),
        _ => Err(Error::new("cancelled", "Nothing was changed.")),
    }
}

/// Reads a line without showing it.
fn password(question: &str) -> Result<String> {
    let line = || -> Result<String> {
        let mut s = String::new();
        std::io::stdin().read_line(&mut s)?;
        Ok(s.trim_end_matches(['\r', '\n']).to_owned())
    };
    if !std::io::stdin().is_terminal() {
        return line();
    }
    let ask = |question: &str| {
        eprint!("{question}: ");
        let r = hidden(line);
        eprintln!();
        r
    };
    let first = ask(question)?;
    if ask("Again")? != first {
        return Err(Error::invalid("The two passwords are not the same."));
    }
    Ok(first)
}

#[cfg(unix)]
fn hidden<T>(read: impl FnOnce() -> T) -> T {
    // SAFETY: plain calls on standard input, with a structure that they fill.
    unsafe {
        let mut old: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(0, &mut old) != 0 {
            return read();
        }
        let mut quiet = old;
        quiet.c_lflag &= !libc::ECHO;
        libc::tcsetattr(0, libc::TCSAFLUSH, &quiet);
        let r = read();
        libc::tcsetattr(0, libc::TCSAFLUSH, &old);
        r
    }
}
#[cfg(not(unix))]
fn hidden<T>(read: impl FnOnce() -> T) -> T {
    read()
}

struct Client {
    m: Manager,
    host: Option<String>,
}

impl Client {
    fn call(&self, method: &str, p: Value) -> Result<Value> {
        let v = self.m.call_on(self.host.as_deref(), method, p)?;
        if self.host.is_some() { Ok(v) } else { finish(&self.m, v, true) }
    }

    fn vm(&self, what: &str) -> Result<Value> {
        if self.host.is_none() {
            return Ok(json!(self.m.find(what)?));
        }
        let all = self.call("vms.list", Value::Null)?;
        pick(&all, what, "virtual machine")
    }

    fn checkpoint(&self, id: &Value, what: &str) -> Result<Value> {
        pick(&self.call("vm.get", json!({"id": id}))?["checkpoints"], what, "checkpoint")
    }
}

fn pick(all: &Value, what: &str, kind: &str) -> Result<Value> {
    let all = all.as_array().map(Vec::as_slice).unwrap_or_default();
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_lowercase();
    let w = what.to_lowercase();
    let mut hits: Vec<_> = all.iter().filter(|v| text(v, "name") == w).collect();
    if hits.is_empty() && w.len() >= 4 {
        hits = all.iter().filter(|v| text(v, "id").starts_with(&w)).collect();
    }
    match hits[..] {
        [one] => Ok(one["id"].clone()),
        [] => Err(Error::not_found(format!("There is no {kind} called \"{what}\"."))),
        _ => Err(Error::invalid(format!("Several are called \"{what}\". Use the id."))),
    }
}

/// Jobs live in this process, so wait for one before leaving.
fn finish(m: &Manager, mut v: Value, show: bool) -> Result<Value> {
    let Some(id) = v["job"]["id"].as_str().and_then(|s| s.parse().ok()) else { return Ok(v) };
    let show = show && std::io::stderr().is_terminal();
    loop {
        let j = m.jobs().get(id).ok_or_else(|| Error::not_found("The task is gone."))?;
        let j = serde_json::to_value(j)?;
        if show {
            eprint!("\r{} {:3.0}%", j["title"].as_str().unwrap_or(""), j["progress"].as_f64().unwrap_or(0.0) * 100.0);
        }
        if j["state"] == "running" {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        if show {
            eprintln!();
        }
        if j["state"] != "done" {
            return Err(serde_json::from_value(j["error"].clone())
                .unwrap_or_else(|_| Error::new("cancelled", "The task was cancelled.")));
        }
        v["job"] = j;
        return Ok(v);
    }
}

fn main() -> ExitCode {
    let mut raw = std::env::args().skip(1).peekable();
    if raw.peek().is_some_and(|a| a == "rpc") {
        return rpc();
    }
    // Another Mac sends a machine or the changes of one. It gets all answers,
    // errors too, over the same connection.
    if raw.peek().is_some_and(|a| a == "receive") {
        let r = Manager::standard().and_then(|m| m.receive(std::io::stdin().lock(), std::io::stdout().lock()));
        return if r.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    // What an update leaves behind, see `boxolotl_core::update`.
    if raw.peek().is_some_and(|a| a == "after-update") {
        let (old, app) = (raw.nth(1).and_then(|p| p.parse().ok()), raw.next());
        let (Some(old), Some(app)) = (old, app) else { return ExitCode::FAILURE };
        let r = Manager::standard().and_then(|m| boxolotl_core::update::after(m.paths(), old, app.as_ref()));
        return if r.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }
    match Args::read(raw).and_then(|a| run(&a)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}", e.message);
            ExitCode::FAILURE
        }
    }
}

/// One request from another Mac: JSON in, JSON out.
fn rpc() -> ExitCode {
    let r = (|| {
        let mut s = String::new();
        std::io::stdin().take(4 << 20).read_to_string(&mut s)?;
        let q: Value = serde_json::from_str(&s)?;
        let method = q["method"].as_str().ok_or_else(|| Error::invalid("The request has no method."))?;
        let m = Manager::standard()?;
        finish(&m, m.call(method, q["params"].clone())?, false)
    })();
    let (v, code) = match r {
        Ok(v) => (json!({"ok": v}), ExitCode::SUCCESS),
        Err(e) => (json!({"error": e}), ExitCode::FAILURE),
    };
    let _ = writeln!(std::io::stdout(), "{v}");
    code
}

/// Paths are for the Mac that does the work, so only complete them here.
fn full(c: &Client, p: &str) -> Result<Value> {
    if c.host.is_some() {
        return Ok(json!(p));
    }
    Ok(json!(std::path::absolute(p)?))
}

fn run(a: &Args) -> Result<()> {
    if a.has("help") || a.words.is_empty() || a.words[0] == "help" {
        print!("{HELP}");
        return Ok(());
    }
    let c = Client { m: Manager::standard()?, host: a.get("on").map(Into::into) };
    let command = a.words[0].as_str();
    let action = match command {
        "start" | "connect" | "pause" | "resume" | "reset" | "save" => Some(command),
        "screen-sharing" => Some("screen_sharing"),
        "shutdown" => Some("shut_down"),
        "off" => Some("turn_off"),
        "discard" => Some("delete_saved_state"),
        _ => None,
    };
    if let Some(action) = action {
        a.word(1, "machine")?;
        for w in &a.words[1..] {
            let id = c.vm(w)?;
            if command == "discard" {
                sure(a, &format!("Delete the saved state of \"{w}\"? Unsaved work in the guest is lost."))?;
            }
            match c.call("vm.action", json!({"id": id, "action": action})) {
                Err(e) if e.code == "memory_short" => {
                    sure(a, &format!("{} Start it anyway?", e.message))?;
                    c.call("vm.action", json!({"id": id, "action": action, "force": true}))?
                }
                r => r?,
            };
        }
        return Ok(());
    }
    let vm = || c.vm(a.word(1, "machine")?);
    let v = match command {
        "list" => c.call("vms.list", Value::Null)?,
        "info" => c.call("vm.get", json!({"id": vm()?}))?,
        "new" => new(&c, a)?,
        "clone" => c.call("vm.clone", json!({"id": vm()?, "name": a.word(2, "new name")?}))?,
        "templates" => c.call("templates.list", Value::Null)?,
        "template-save" => save_template(&c, vm()?, a)?,
        "template-rename" => {
            let id = template(&c, a.word(1, "template")?)?;
            c.call("template.rename", json!({"id": id, "name": a.word(2, "new name")?}))?
        }
        "template-delete" => {
            let id = template(&c, a.word(1, "template")?)?;
            sure(a, &format!("Move the template \"{}\" to the Trash?", a.words[1]))?;
            c.call("template.delete", json!({"id": id}))?
        }
        "export" => c.call("vm.export", json!({"id": vm()?, "to": full(&c, a.word(2, "folder")?)?}))?,
        "move" => c.call("vm.move", json!({"id": vm()?, "to": full(&c, a.word(2, "folder")?)?}))?,
        "import" => c.call(
            "vm.import",
            json!({
                "path": full(&c, a.word(1, "folder")?)?, "copy": a.has("copy"),
                "guest": a.get("guest"), "arch": a.get("arch"),
            }),
        )?,
        "set" => set(&c, vm()?, &a.words[2..])?,
        "forward" => forward(&c, vm()?, a)?,
        "send" => c.call("vm.send", json!({"id": vm()?, "address": a.word(2, "Mac")?}))?,
        "replicate" if a.words.len() < 3 => c.call("replica.sync", json!({"id": vm()?}))?,
        "replicate" => c.call(
            "replica.enable",
            json!({
                "id": vm()?, "address": a.word(2, "Mac")?,
                "interval_min": a.number("every")?, "points": a.number("points")?,
            }),
        )?,
        "replica" => replica(&c, &vm()?, a)?,
        "delete" => {
            let (id, keep) = (vm()?, a.has("keep-disks"));
            let what = if keep { "and its checkpoints" } else { "with its checkpoints and disks" };
            sure(a, &format!("Move \"{}\" {what} to the Trash?", a.words[1]))?;
            c.call("vm.delete", json!({"id": id, "keep_disks": keep}))?
        }
        "copy" => {
            let (to, path) = a
                .word(2, "machine and path, like web:/tmp/file")?
                .split_once(':')
                .ok_or_else(|| Error::invalid("Write the target as <vm>:<path in the guest>."))?;
            c.call("vm.copy_file", json!({"id": c.vm(to)?, "from": full(&c, a.word(1, "file")?)?, "to": path}))?
        }
        "drives" => c.call("usb.list", Value::Null)?,
        "connect-drive" => {
            let (id, all) = (vm()?, c.call("usb.list", Value::Null)?);
            let mut d = drive(&all, a.word(2, "drive")?)?;
            let (name, read_only) = (s(&d["name"]), a.has("read-only"));
            let what = if read_only { "This Mac cannot use it meanwhile." } else { "It can also erase it, and this Mac cannot use it meanwhile." };
            sure(a, &format!("Give \"{}\" the whole drive \"{name}\"? {what}", a.words[1]))?;
            if let Some(d) = d.as_object_mut() {
                d.remove("machine");
            }
            c.call("vm.connect_drive", json!({"id": id, "drive": d, "read_only": read_only}))?
        }
        "disconnect-drive" => {
            let id = vm()?;
            let d = drive(&c.call("vm.get", json!({"id": id}))?["summary"]["status"]["drives"], a.word(2, "drive")?)?;
            let name = s(&d["name"]);
            sure(a, &format!("Disconnect \"{name}\"? Eject it in the machine first, or something that is not written yet can be lost."))?;
            c.call("vm.disconnect_drive", json!({"id": id, "drive": d["id"]}))?
        }
        "checkpoints" => c.call("vm.get", json!({"id": vm()?}))?["checkpoints"].take(),
        "checkpoint" => c.call(
            "checkpoint.create",
            json!({"id": vm()?, "name": a.words.get(2), "kind": a.get("kind")}),
        )?,
        "apply" | "forget" => {
            let id = vm()?;
            let k = c.checkpoint(&id, a.word(2, "checkpoint")?)?;
            let (name, point) = (&a.words[1], &a.words[2]);
            if command == "apply" {
                sure(a, &format!("Go back to \"{point}\"? What changed in \"{name}\" since its last checkpoint is lost."))?;
                c.call("checkpoint.apply", json!({"id": id, "checkpoint": k}))?
            } else {
                let tree = if a.has("tree") { " and everything after it" } else { "" };
                sure(a, &format!("Delete the checkpoint \"{point}\"{tree}? It cannot be brought back."))?;
                c.call("checkpoint.delete", json!({"id": id, "checkpoint": k, "tree": a.has("tree")}))?
            }
        }
        "switches" => c.call("switches.list", Value::Null)?,
        "switch-add" => c.call(
            "switch.save",
            json!({
                "id": "00000000-0000-0000-0000-000000000000",
                "name": a.word(1, "name")?,
                "kind": a.get("kind").unwrap_or("private"),
                "interface": a.get("interface"),
            }),
        )?,
        "switch-delete" => {
            let all = c.call("switches.list", Value::Null)?;
            let id = pick(&all, a.word(1, "switch")?, "switch")?;
            sure(a, &format!("Delete the switch \"{}\"? Adapters on it are unplugged.", a.words[1]))?;
            c.call("switch.delete", json!({"id": id}))?
        }
        "disk" => disk(&c, a)?,
        "events" => c.call("events.list", Value::Null)?,
        "host" => c.call("host.info", Value::Null)?,
        "update" => {
            if let Some(name) = a.get("channel") {
                let beta = match name {
                    "release" => false,
                    "beta" => true,
                    _ => return Err(Error::invalid("The channel is release or beta.")),
                };
                let mut s = c.call("host.settings", Value::Null)?["settings"].take();
                s["beta_updates"] = beta.into();
                c.call("host.save_settings", json!({"settings": s}))?;
            }
            let v = c.call("app.update", json!({"now": true}))?;
            let u = &v["update"];
            if a.has("install") && !u.is_null() {
                let tag = json!({"tag": u["tag"]});
                c.call("app.install_update", tag.clone())?;
                c.call("app.finish_update", tag)?;
                println!("Boxolotl {} is installed.", u["version"].as_str().unwrap_or(""));
                return Ok(());
            }
            v
        }
        "autostart" => {
            for (name, r) in c.m.autostart()? {
                match r {
                    Ok(()) => println!("Started {name}."),
                    Err(e) => eprintln!("{name}: {}", e.message),
                }
            }
            return Ok(());
        }
        _ => return Err(Error::invalid(format!("Unknown command \"{command}\". See boxolotl --help."))),
    };
    if a.has("json") {
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        print(command, &v);
    }
    Ok(())
}

/// Changes settings by their path in the machine's JSON.
fn set(c: &Client, id: Value, changes: &[String]) -> Result<Value> {
    if changes.is_empty() {
        return Err(Error::invalid("Say what to change, like processor.count=4."));
    }
    let mut config = c.call("vm.get", json!({"id": id}))?["config"].take();
    for w in changes {
        let (path, value) = w.split_once('=').ok_or_else(|| Error::invalid(format!("\"{w}\" is not like name=value.")))?;
        let place = config
            .pointer_mut(&format!("/{}", path.replace('.', "/")))
            .filter(|_| !matches!(path, "id" | "version" | "engine" | "arch"))
            .ok_or_else(|| Error::invalid(format!("There is no setting \"{path}\" to change.")))?;
        // Words need no quotes, but a name that looks like a number stays text.
        *place = match serde_json::from_str(value) {
            Ok(v) if !place.is_string() => v,
            _ => json!(value),
        };
    }
    c.call("vm.update", config)
}

fn template(c: &Client, what: &str) -> Result<Value> {
    pick(&c.call("templates.list", Value::Null)?, what, "template")
}

fn save_template(c: &Client, id: Value, a: &Args) -> Result<Value> {
    let name = match a.words.get(2) {
        Some(name) => json!(name),
        None => c.call("vm.get", json!({"id": id}))?["summary"]["name"].take(),
    };
    let save = |replace: bool| c.call("template.save", json!({"id": id, "name": name, "replace": replace}));
    match save(false) {
        Err(e) if e.code == "exists" => {
            sure(a, &format!("{} Move the old one to the Trash?", e.message))?;
            save(true)
        }
        r => r,
    }
}

/// Shows, adds or removes the ports of this Mac that lead to a machine.
fn forward(c: &Client, id: Value, a: &Args) -> Result<Value> {
    let of = json!({"id": id});
    let mut found = c.call("vm.get", of.clone())?;
    let Some(rule) = a.words.get(2) else { return Ok(found) };
    let mut config = found["config"].take();
    let switches = c.call("switches.list", Value::Null)?;
    let nat = |n: &Value| switches.as_array().into_iter().flatten().any(|s| s["id"] == n["switch"] && s["kind"] == "nat");
    let nics = config["nics"].as_array_mut().ok_or_else(|| Error::state("The machine has no network adapter."))?;
    let port = |s: &str| {
        let n = s.parse::<u16>().ok().filter(|n| *n > 0);
        n.ok_or_else(|| Error::invalid(format!("\"{s}\" is not a port. It goes from 1 to 65535.")))
    };
    let protocol = if a.has("udp") { "udp" } else { "tcp" };
    if a.has("remove") {
        let mac_port = port(rule)?;
        let mut gone = false;
        for list in nics.iter_mut().filter_map(|n| n["forwards"].as_array_mut()) {
            list.retain(|f| {
                let it = f["mac_port"] == mac_port && f["protocol"] == protocol;
                gone |= it;
                !it
            });
        }
        if !gone {
            return Err(Error::not_found(format!("Port {mac_port} ({protocol}) leads nowhere.")));
        }
    } else {
        let (from, to) = rule.split_once(':').ok_or_else(|| Error::invalid("Write the ports like 8080:80."))?;
        let new = json!({"protocol": protocol, "mac_port": port(from)?, "port": port(to)?, "local_only": a.has("local")});
        let n = nics.iter_mut().find(|n| nat(n)).ok_or_else(|| {
            Error::state("Only machines on a NAT switch, like Default Switch, need that. Others have an address in the network.")
        })?;
        n["forwards"].as_array_mut().ok_or_else(|| Error::state("Boxolotl on that Mac is too old for this."))?.push(new);
    }
    if let Some(w) = c.call("vm.update", config)?["warning"].as_str() {
        eprintln!("{w}");
    }
    c.call("vm.get", of)
}

fn replica(c: &Client, id: &Value, a: &Args) -> Result<Value> {
    let of = json!({"id": id});
    match a.word(2, "action (pause, resume, stop, hand-over, test, failover, cancel, complete or accept)")? {
        w @ ("pause" | "resume") => c.call("replica.pause", json!({"id": id, "paused": w == "pause"})),
        "stop" => c.call("replica.disable", of),
        "hand-over" => c.call("replica.hand_over", json!({"id": id, "start": true})),
        w @ ("test" | "failover") => {
            let point = match a.number("point")? {
                None | Some(0) => Value::Null,
                Some(n) => {
                    let all = c.call("vm.get", of)?["summary"]["replication"]["recovery_points"].take();
                    let p = all.get(n as usize - 1).cloned();
                    p.ok_or_else(|| Error::not_found("There are not that many older states."))?
                }
            };
            c.call("replica.failover", json!({"id": id, "point": point, "test": w == "test"}))
        }
        "cancel" => {
            sure(a, "Cancel the failover? What happened in this copy since then is lost.")?;
            c.call("replica.cancel_failover", of)
        }
        "complete" => c.call("replica.complete", of),
        "accept" => {
            sure(a, "Make this machine the replica? The next replication to this Mac replaces its disks.")?;
            c.call("replica.accept", of)
        }
        w => Err(Error::invalid(format!("Unknown action \"{w}\". See boxolotl --help."))),
    }
}

fn new(c: &Client, a: &Args) -> Result<Value> {
    let switches = c.call("switches.list", Value::Null)?;
    let too_much = || Error::invalid("That is too much memory.");
    if let Some(t) = a.get("template") {
        // The rest is in the template already.
        let other = ["guest", "ready", "disk", "import-disk", "iso", "restore-image", "drivers", "arch", "bios", "user", "ssh-key", "keyboard", "desktop", "skip-windows-check"];
        if let Some(o) = other.iter().find(|o| a.has(o)) {
            return Err(Error::invalid(format!("--{o} does not go together with --template.")));
        }
        let mut p = json!({"template": template(c, t)?, "name": a.word(1, "name")?, "processors": a.number("cpus")?});
        if let Some(g) = a.number("memory")? {
            p["memory_mib"] = json!(g.checked_mul(1024).ok_or_else(too_much)?);
        }
        if let Some(s) = a.get("switch") {
            p["switch"] = pick(&switches, s, "switch")?;
        }
        return c.call("template.use", p);
    }
    let switch = match a.get("switch") {
        Some(s) => pick(&switches, s, "switch")?,
        None => switches[0]["id"].clone(),
    };
    let size = a.number("disk")?.unwrap_or(64);
    let disk = match (a.get("ready"), a.get("import-disk")) {
        (Some(_), Some(_)) => return Err(Error::invalid("Use --ready or --import-disk, not both.")),
        (Some(system), None) => {
            let user = a.get("user").ok_or_else(|| Error::invalid("Say who uses it: --user <name>."))?;
            // Read here: the key belongs to the person who types this.
            let key = a.get("ssh-key").map(|f| std::fs::read_to_string(f).map_err(|e| Error::io(format!("Could not read {f}"), e)));
            json!({"ready": {
                "system": system, "size_gib": size, "user": user, "desktop": a.has("desktop"), "keyboard": a.get("keyboard"), "ssh_key": key.transpose()?,
                "password": password(&format!("New password for {user}"))?,
            }})
        }
        (None, Some(p)) => json!({"import": {"path": full(c, p)?}}),
        (None, None) => json!({"new": {"size_gib": size}}),
    };
    let mut p = json!({
        "name": a.word(1, "name")?,
        "guest": a.get("guest").or(a.has("ready").then_some("linux")).ok_or_else(|| Error::invalid("Say what it runs: --guest linux, mac_os, windows or other."))?,
        "disk": disk,
        "switch": switch,
        "processors": a.number("cpus")?,
        "bios": a.has("bios"),
        "skip_windows_check": a.has("skip-windows-check"),
        "arch": a.get("arch"),
    });
    if let Some(g) = a.number("memory")? {
        let mib = g.checked_mul(1024).ok_or_else(too_much)?;
        p["memory"] = json!({"startup_mib": mib, "maximum_mib": mib});
    }
    if let Some(i) = a.get("iso") {
        p["media"] = full(c, i)?;
    }
    if let Some(d) = a.get("drivers") {
        p["drivers"] = full(c, d)?;
    }
    if let Some(i) = a.get("restore-image") {
        p["restore_image"] = if i == "latest" { json!(i) } else { full(c, i)? };
    }
    c.call("vm.create", p)
}

fn format_of(file: &str) -> Result<&'static str> {
    match file.rsplit('.').next().unwrap_or("").to_lowercase().as_str() {
        "vhd" => Ok("vhd"),
        "vhdx" => Ok("vhdx"),
        "img" | "raw" => Ok("raw"),
        e => Err(Error::invalid(format!("Cannot write \".{e}\". Use img, vhd or vhdx."))),
    }
}

fn disk(c: &Client, a: &Args) -> Result<Value> {
    let path = || full(c, a.word(2, "file")?);
    let size = || a.number("size")?.ok_or_else(|| Error::invalid("Say how large: --size <GB>."));
    let layout = if a.has("fixed") { "fixed" } else { "dynamic" };
    match a.word(1, "disk command")? {
        "info" => c.call("disk.inspect", json!({"path": path()?})),
        "compact" => c.call("disk.compact", json!({"path": path()?})),
        "resize" => {
            let (path, size) = (path()?, size()?);
            let now = c.call("disk.inspect", json!({"path": path}))?["virtual_size"].as_u64();
            if now.is_some_and(|n| n >> 30 > size) {
                sure(a, "Make the disk smaller? Have a copy first: a mistake in its partitions costs data.")?;
            }
            c.call("disk.resize", json!({"path": path, "size_gib": size}))
        }
        "create" => {
            let format = format_of(a.word(2, "file")?)?;
            c.call(
                "disk.create",
                match a.get("parent") {
                    Some(p) => json!({"path": path()?, "format": format, "layout": "differencing", "parent": full(c, p)?}),
                    None => json!({"path": path()?, "format": format, "layout": layout, "size_gib": size()?}),
                },
            )
        }
        "convert" => {
            let to = a.word(3, "new file")?;
            c.call("disk.convert", json!({"from": path()?, "to": full(c, to)?, "format": format_of(to)?, "layout": layout}))
        }
        "merge" => {
            let path = path()?;
            sure(a, "Merge this disk into its parent? The parent changes for good, and this file goes to the Trash.")?;
            c.call("disk.merge", json!({"path": path}))
        }
        "reconnect" => {
            let parent = full(c, a.word(3, "parent")?)?;
            c.call("disk.reconnect", json!({"path": path()?, "parent": parent, "any": a.has("any")}))
        }
        w => Err(Error::invalid(format!("Unknown disk command \"{w}\"."))),
    }
}

// ---- Printing ----------------------------------------------------------------

fn table(head: &[&str], rows: Vec<Vec<String>>) {
    let width = |i: usize| rows.iter().map(|r| r[i].chars().count()).chain([head[i].len()]).max().unwrap_or(0);
    let widths: Vec<_> = (0..head.len()).map(width).collect();
    let line = |cells: Vec<&str>| {
        let s: Vec<_> = cells.iter().zip(&widths).map(|(c, w)| format!("{c:<w$}")).collect();
        println!("{}", s.join("  ").trim_end());
    };
    line(head.to_vec());
    for r in &rows {
        line(r.iter().map(String::as_str).collect());
    }
}

fn s(v: &Value) -> String {
    match v {
        Value::Null => "-".into(),
        Value::String(s) => s.replace('_', " "),
        v => v.to_string(),
    }
}
fn name(v: &Value) -> String {
    v.as_str().unwrap_or("-").to_owned()
}
fn gib(bytes: &Value) -> String {
    let b = bytes.as_f64().unwrap_or(0.0);
    if b < 1e9 { format!("{:.0} MB", b / 1_048_576.0) } else { format!("{:.1} GB", b / 1_073_741_824.0) }
}
fn ago(ms: &Value) -> String {
    let s = boxolotl_core::now_ms().saturating_sub(ms.as_u64().unwrap_or(0)) / 1000;
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86400 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86400),
    }
}

fn print(command: &str, v: &Value) {
    let rows = |f: &dyn Fn(&Value) -> Vec<String>| v.as_array().map(|a| a.iter().map(f).collect()).unwrap_or_default();
    match command {
        "list" => table(
            &["NAME", "STATE", "CPU", "MEMORY", "UPTIME", "ADDRESS"],
            rows(&|m| {
                let t = &m["status"];
                let up = t["uptime_ms"].as_u64().unwrap_or(0) / 1000;
                vec![
                    name(&m["name"]),
                    match (&m["replication"]["role"], &m["replication"]["failed_over"]) {
                        (Value::String(r), Value::Null) if r == "replica" => "replica".into(),
                        _ if m["interrupted"] == true => "off (was interrupted)".into(),
                        _ if m["trouble"].is_string() => "off (stopped by itself)".into(),
                        _ => s(&m["state"]),
                    },
                    t["cpu"].as_f64().map_or("-".into(), |c| format!("{c:.0}%")),
                    format!("{:.1} GB", t["memory_assigned_mib"].as_f64().or(m["memory_mib"].as_f64()).unwrap_or(0.0) / 1024.0),
                    if up == 0 { "-".into() } else { format!("{}:{:02}:{:02}", up / 3600, up / 60 % 60, up % 60) },
                    name(&t["guest"]["addresses"][0]),
                ]
            }),
        ),
        "checkpoints" => table(
            &["ID", "NAME", "KIND", "MEMORY", "SIZE", "CREATED"],
            rows(&|k| {
                vec![
                    name(&k["id"])[..8].into(),
                    name(&k["name"]),
                    s(&k["kind"]),
                    if k["has_state"] == true { "yes" } else { "no" }.into(),
                    gib(&k["size"]),
                    ago(&k["created_ms"]),
                ]
            }),
        ),
        "switches" => table(
            &["NAME", "KIND", "INTERFACE", "NOTES"],
            rows(&|w| vec![name(&w["name"]), s(&w["kind"]), name(&w["interface"]), name(&w["notes"])]),
        ),
        "templates" => table(
            &["NAME", "SYSTEM", "CPUS", "MEMORY", "SIZE", "SAVED"],
            rows(&|t| {
                vec![
                    name(&t["name"]),
                    if t["problem"].is_string() { "cannot be read".into() } else { s(&t["guest"]) },
                    t["processors"].to_string(),
                    format!("{:.1} GB", t["memory_mib"].as_f64().unwrap_or(0.0) / 1024.0),
                    gib(&t["size"]),
                    ago(&t["created_ms"]),
                ]
            }),
        ),
        "update" => match &v["update"] {
            Value::Null => println!("You have the newest version."),
            u => println!("Boxolotl {} is out: {}", s(&u["version"]), s(&u["url"])),
        },
        "drives" if v.as_array().is_some_and(Vec::is_empty) => println!("No USB drive is connected to this Mac."),
        "drives" => table(
            &["DRIVE", "NAME", "SIZE", "VOLUMES", "USED BY"],
            rows(&|d| {
                let volumes: Vec<String> = d["volumes"].as_array().into_iter().flatten().map(s).collect();
                let size = format!("{:.1} GB", d["size"].as_f64().unwrap_or(0.0) / 1e9);
                vec![s(&d["id"]), s(&d["name"]), size, volumes.join(", "), d["machine"]["name"].as_str().unwrap_or("this Mac").into()]
            }),
        ),
        "forward" => {
            let empty = Vec::new();
            let list = |v: &'_ Value| v.as_array().cloned().unwrap_or_default();
            let open = v["summary"]["status"]["ports"].as_array().unwrap_or(&empty);
            let all: Vec<Value> = list(&v["config"]["nics"]).iter().flat_map(|n| list(&n["forwards"])).collect();
            if all.is_empty() {
                return println!("No port of this Mac leads to the machine.");
            }
            let now = |f: &Value| open.iter().find(|o| o["mac_port"] == f["mac_port"] && o["protocol"] == f["protocol"]);
            table(
                &["PORT", "LEADS TO", "PROTOCOL", "FOR", "NOW"],
                all.iter()
                    .map(|f| {
                        vec![
                            f["mac_port"].to_string(),
                            f["port"].to_string(),
                            s(&f["protocol"]).to_uppercase(),
                            if f["local_only"] == true { "this Mac" } else { "the network" }.into(),
                            now(f).map_or("closed".into(), |o| o["problem"].as_str().unwrap_or("open").to_owned()),
                        ]
                    })
                    .collect(),
            )
        }
        "events" => table(
            &["WHEN", "LEVEL", "MACHINE", "MESSAGE"],
            rows(&|e| vec![ago(&e["at_ms"]), s(&e["level"]), name(&e["vm_name"]), name(&e["message"])]),
        ),
        "delete" | "template-delete" => println!("Moved to {}", name(&v["trash"])),
        _ => {
            let r = if v["job"].is_object() { &v["job"]["result"] } else { v };
            if !r.is_null() {
                println!("{}", serde_json::to_string_pretty(r).unwrap_or_default());
            }
        }
    }
}
