<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/Logo%20horizontal%20for%20dark%20backgrounds.png">
    <img src="assets/brand/Logo%20horizontal%20for%20light%20backgrounds.png" width="420" alt="Boxolotl">
  </picture>
</p>

A virtual machine manager for the Mac that works the way Hyper-V Manager does, written
in Rust. Run Linux, macOS and Windows machines, take checkpoints, connect them with
switches, keep replicas on another Mac, and bring your machines over from Hyper-V.

**[boxolotl.thermozen.xyz](https://boxolotl.thermozen.xyz)** has the download,
**[a guide](https://boxolotl.thermozen.xyz/guide/)** and
**[a demo](https://boxolotl.thermozen.xyz/demo/)** of the window with made-up machines that runs in
your browser.

> **Early.** Linux, Windows 11 and macOS machines work, but so far Boxolotl has only been
> tried on one MacBook Air. Keep a copy of everything that matters to you outside your
> machines. See [what does not work yet](https://boxolotl.thermozen.xyz/guide/limits.html).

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

Boxolotl tells you when a newer version is out, and installs it when you press Install.
Your machines and settings stay. You can also look yourself: choose "Check for a new
version" at the bottom of Settings. Version 0.1.0 only tells you: install the next one
like the first, after you shut down your machines and quit Boxolotl.

**From the source,** you also need Apple's command line tools and
[Rust](https://rustup.rs) 1.89 or newer:

```sh
xcode-select --install       # only if you do not have the tools yet
git clone https://github.com/not-ilyaas/Boxolotl.git
cd Boxolotl
./scripts/bundle.sh
open dist/Boxolotl.app
```

GitHub Actions builds the same app. macOS blocks a downloaded copy until you run
`xattr -dr com.apple.quarantine Boxolotl.app`. With an Apple developer account that
is not needed: see [Signing Boxolotl](docs/SIGNING.md).

## Use it

The [guide](https://boxolotl.thermozen.xyz/guide/) has a short page for each topic:

- Begin with the [first steps](https://boxolotl.thermozen.xyz/guide/start.html), then
  [Linux](https://boxolotl.thermozen.xyz/guide/linux.html),
  [Windows 11](https://boxolotl.thermozen.xyz/guide/windows.html) or
  [macOS](https://boxolotl.thermozen.xyz/guide/macos.html).
- [Checkpoints](https://boxolotl.thermozen.xyz/guide/checkpoints.html),
  [networks](https://boxolotl.thermozen.xyz/guide/networks.html),
  [USB drives](https://boxolotl.thermozen.xyz/guide/usb.html),
  [copies and templates](https://boxolotl.thermozen.xyz/guide/copies.html),
  [disks and Hyper-V](https://boxolotl.thermozen.xyz/guide/disks.html) and
  [a second Mac](https://boxolotl.thermozen.xyz/guide/macs.html).
- [When something goes wrong](https://boxolotl.thermozen.xyz/guide/problems.html), and
  [your data](https://boxolotl.thermozen.xyz/guide/data.html): where it is, backups, and how to
  remove Boxolotl.

Its text is in [`site/guide`](site/guide), and corrections are welcome.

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
boxolotl update                                      # is a newer version out? --install gets it
boxolotl update --channel beta                       # also hear of versions that are still being tested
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
