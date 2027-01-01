<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/Logo%20horizontal%20for%20dark%20backgrounds.png">
    <img src="assets/brand/Logo%20horizontal%20for%20light%20backgrounds.png" width="420" alt="Boxolotl">
  </picture>
</p>

A virtual machine manager for the Mac that works the way Hyper-V Manager does, written
in Rust. Run Linux, macOS and Windows machines, take checkpoints, connect them with
switches, keep replicas on another Mac, and bring your machines over from Hyper-V.

**[boxolotl.thermozen.xyz](https://boxolotl.thermozen.xyz)** has the download, and
**[a demo](https://boxolotl.thermozen.xyz/demo/)** of the window with made-up machines that runs in
your browser.

> **Early.** Linux, Windows 11 and macOS machines work, but so far Boxolotl has only been
> tried on one MacBook Air. Keep a copy of everything that matters to you outside your
> machines. What is tested and what is not is in
> [the plan](docs/PLAN.md#2-first-real-machines-next).

- **Fast.** Linux and macOS run on Apple's own Virtualization framework. Copies and
  checkpoints are there at once, and take no extra space until something changes.
- **Ready in minutes.** Ubuntu and Fedora come ready-made, with a desktop if you like.
- **Windows 11 too,** with QEMU: sound, a screen that follows its window, and a shared
  clipboard.
- **Networks like in Hyper-V:** external, internal, private and NAT switches, VLANs,
  limits and forwarded ports.
- **No account and no tracking.** Boxolotl asks GitHub once a day whether a newer version
  is out, and you can turn that off. Otherwise it only downloads what you ask for.

## Install

You need a Mac with Apple silicon and macOS 14 or newer.

Download `Boxolotl-mac.tar.gz` from the newest version under
[Releases](https://github.com/not-ilyaas/Boxolotl/releases). Open the file in Downloads so
that it unpacks, then run this in Terminal:

```sh
bash ~/Downloads/Boxolotl/install.sh
```

It copies Boxolotl to Applications, signs it on your Mac and opens it. The
signing is needed because no registered developer has signed the app, and macOS
only lets signed programs run virtual machines.

Install a newer version the same way, after you shut down your machines and quit
Boxolotl. Your machines and settings stay. Boxolotl tells you when one is out. You can
also look yourself: choose "Check for a new version" at the bottom of Settings.

**From the source,** you also need Apple's command line tools and
[Rust](https://rustup.rs) 1.89 or newer:

```sh
xcode-select --install       # only if you do not have the tools yet
git clone https://github.com/not-ilyaas/Boxolotl.git
cd Boxolotl
./scripts/bundle.sh
open dist/Boxolotl.app
```

The Mac stays awake while a machine works, so that a long installation is not
interrupted. You can turn that off in Settings. The screen still turns off, and
closing the lid still puts the Mac to sleep.

If a machine does not start, look at `worker.log` in its folder. The folder is at
the bottom of the machine's overview. If that does not help,
[tell us](https://github.com/not-ilyaas/Boxolotl/issues).

GitHub Actions builds the same app. macOS blocks a downloaded copy until you run
`xattr -dr com.apple.quarantine Boxolotl.app`. With an Apple developer account that
is not needed: see [Signing Boxolotl](docs/SIGNING.md).

### Linux

Choose Ubuntu or Fedora under System in the New machine window. Boxolotl downloads the
disk that they publish, checks it against their list, and makes your user. There is no
installation. When the machine shows "login:", sign in in its window, or over SSH with
the address in the machine's overview:

```sh
ssh anna@192.0.2.10        # your user name and the machine's address
```

These systems show text only. The first start takes a little longer, because Ubuntu
also installs its guest agent then. The download stays in
`~/Library/Application Support/Boxolotl/Downloads`, so the next machine is quicker.
Delete it whenever you like.

Turn on "With a desktop" for Ubuntu Desktop or Fedora Workstation. The machine
downloads and installs it at its first start, which can take 10 to 30 minutes. Its
window shows how far that is. The machine then starts again and asks for your password.
You can shut it down before that, and it goes on at the next start. It needs a network,
a disk of 25 GB or more, and runs well with 6 GB of memory (Fedora: 4 GB). If the
desktop cannot be installed, `/var/log/boxolotl-desktop.log` in the machine says why.

For another distribution, choose "Install it myself" and an ARM64 installer image.

### Windows 11

1. Run `brew install qemu` in Terminal.
2. Download Windows 11 for ARM from
   [Microsoft](https://www.microsoft.com/software-download/windows11arm64). You need
   your own licence.
3. Download the drivers,
   [virtio-win.iso](https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso).
   Windows has none for the network adapter.
4. Make a new Windows machine with both files.
5. When Windows is installed, shut it down. In the machine's settings under Screen
   and sound, turn on Large screen. The driver for it is already in Windows if
   virtio-win.iso was in a drive during the installation. Otherwise, open the disc
   "Boxolotl" in Windows first and run "Install screen driver".
6. To change the size of the screen while Windows runs, run "Install screen driver"
   once in Windows, with virtio-win.iso in a drive. It also builds and installs a
   small helper that follows the new size. Windows then fills its window when you
   resize it, and has a zoom in the View menu. If Windows does not follow, the
   helper's notes in `%LOCALAPPDATA%\Boxolotl\screen.log` say why.
7. To copy and paste between your Mac and Windows, open the disc "Boxolotl" in Windows
   and run "Install clipboard", with virtio-win.iso in a drive. It installs a driver
   and builds a small helper. Afterwards, ⌘X, ⌘C and ⌘V work in Windows like Ctrl+X,
   Ctrl+C and Ctrl+V. Where nobody is signed in, ⌘V types the text instead.

If the large screen stays black for more than a few minutes, turn it off again.

Text, formatted text and pictures go over, up to 32 MB at once, while you use the
machine's window. Copied files do not, except for a single picture, which arrives as
the picture itself. macOS may then ask once whether Boxolotl may read that folder.
In Windows, a picture from the Mac can also be pasted into a folder or on the desktop.
It becomes a file then, and the helper keeps its own copy of that file in
`%LOCALAPPDATA%\Boxolotl\Pictures` until you paste another picture an hour or more
later. On the Mac, paste a picture from Windows into a program, such as Notes.

The helper needs a Windows account that is an administrator, as the first one is. If it
does not work, its notes in `%LOCALAPPDATA%\Boxolotl\clipboard.log` say why. "Remove
clipboard" on the same disc removes it again.

⌘ is the Windows key, and ⌥ is Alt. Keys that a Mac does not have, such as
Ctrl+Alt+Delete, are in the Keys menu of the machine's window. If the window does not
work, choose Open in Screen Sharing in the machine's menu in Boxolotl, or run
`boxolotl screen-sharing Windows`.

QEMU has no Secure Boot for ARM guests, and its TPM does not work on Apple silicon
yet ([QEMU issue 4663](https://gitlab.com/qemu-project/qemu/-/issues/4663)). Windows
Setup refuses such a machine, so Boxolotl can turn off that check with a small
disc of its own. You decide this when you make the machine. Microsoft does not
support Windows 11 without a TPM and Secure Boot: some updates may not install, and
features that need a TPM, such as Windows Hello, may not work.

### macOS

1. Make a new macOS machine. Boxolotl downloads macOS from Apple by itself.
2. To copy and paste between both Macs, start the machine and choose Edit > Set Up
   Shared Clipboard in its window. The virtual Mac gets a disc named "Boxolotl": open
   it there and double-click "Install Clipboard". If that does nothing, run
   `bash /Volumes/Boxolotl/Install*` in the virtual Mac's Terminal. This needs macOS
   15 or newer on your Mac.

The clipboard is only shared while you use the machine's window. If it does not work,
the helper's notes in `~/Library/Logs/Boxolotl Clipboard.log` in the virtual Mac say
why. "Remove Clipboard" on the same disc removes the helper again.

### Use a USB drive in a machine

> This is new, and was only tried on one Mac with one stick. It works with Linux. With Windows
> it fails in test version 30 and older ("Broken pipe"), and the machine then only turns off with
> "Turn off". Start with a stick that has nothing important on it.

Plug the stick or drive into your Mac, start the machine, and choose "Connect a USB drive"
in its menu. The machine gets the whole drive, as if it were plugged into it:

- Your Mac cannot use the drive until you disconnect it, or until the machine is off.
- The machine can change and erase everything on it. Turn on "Only read it" to prevent that.
- macOS asks for the password of an administrator. Boxolotl does not see it.
- Eject the drive in the machine first, then choose "Disconnect" in its overview.
- A machine with a USB drive cannot be saved. When you shut down your Mac, it shuts the
  machine down instead of saving it.

Boxolotl never offers the disk that macOS runs from. Machines with Apple's engine need
macOS 15 for this. Those from before test version 29 first need "Take USB drives while it
runs" in their settings under Disks, and then have to be shut down and started again.

This is for sticks and drives only. Other USB devices, such as cameras or security keys,
do not work yet.

### Use a server in a machine

A machine on Default Switch has an address that only your Mac knows. To reach a server
in it from other devices too, open the machine's settings, choose Network and then
"Forward a port". For example, port 8080 of this Mac can lead to port 80 in the machine.
The machine's overview then shows the address for your Mac and the one for other devices,
or what is wrong. This also works while the machine runs.

macOS may ask whether Boxolotl may find devices on local networks. Allow it: the machine
is on such a network. If the Mac's firewall is on, macOS may also ask about incoming
connections. "Only this Mac" keeps other devices out.

The system in the machine can have a firewall of its own. If the overview says that it
blocks the port, allow it there. In Fedora, for port 8000:

```sh
sudo firewall-cmd --permanent --add-port=8000/tcp
sudo firewall-cmd --reload
```

### Templates

Set up a machine once the way you like it, shut it down, and choose "Save as template"
in its menu. "New" then has "Template" next to Linux, macOS and Windows. New machines from
it are there in seconds and, on your Mac's own disk, take no extra space until they change.
Each one is independent: you can change or delete the original, the template and the other
machines.

What the copies share depends on the system:

- **Ready-made Ubuntu and Fedora** get a host name and SSH keys of their own when they first
  start. The user and the password stay the same. A clone gets its own as well.
- **Linux you installed yourself** keeps its host name, users and SSH keys. Where the
  network address comes from the machine id, as in Ubuntu Server, copies would also get the
  same address. Run this right before you shut the machine down, and each copy makes a new id:

  ```sh
  sudo truncate -s 0 /etc/machine-id
  ```

- **Windows** has to be [prepared with Sysprep](https://learn.microsoft.com/en-us/troubleshoot/windows-server/setup-upgrade-and-drivers/windows-installations-disk-duplication)
  first, which Microsoft requires. It removes what makes this Windows unique, so take a
  checkpoint before, and go back to it when the template is saved. Run this in Windows as an
  administrator:

  ```bat
  C:\Windows\System32\Sysprep\sysprep.exe /generalize /oobe /shutdown
  ```

  Each new machine asks Windows' first questions again and needs its own licence.
- **macOS** keeps its users, passwords and computer name.

A template holds everything that is on the machine's disk, including saved passwords and
keys. Forwarded ports and discs in the drives stay with the original.

## The command

```sh
sudo ln -s /Applications/Boxolotl.app/Contents/MacOS/boxolotl /usr/local/bin/boxolotl
boxolotl new Web --guest linux --iso ~/Downloads/debian.iso --memory 4
boxolotl new Web2 --ready ubuntu --user anna --ssh-key ~/.ssh/id_ed25519.pub
boxolotl new Desk --ready fedora --user anna --desktop
boxolotl template-save desk "Fedora desktop"          # when it is off
boxolotl new Desk2 --template "Fedora desktop"
boxolotl start web
boxolotl drives                                      # USB drives of this Mac
boxolotl connect-drive web disk4 --read-only
boxolotl checkpoint web "Before update"
boxolotl set web processor.weight=50 nics.0.policy.max_mbps=100
boxolotl import ~/Exports/Server --guest windows     # from Hyper-V
boxolotl replicate web me@studio.local --every 15
boxolotl send web me@studio.local                    # move it there
boxolotl update                                      # is a newer version out?
boxolotl --help
```

Commands that delete or replace something ask first. In scripts, add `--yes`.

## Work on it

```sh
cargo test                   # on any system, with a simulated engine
./scripts/bundle.sh          # on a Mac: makes dist/Boxolotl.app
./scripts/cross/package.sh   # on Linux: makes dist/Boxolotl-mac.tar.gz (a number after it marks a test version)
```

To work on the interface in a browser, on any system:

```sh
cargo build -p boxolotl-vm
cargo run -p boxolotl-core --example dev_server
```

Please read [how to work on Boxolotl](CONTRIBUTING.md) before you send in a change.

## More

- [Development plan](docs/PLAN.md)
- [Hyper-V's features and where Boxolotl stands](docs/PARITY.md)
- [Signing Boxolotl](docs/SIGNING.md)
- [Report a weakness](SECURITY.md)

Boxolotl learned from [UTM](https://github.com/utmapp/UTM),
[vmnet-helper](https://github.com/nirs/vmnet-helper) (switches) and
[dissect.hypervisor](https://github.com/fox-it/dissect.hypervisor) (Hyper-V's
settings files). It is not connected
to Microsoft or Apple; Hyper-V is a trademark of Microsoft.

## Licence

Copyright 2026 not-ilyaas. Boxolotl is under the [Apache License 2.0](LICENSE): you may use,
change and share it, also for money, if you keep the licence and say what you changed. The
licence does not cover the name and the logo. The parts it is built from have
[licences of their own](THIRD-PARTY-LICENCES.txt).
