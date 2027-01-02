# Development plan

Boxolotl is a Hyper-V Manager for the Mac: faster, easier, and with as many of
its features as a Mac allows. This page says what exists, what comes next and
how each step is proven. [PARITY.md](PARITY.md) lists the features one by one.

## The brief for version 1

A native virtual machine manager for the Mac that works the way Hyper-V Manager
does. The target is a 15-inch MacBook Air with Apple silicon and no fan.

"In code" means written, but not yet run on a Mac.

| Wanted | Today |
| --- | --- |
| Swift and SwiftUI | Set aside for now: Rust with a web-based window, because it can be built without a Mac. See below |
| Apple silicon, macOS 14 or newer | In code |
| Apple's Virtualization framework as the engine | In code |
| The engine behind one interface (`VMBackend`), so QEMU can be added for Windows 11 on ARM | In code: the `Engine` trait. QEMU is already the second engine |
| List with state, processor count, memory and uptime | In code |
| New machine: name, processors, memory, disk size, network, ARM64 Linux ISO | In code |
| Start, pause, resume, shut down, force stop | In code |
| Screen in a `VZVirtualMachineView` | In code |
| Settings, with hardware locked while the machine runs | In code |
| NAT network | In code |
| Checkpoints: APFS clones, with memory where the machine supports it | In code. macOS is asked first whether it can save the machine |
| One bundle for each machine: JSON settings, disk, EFI variables, machine identifier | In code: a `.boxvm` folder that the Finder shows as one file |
| Processors and memory chosen from the real hardware | In code: half of the processors, and a quarter of the memory for Linux or half for Windows and macOS, 8 GB at most |
| At least 4 GB of memory always left for macOS | In code. Machines that start by themselves never go below it |
| A warning before a start that would break that, counting all running machines | In code, also before a running machine moves to another Mac |
| Disks that only take the space they use | In code |
| Nested virtualization only where macOS reports it | In code |
| The virtualization entitlement, and a signed app | In code: signed without a developer account |
| Every configuration checked, with readable errors | In code |
| No disk deleted or overwritten without asking | In code: the app and the `boxolotl` command always ask. In scripts, `--yes` answers. New disks never replace a file. Deleted machines go to the Trash |

### Rules

- Original code only. Nothing is copied or decompiled from Microsoft or
  Parallels: no code, no icons, no branding.
- REA is only for our own builds, and for apps whose licence allows it. For
  reference designs, read UTM's public source.
- Look up Apple's current documentation before using an API. Never invent one.
- When a Hyper-V feature has no equivalent on macOS, say so. Never fake it.
- One feature at a time: build it and test it before the next one starts.

### Open decision

**Swift or Rust.** For now it stays Rust, so that everything can be built
without a Mac. The choice can be made again once machines run on the Mac:

- *Keep Rust and the web-based window.* Nothing is lost, but the window is not SwiftUI.
- *A SwiftUI window on top of the Rust core.* The window becomes native.
  Disks, checkpoints, switches, replicas and the Hyper-V import stay as they
  are, because every window talks to the core through the same requests.
- *Everything in Swift.* One language, but all of it is written and tested again.

Swift code for the window has to be built on a Mac.

## How it is built

| Part | Job |
| --- | --- |
| `crates/boxolotl-core` | Machines, checkpoints, switches, disks, tasks. No Mac code, so it is tested on every system. |
| `crates/boxolotl-vm` | One process per running machine, like Hyper-V's `vmwp.exe`. Holds the engines. |
| `crates/boxolotl-cli` | The `boxolotl` command. Also the remote end when managing another Mac over SSH. |
| `app` | The window: Tauri around plain HTML, CSS and JavaScript. |

Decisions that shape the rest:

- **One process per machine.** A crash takes down one machine. The app can be
  closed or updated while machines run.
- **Each machine is an app of its own in the Dock.** macOS takes a program's name
  from the app it is in, so every machine gets a small copy with its name in
  `~/Library/Application Support/Boxolotl/Dock`. A new name shows after the next
  start.
- **Two engines.** Apple's Virtualization framework for Linux and macOS, because
  it is fastest. QEMU for Windows, TPM, Secure Boot and other processor types.
- **Raw disks on APFS.** Checkpoints and clones are file clones: instant, and
  they take no space until something changes. VHD and VHDX are converted.
- **Everything goes through one list of requests.** The app, the command and
  remote Macs cannot drift apart.

## What UTM taught us

[UTM](https://github.com/utmapp/UTM) (Apache 2.0) has run machines on Macs for
years. No code was copied. These findings from its source are used here:

- ARM machines need interrupt controller version 3 to have more than 8 processors.
- Emulated Intel machines run better without the HPET timer and S3 sleep.
- Windows on ARM only accepts a TPM of the CRB kind. Not every QEMU build has it, so Boxolotl asks QEMU first.
- Linux guests on Apple's engine need the cached disk mode, or their file systems can get damaged.

## How copy and paste works

Apple's engine can share the clipboard with guests that have the SPICE agent,
which are Linux desktops. A text console, a login prompt or an installer has no
clipboard at all, so there Boxolotl does what Hyper-V calls "Type clipboard text":

- **Paste** presses the keys that write the text, about 40 characters a second,
  because keyboards on USB are asked every 10 ms. It uses the keyboard layout
  that is active on the Mac, so the guest should have the same one. A text with
  characters that have no simple key is refused as a whole. Several lines are
  only pasted after a question, since each line break presses Return.
- **Shortcuts** like ⌘V are caught before the window hands out the key press.
  Apple's view of a machine takes all of them for the guest, ahead of the menus.
- **Copy** reads the text console through the guest agent, from `/dev/vcsu`.
  That is the exact text and no picture of it. It needs Linux and the agent.
- **macOS and Windows guests** have no text console, but can share the clipboard: see
  below.

### The window of Windows and other QEMU machines

QEMU only shows a screen to viewers that speak VNC, so Boxolotl has one of its own,
in `rfb.rs` (the protocol), `input.rs` (keys, wheel, places) and `apple/viewer.rs`
(the view):

- The connection is a pair of sockets, and QEMU gets one end (`getfd`, `add_client`).
  No port and no password are involved. Both ends get larger buffers, because macOS
  gives them only 8 KB.
- Changed parts of the picture arrive without compression, in the order in which a
  Mac draws them. The view is a Core Animation layer that shows this memory.
- Keys go over by their place on the keyboard, not by what they write, so the guest's
  own layout counts. ⌘ is only sent alone if no shortcut of the Mac used it.
- AppKit tells no view when a key goes up while ⌘ is held. So the keys are taken in
  `NSApplication.sendEvent`, like the shortcuts above. All events come through there,
  and asking a click for its key raises an exception. `clippy.toml` forbids that.
- The guest's pointer becomes the Mac's pointer, so it never lags. Guests that draw it
  into their picture get a small dot.
- While nobody can see the window, the connection is closed, and QEMU has less to do.
  A lost connection is made again, up to eight times in a row.
- QEMU's protocol has three buttons and a wheel. More buttons and scrolling to the
  side do not get through.
- Screen Sharing can still be opened, also at the same time (`share=ignore`).

### Ready-made machines

Ubuntu and Fedora publish disks with the system already on them.
`crates/boxolotl-core/src/ready.rs` makes machines of them:

- The newest disk and its SHA-256 sum come from `SHA256SUMS` at cloud-images.ubuntu.com
  and from `releases.json` at fedoraproject.org, both over HTTPS. The disk itself may
  come from any mirror, because its sum is checked.
- Our own reader (`disk/qcow2.rs`) unpacks QEMU's qcow2 format into a raw disk. It also
  imports disks from UTM and QEMU. Parts of both published disks gave the same bytes as
  another program (2026-12-31).
- A small disc named `cidata` has the name, the user, the hash of the password and the
  SSH key, in the form that cloud-init reads. It is a virtio disk, because cloud-init
  looks for it before a drive on USB may have answered. Only your own user can read the
  file. The machine works without it after the first start.
- cloud-init writes to its log and not to the screen. When it is done, the login is
  started again, unless someone has typed a name already, so that the first thing to
  see is the question for it. The name is in the machine's notes.
- With an SSH key, SSH does not accept the password.
- Nobody publishes a disk that has a desktop and also reads such a disc. So the machine
  installs the desktop itself: `ready/desktop.sh` runs as a service from the first start
  until it is done, and then removes itself. It takes the place of the login on the first
  screen, as display managers do, and shows a bar there. apt reports its progress in a
  format for programs, and dnf numbers its lines.
- On Ubuntu that is `ubuntu-desktop-minimal` and the App Center, and NetworkManager takes
  over the network as on every Ubuntu desktop. On Fedora it is the environment
  `workstation-product-environment`.
- Firefox comes from the snap store there. If that fails three times, the desktop is
  installed without it.
- Since Fedora 45, kmscon asks for the name on the first screen, not getty. The service
  keeps both away until it is done. A machine that was made with test 24 shows the login
  instead of the bar, and installs its desktop behind it.

### The shared clipboard of macOS machines

Apple shares the clipboard with Linux guests only, so Boxolotl has a small helper
of its own for the virtual Mac, in `crates/boxolotl-clipboard`:

- The helper calls the machine's process through a socket between the two
  (`VZVirtioSocketDevice`). No network is involved.
- Text, formatted text, HTML and pictures go over, up to 32 MB at once. Copied
  files do not, only their names. What a password manager marks as private stays.
- This Mac gives its clipboard only while the machine's window is in use, and
  takes the guest's only then or up to five seconds later. A copy that comes later
  waits for the window, and is dropped if this Mac has something newer by then.
- When both copy at the same moment, both end up with the guest's copy.
- The helper comes on a disc that is plugged in while the machine runs
  (`VZUSBController`, macOS 15). It is taken out when the helper has called.
  It is made from the helper in Boxolotl.app, since the machine itself runs from its
  own copy in the Dock, which has only the one program.
- Saved memory only fits a machine with the same devices. Machines get the socket
  and the USB controller at a fresh start, and `clipboard_devices` in the settings
  says so. Memory that was saved before this version still starts without them.
- macOS may ask whether Boxolotl may read what other programs copied. Since macOS
  15.4 it does that for programs that look at the clipboard by themselves.

### The shared clipboard of Windows machines

The same messages go through a second serial port of the machine (`virtserialport`),
which QEMU gives to Boxolotl as a socket. No network is involved here either.

- A serial port has no connections. QEMU tells nobody at the socket that the helper in
  Windows has ended or started again, and half a message may still be on its way. So the
  messages travel in packets of up to 4 KB with the number of their talk
  (`boxolotl-clipboard/src/serial.rs`). The helper chooses the number.
- The [driver](https://github.com/virtio-win/kvm-guest-drivers-windows/tree/master/vioserial)
  is on virtio-win.iso. It only lets administrators and the system open the port, and
  one program at a time. So a task starts the helper at sign-in, with the highest rights
  of the administrator who signs in. Someone without these rights cannot share.
- The helper is `crates/boxolotl-core/src/windows/clipboard.cs`. "Install clipboard"
  on the disc "Boxolotl" installs the driver, builds the helper with the compiler in
  Windows, and makes the task. "Remove clipboard" undoes the last two.
- Windows keeps line ends, HTML and pictures in other forms than macOS. The helper
  translates: `HTML Format` with its places, `PNG`, and a plain bitmap for programs that
  do not know PNG, where transparent parts become white.
- The Explorer and the desktop only paste files. So a picture is also offered as one
  (`CF_HDROP`), which is written when a program asks for it, and not before.
- The helper answers when a copy is on Windows' clipboard. ⌘V in the window waits for
  that, up to ten seconds, and then presses Ctrl+V.
- What is marked with `ExcludeClipboardContentFromMonitorProcessing`, `Clipboard Viewer
  Ignore` or a `CanUploadToCloudClipboard` of 0 stays in Windows. Password managers do
  that.
- Machines with a BIOS do not get the port. Their memory can be saved, and only fits the
  same devices.

### Forwarded ports

Machines on a NAT switch have no address in the network around the Mac. A
forwarded port is a port of the Mac that leads to one of the machine's.

- **QEMU** does it itself. The ports are opened after the start and not on its
  command line, where a port that is taken would keep the machine from starting.
- **Apple's engine** has nothing for it, but this Mac can reach the machine. The
  machine's process opens the port and copies what arrives (`net/relay.rs`),
  for 250 visitors at most.
- **The machine's address** comes from its guest agent, else from the list of
  macOS's DHCP server (`/var/db/dhcpd_leases`), else from the neighbours that
  `arp -an` prints. Apple documents none of the last two. Guests that give the
  server a made-up name instead of their MAC address, like Ubuntu by itself, are
  only found through the agent or `arp`, so ready-made Ubuntu machines give the
  MAC address.
- **A port that is taken** never keeps a machine from starting. The overview and
  the events say so, and it is tried again every 10 seconds.
- **The machine's own firewall** can be in the way. When the port does not answer but
  the one for SSH does, the overview says that the firewall blocks it. A ready-made
  Fedora with a desktop began as Fedora Cloud and kept a stricter firewall than Fedora
  Workstation has, so the installation of the desktop now sets Workstation's zone.
- **macOS asks** once whether Boxolotl may use the local network, because it now
  connects to a machine there. With its firewall on, it may also ask about
  incoming connections.

### Templates

A template is a machine's folder in a list of its own (`templates.json`), so nothing that
works with machines can start it or change its disks. It lies next to the machines, because
APFS only copies without taking space on the same volume.

- **Saving** needs a machine that is off. A saved one has a disk in the middle of its work.
  Differencing disks are refused, as a change to their parent would destroy the template.
- **What stays behind:** forwarded ports, discs in the drives, checkpoints, saved memory, and
  "always start by itself".
- **A new machine** gets a new id, new MAC addresses and, for Apple's engine, a new machine
  identifier, like a clone.
- **Ready-made Linux** also gets another identity inside. Its first-start disc is written
  again with a new `instance-id`, which makes cloud-init set the host name, the SSH keys and
  the network anew. It leaves a user who exists alone. The same now goes for clones, but not
  for imported copies or a replica's test, which may be the only one or have to be exact.
- **Not solved:** cloud-init does not renew `/etc/machine-id`, and its makers
  [decided against it](https://github.com/canonical/cloud-init/issues/4066). Addresses do not depend
  on it in ready-made machines, because the disc asks for the MAC address instead.

### USB sticks and drives

A machine gets a whole drive of the Mac, not its files. Apple's engine takes the open drive as a USB
device that is added while the machine runs (macOS 15). QEMU gets it from the worker, see below.

- **Finding them:** `diskutil` lists external, physical disks. The disk that macOS runs from is
  left out, and so is every drive where a fact about it is missing. If it is unclear where macOS runs
  from, no drive is offered at all.
- **Opening one** needs an administrator. macOS's own `authopen` does that after macOS has asked for
  the password, and hands over the open file. No part of Boxolotl runs as an administrator or sees the
  password. The volumes are unmounted first, never by force.
- **The right drive:** name, size and number are compared before the volumes are unmounted, and again
  after the password, because another drive can get the same number.
- **Giving it back:** the worker holds a lock for each drive. A small process waits for that lock and
  then lets macOS mount the drive again, so this also happens after a crash.
- **QEMU** cannot take a drive that someone else has opened. It sets a flag on every file it is handed,
  macOS does not allow that for a drive (`ENOTTY`), and QEMU then hangs up. In test 30 the machine could
  not be shut down after that, because Boxolotl kept using the closed connection ("Broken pipe"). Now the
  worker keeps the drive and serves it over the protocol for network disks that QEMU knows (NBD), on a socket that
  only this QEMU can use. When the worker crashes, the machine loses the drive, as if it was pulled out.
  Boxolotl also connects to QEMU again after QEMU has hung up.
- **Saved memory** needs the same devices again, so a machine with a drive is not saved, and a checkpoint
  is only possible without memory. When the Mac shuts down, the machine is shut down and not saved.
- **The port:** Apple's engine needs a USB controller from the start. Another device can move the network
  adapter, and Linux names it by its place, so only new machines have the port by themselves.
- **Not possible yet:** other USB devices. Apple's way for them (macOS 27) needs an entitlement that only
  a provisioning profile gives, and QEMU's needs an administrator for most of them.

A worker that crashes leaves its QEMU running. The next start now ends that one first, because two of them
would destroy the machine's disks. Until then nobody sees it, which should get better.

### Notices about new versions

`crates/boxolotl-core/src/update.rs` asks GitHub for the list of versions:

- At most once a day, when the window is open, and never when that is off in Settings.
  The request holds nothing about the Mac or its machines.
- A version counts when its name is `v1.2.3` or `v1.2.3-test.4` and its package is there. People
  see the second one as "1.2.3 beta 4".
- Settings has the choice between Release and Beta (`beta_updates`). Without a choice, only
  those hear of betas who have one. After a change it asks again at once, and a beta that it
  knows already is no longer offered with Release. Nobody is sent back to an older version.
- The app shows the notes. It builds the addresses of the page and the download itself, so
  the list cannot send anybody elsewhere.
- Without internet it stays silent. "Check for a new version" says what is wrong.

### Updates

`update/install.rs` installs a version when the user says so, since 0.2.0:

1. It loads the package into `.Boxolotl-update` next to the app, and compares it with the
   SHA-256 that GitHub shows for the file. That finds damage on the way. It does not help
   against somebody who can publish versions in our name.
2. The package's own `install.sh --prepare` signs the new version there and starts all its
   programs once. The installed version is not touched, so nothing is lost if that fails.
3. When the user presses Restart, all machines are off or saved and no switch runs, the two
   apps change places with `renamex_np` and `RENAME_SWAP`, which is one step on APFS.
4. The old version's `boxolotl after-update` waits for the window to close and opens the new
   one. The new window removes the file `starting` when its interface works. If that does not
   happen and no window is there after 20 seconds, the two change back.

Apple's documentation does not say whether App Management in Privacy & Security lets an app
without a Team ID replace itself. On macOS 27.2.1 it does (2027-01-01, test 1 to test 2). If
macOS refuses, the old version stays, and the message says what to do.

## How replicas and moves work

One program on each Mac, connected by SSH, so nothing listens on the network.
The sender takes a snapshot, cuts each disk into blocks of 128 KB and sends the
ones whose checksum changed since the last time. The other Mac collects them in
a copy and puts it in place in one step at the end. A broken connection
therefore never harms the replica. When the two sides disagree about what is
there, all checksums are compared again.

## Milestones

### 1. Foundation: done

Everything in the table above exists. Tested without a Mac: the core, disk
formats against Windows' own VHD engine, and whole machine lives with a
simulated engine. Both engines run machines on a real Mac since 2026-12-30.

### 2. First real machines (next)

**Before anything else,** run these on a real Mac and write the answers here.
They show whether the defaults for processors and memory fit this Mac.

```sh
sysctl -n machdep.cpu.brand_string
sysctl -n hw.memsize
sw_vers
df -h /
xcodebuild -version    # only answers when all of Xcode is installed
```

**First goal: one ARM64 Linux ISO starts in a window.** Reached on 2026-12-30.

- [x] `install.sh` from `Boxolotl-mac.tar.gz` installs the app and lists this Mac's processors and memory
- [x] The app opens, and Settings shows Apple Virtualization as ready (2026-12-30, version 0.1.0 test 1)
- [x] An ARM64 Linux ISO starts and shows its screen (2026-12-30, test 2: Debian 13 for arm64
      shows its boot menu)
- [x] An installer for another processor is refused with a clear message (2026-12-30, test 2)

**Then the newest points of the brief,** which were only tested with simulated
machines.

- [x] A new machine suggests sensible processors and memory for this Mac (2026-12-30: 5 processors
      and 4 GB for Linux on a Mac with 16 GB)
- [x] A start that leaves macOS less than 4 GB asks first (2026-12-31, test 18)
- [ ] The Finder shows a machine as one file, and importing it still works

**Then everything else,** in this order. Each point is done when it works twice in
a row.

- [x] Linux installs from the ISO, restarts and has network (2026-12-30, Debian 13)
- [x] Text in a machine's window has a readable size, also in full screen (2026-12-30, test 3)
- [x] The zoom works with text-only Linux after a new start (2026-12-30, test 4). Its console keeps
      the rows and columns it started with
- [x] A Linux desktop fills the window after a resize (2026-12-30, test 10: Debian 13 with GNOME)
- [x] The zoom works with a Linux desktop (2026-12-30, test 10). GNOME needs about 2 seconds for it.
      Boxolotl passes the size on at once
- [x] Pause and resume (2026-12-30, test 3)
- [x] Save, then start again (2026-12-30, test 4: 149 MB in 1.1 seconds)
- [x] The guest agent answers, tells address and system, and shuts the guest down (2026-12-30, test 4)
- [ ] The guest's clock is right again after a long pause
- [x] The graphs of processor and memory show a line (2026-12-30, test 5)
- [x] Checkpoint while running, change a file, go back, the file is as before (2026-12-30, test 4, with
      memory)
- [x] macOS installs from Apple's image (2026-12-31, test 16, on Apple silicon)
- [x] Two machines on a private switch reach each other; different VLANs do not, also when the VLAN
      changes while they run (2026-12-30, test 5, with a clone)
- [x] Bursts between two machines pass: `sudo ping -q -f -l 50 -s 1400 -c 20000 <address>` (2026-12-30,
      test 6: no loss, 272 ms). In test 5 this froze the sender's adapter for good ("transmit queue 0
      timed out"), most likely because the switch's own socket only had macOS's 4 KB
- [ ] The same with a long load, `-c 2000000`. gvproxy has 4 MB too and still saw the freeze once in 15
      long runs (containers/gvisor-tap-vsock issue 617)
- [x] A machine keeps running when its window is closed (2026-12-30, test 8). Before, closing saved the
      machine: a helper program on the test Mac tells programs without windows to quit
- [x] A click on a machine's icon in the Dock opens its window, and Quit in the Dock asks first
      (2026-12-30, test 10)
- [x] The first start after an update finds its switch (2026-12-30, test 9). In test 8 it failed once
      with "The switch did not start"
- [x] Restarting the Mac saves running machines, and they continue afterwards, with the window open and
      with it closed (2026-12-30, test 9: 1.0 and 1.1 seconds)
- [x] The same for a machine whose window was not opened since its start (2026-12-30, test 9, 1.2 seconds).
      It had no icon in the Dock, so macOS did not wait for it and sent a signal during the save. A big
      machine would have been turned off
- [x] Each running machine has its icon in the Dock from the start, and a restart of the Mac shows one
      line "This Mac is shutting down" and no warning in its events (2026-12-30, test 10)
- [x] Settings shows the test version, build time and commit under About (2026-12-30, test 7)
- [x] Each machine has its own name in the Dock (2026-12-30, test 7)
- [x] After renaming a machine, the Dock shows the new name after the next start (2026-12-31, test 18)
- [x] Paste in a machine's window types the Mac's text, and Copy offers the text of a Linux console
      with the guest agent (2026-12-30, test 8)
- [ ] Paste a command with `& ' $ { } ~`, and with another keyboard layout than the American one
- [x] The clipboard is shared with a Linux desktop that has spice-vdagent (2026-12-30, test 10: GNOME, in
      both directions)
- [x] The clipboard is shared with a macOS guest, in both directions, with text and with a picture
      (2026-12-31, test 18)
- [x] The same after the guest restarted, and after Save and start (2026-12-31, test 18)
- [ ] A macOS machine that was saved by test 16 still starts
- [x] Windows 11 installs with QEMU and reaches the internet (2026-12-30, test 11: on the desktop less
      than an hour and a half after the test was published). What it needed:
      - The templates for the firmware's variables have new names or are gone: Boxolotl knows both names,
        and gives the firmware for PCs an empty store, which it formats itself
      - `tpm-tis-device` ends QEMU at the start on Apple silicon (QEMU issue 4663, open). With `ppi=off` it
        starts, but Windows on ARM does not accept that TPM. ARM machines only get a TPM if QEMU has
        `tpm-crb-device`. Look at this again when the fix is in a QEMU release
      - No Secure Boot firmware for ARM: a disc with an answer file turns off Setup's check for the TPM,
        Secure Boot and the processor. The user decides this for each machine
      - Windows on ARM has no driver for any of QEMU's network cards: the same disc installs the one from
        virtio-win.iso. If that fails, Setup's network page has an "Install driver" button. It installed
        by itself, and a PIN works without a TPM too
      - "Press any key to boot from CD or DVD" waits five seconds: Boxolotl presses Enter
- [x] Windows Update works, with a restart in between (2026-12-30, test 13)
- [x] A checkpoint of Windows, a change, and going back to it (2026-12-31, test 18)
- [x] Windows on ARM has a larger screen with the driver from virtio-win.iso (2026-12-30, test 14, in a
      Windows that was already installed). `ramfb` only does 800 x 600 and 1024 x 768. UTM's `virtio-ramfb`, which is both, is not in
      Homebrew's QEMU, and with two screens Windows sees two monitors. Others use `virtio-gpu-pci` alone
      on a Mac this way ([a guide](https://gist.github.com/avoidik/dbc7786365ad7f475a5166ab42d2f2f7))
- [x] A size chosen in Boxolotl is still there after Windows restarts (2026-12-31, test 16)
- [x] The size of Windows' screen changes while it runs (2026-12-31, test 16). Its own settings
      offer no sizes on ARM: with `virtio-gpu-pci` alone the lists are empty (seen in test 14, and
      [by others](https://github.com/virtio-win/kvm-guest-drivers-windows/issues/969)). How it works:
      - Boxolotl passes QEMU a second viewer connection (`getfd`, `add_client`), which needs no password,
        and sends `SetDesktopSize` over it. The driver hears of a new monitor size
      - Only a program in the person's session can make Windows use it. The helper from virtio-win.iso
        (`vgpusrv.exe`, `viogpuap.exe`) runs on ARM but finds no screen: it stops at the first display
        that is not from virtio (its log in test 15, 2026-12-31, and its source)
      - So Boxolotl has its own, `crates/boxolotl-core/src/windows/screen.cs`. "Install screen driver"
        builds it with the compiler in Windows and starts it at every sign-in. It asks the driver for the
        wanted size and sets it with `SetDisplayConfig` ([glov does the same with this
        driver](https://github.com/akunzai/glov/pull/83))
      - Widths must be divisible by 8, or the driver draws them slanted
        ([found by glov](https://github.com/akunzai/glov/pull/73))
- [ ] The same with a Linux desktop in QEMU, which needs no helper
- [x] The clipboard is shared with Windows, in both directions (2026-12-31, test 21)
- [x] The same after Windows restarted, without starting anything (2026-12-31, test 21)
- [x] A copied screenshot goes to Windows and can be pasted in Paint (2026-12-31, test 22). It was there
      all the time: ⌘V only typed text, and the Explorer only pastes files
- [x] Pictures go both ways between the Mac and Windows (2026-12-31, test 23)
- [x] A picture from the Mac can be pasted on Windows' desktop, where it becomes a file (seen on 2027-01-01)
- [ ] A picture that macOS offers as HEIC only, as with HDR, goes over
- [x] Windows shows its screen in Boxolotl's own window (2026-12-31, test 20)
- [x] Clicks, dragging, scrolling, keys and full screen work there (2026-12-31, test 21). In test 20 no
      click arrived: each event of the mouse was asked for its key, which raises an exception on macOS
- [x] Windows follows the size of that window (2026-12-31, test 21)
- [x] The zoom works in that window (2026-12-31, test 21)
- [x] Closing that window keeps Windows running, and it opens again from the Dock (2026-12-31, test 21)
- [ ] Windows starts again with the small screen after Large screen is turned off
- [ ] A new Windows installation has that driver from the start
- [x] QEMU machines have sound (2026-12-30, test 14, with Windows)
- [ ] macOS says why it asks about the local network (`NSLocalNetworkUsageDescription`, written, test 26)
- [x] A forwarded port leads from this Mac to a server in a Linux machine (2026-12-31, test 26, with
      Fedora). Fedora's firewall had to let the port through first
- [x] The same from a phone, with the Mac's firewall on (2026-12-31, test 26)
- [ ] A new ready-made Fedora with a desktop lets such a port through by itself (test 27)
- [ ] The overview says so when the machine's firewall blocks a port (test 27)
- [ ] The same with Windows in QEMU
- [x] Ports open and close while the machine runs, and one that is taken is shown in the overview. Two
      machines cannot have the same one (2027-01-01, test 32)
- [ ] The machine is found without a guest agent, through macOS's list of addresses
- [x] A template from a ready-made Linux makes a second machine that starts (2027-01-01)
- [x] That machine has its own host name and address while both run (2027-01-01, Fedora with a desktop)
- [ ] It also has its own SSH keys
- [x] A copy of a Debian that was installed by hand runs beside the original, with an address of its own
      (2026-12-31, test 28). Host name and SSH keys are the same in both, as described
- [x] A template from a Debian that was installed by hand makes a machine that starts and has an address
      (2027-01-01)
- [ ] Saving a template and making a machine from it take seconds on APFS (test 28)
- [ ] A template from Windows after Sysprep, and one from macOS
- [x] A USB stick goes to a Linux machine with Apple's engine, which reads and writes it, and comes back
      to the Mac after Disconnect (2027-01-01, Debian 13)
- [x] It also comes back when the machine is shut down without Disconnect (2027-01-01)
- [x] Windows in QEMU takes a USB stick too, shows it in Explorer and ejects it (2027-01-01, test 31. It failed
      with test 30)
- [x] After that, the stick can be disconnected, and Windows shuts down (2027-01-01, test 31)
- [ ] macOS asks for the password once, with the names of the drive and the machine (test 29)
- [ ] A stick that is pulled out is gone from the overview within half a minute (test 29)
- [x] An older Linux machine keeps its network after USB drives were turned on (2027-01-01, Debian 13)
- [x] The Mac stays awake while a machine works (2026-12-30, test 13: `pmset -g assertions | grep "virtual
      machine"` shows the machine's name)
- [x] It may sleep again when the machine is paused (2026-12-30, test 13: the line is gone)
- [ ] The same when the machine is off, or when that is turned off in Settings
- [ ] The settings of a QEMU machine say that it only writes to the drive: on a Mac, QEMU calls `fsync` and
      never `F_FULLFSYNC` (written, test 32)
- [x] Windows still starts, with its screen and clipboard, now that `-qmp` replaces `-mon`, which QEMU
      11.1 calls deprecated (2027-01-01, test 32)
- [x] "Change size" makes the 64 GB disk of a machine 80 GB, and refuses to cut into its last partition
      (2027-01-01, test 31. It did not work before test 31)
- [x] Debian takes the new space as the guide says: its swap partition moves to the end, then the system
      grows from 59 to 75 GB (2027-01-01)
- [x] A ready-made Ubuntu takes the new space by itself at the next start (2027-01-01, test 32: 77 GB)
- [x] A new ready-made Fedora uses its whole disk by itself (2027-01-01)
- [x] An exported machine is imported as a copy, and the copy starts (2027-01-01, test 32)
- [x] A second copy gets a number behind its name (2027-01-01, 0.1.0)
- [x] Real exports from Hyper-V are read like Hyper-V describes them (2027-01-01, Windows 11 build 26300): a
      generation 1 machine with a checkpoint, off and running, generation 2 with a TPM and with every rule of
      an adapter, and a Debian, off and saved. The file systems have no errors, checkpoints included
- [x] Hyper-V accepts the VHD and VHDX that Boxolotl writes, and Debian starts in Hyper-V from a VHDX that
      Boxolotl made of Debian's QCOW2 image (2027-01-01)
- [x] The disk tools work on a Mac (2027-01-01, 0.2.0): `scripts/try-disks.sh` creates, converts, resizes,
      compacts, merges and reconnects raw, VHD and VHDX disks with the real command, and compares every byte.
      Two disks with checkpoints that Hyper-V made are among them
- [ ] The same in the window
- [x] A generation 1 machine exported from Hyper-V, with its `.vmcx` file and a checkpoint, is imported and
      starts on a Mac from its BIOS. Its disk counts its starts and went on with the right number
      (2027-01-01, 0.2.0 test 3)
- [x] The same machine with its serial port (2027-01-01, test 4). In test 3, QEMU refused to start: the socket
      was in the machine's folder, and macOS takes no path beyond 103 bytes. It is in the folder for sockets
      now
- [x] A Debian exported from Hyper-V is imported and starts on a Mac, in about 20 seconds (2027-01-01, test 5).
      In tests 3 and 4 the firmware hung, like that of every new machine for Intel with UEFI and QEMU 11.2:
      this version comes without a template for the firmware's variables, and an empty file is not enough.
      Boxolotl writes its headers now
- [x] A QEMU machine whose adapter has no switch does not complain (2027-01-01, test 6). Before, Debian's
      driver waited for packets that QEMU kept ("transmit queue 0 timed out"). The adapter's link is down
      now, like without a cable
- [ ] Secure Boot for Intel really checks what starts. QEMU's firmware comes without keys, so it lets
      everything start. Boxolotl would have to put Microsoft's certificates into its variables
- [x] An old system starts from a BIOS: FreeDOS 1.4 from its LiveCD (2027-01-01, 0.2.0 test 5 or 6)
- [ ] One starts from a floppy. Before test 32, QEMU refused to start with a floppy
- [x] macOS 26: machines on an external switch get an address from the router (2026-12-31, test 23). In
      test 21, Debian got none within a minute after its VLAN was taken away. In test 22 it did not start:
      macOS 27 lists the connections of the Mac for every program, and Boxolotl took that for the
      permission to use Apple's bridge. It now asks for its own entitlement, and otherwise uses its own
      switch
- [x] A ready-made Ubuntu starts, takes the user and the password, fills its disk and has an address
      (2026-12-31, test 22)
- [ ] The same with an SSH key, and with an answering guest agent
- [x] Its first start ends with a clean screen that asks for the name (2026-12-31, test 23)
- [x] A ready-made Ubuntu installs its desktop, where the network, Firefox and the shared clipboard work in
  both directions (2026-12-31, test 24)
- [x] A ready-made Fedora shows the bar until its desktop is there, where the network, Firefox and the shared
  clipboard work in both directions (2026-12-31, test 25). In test 24, kmscon's login covered the bar.
- [x] It goes on after a restart in the middle (2026-12-31, test 25: Fedora)
- [x] Fedora installs its desktop and starts it (2026-12-31, test 24: about 10 minutes)
- [x] A ready-made Fedora starts and takes the user and the password (2026-12-31, test 24)
- [x] macOS 26: this Mac and two machines on an internal switch reach each other (2027-01-01, macOS 27.2)
- [ ] A limit on a drive or an adapter works while the machine runs
- [ ] With a second Mac: replicate, test failover, failover and hand over
- [ ] With a second Mac: move a running machine there
- [ ] Killing a `boxolotl-vm` process is shown as an interruption and the machine starts again
- [x] Logging out saves machines, logging in starts them (2027-01-01, test 32)

### 3. A release others can use

- [ ] `install.sh` signs with the Developer ID of an Apple developer account ([how](SIGNING.md)), and
      machines still start under their own names in the Dock
- [ ] `notarize.sh` gets Apple's approval, and the result opens on a Mac without a warning
- Ask Apple for the `com.apple.vm.networking` entitlement (external switches before macOS 26)
- [x] The code is under the Apache License 2.0, and the app holds the licences of its parts
- [x] "Check for a new version" finds a newer one, and its button opens the page (2027-01-01: test 32 found 0.1.0)
- [ ] The notice also comes by itself
- [ ] Settings has the choice between Release and Beta: with Beta, 0.2.0 or newer finds a test version, and
      with Release it does not
- [x] Updates that install themselves (2027-01-01, 0.2.0 test 1 to test 2): macOS lets Boxolotl replace itself
- [x] After such an update the machines start, and Restart refuses while one is on (2027-01-01, Linux and Windows)
- Measured goals: window ready in under 1 second, a start request reaches the engine in under 300 ms, a checkpoint pauses a disk-only machine for under 200 ms, idle app under 1% processor

### 4. Closer to Hyper-V

Works on a Mac:

- External and internal switches
- Screens of QEMU machines in Boxolotl's own window
- A shared clipboard with Windows
- Machines from Hyper-V with their settings, and machines with a BIOS
- VHD and VHDX: create, convert, resize, compact, merge and reconnect
- USB sticks and drives handed to a guest

Written, and tested without a Mac:

- External and internal switches for QEMU machines
- Limits for drives, weight for processors, pictures of the screen
- Replicas on another Mac, and moving machines there

Still open:

- Other USB devices
- End a QEMU that a crashed worker left behind at once, not only at the next start

### 5. Beyond Hyper-V

Works on a Mac:

- Ready-made machines with Ubuntu Server, with a name, a user and a password from the
  start (cloud-init)
- The same with Fedora, and both with a desktop, which the machine installs at its first
  start
- Port forwarding on NAT switches

Written, and tested without a Mac:

- An SSH key for these machines
- Templates: a machine of your own as the start of new ones

## How changes are checked

`cargo test` includes two pretend Macs that replicate and move machines between
each other. It runs on Windows and on a Mac in GitHub Actions, which also builds
the app. GitHub's Macs cannot run virtual machines, so releases also need the
list of milestone 2 on a real one.

They do have a real QEMU, which starts with the options of every kind of machine
without running it. The test fails when QEMU calls one of them deprecated, which is the
warning before a later version drops it.

`scripts/cross/package.sh` builds the Mac app on Linux, for example in Ubuntu on
a Windows PC. It uses the linker that comes with Rust and nothing from Apple.
The linker cannot tell whether macOS really has every function the programs use,
so a new build counts only after it has started on a Mac.
