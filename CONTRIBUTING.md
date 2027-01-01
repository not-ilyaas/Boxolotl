# Working on Boxolotl

Thank you for looking at the code. For anything larger than a small fix, please
open an issue first, so that nobody writes something that does not fit.

## Rules

- **Original code only.** Do not copy or decompile code, icons or branding from
  Microsoft, Parallels or anyone else who does not allow it. Code from open source
  projects needs a licence that fits, and a mention of where it is from.
- **Only real functions.** Look up Apple's current documentation before you use one.
- **Never fake a feature.** If a Mac cannot do something that Hyper-V can, the app
  and [the list of features](docs/PARITY.md) say so.
- **Never delete or overwrite a disk without asking.**
- **Say what happened.** A message tells the person in front of the Mac what is wrong
  and what they can do about it.

## Try your change

```sh
cargo test
cargo clippy --workspace --all-targets -- -D warnings
```

The tests run on every system, with simulated machines. What touches Apple's
Virtualization framework or QEMU also has to be tried on a real Mac with Apple
silicon. Please write in your pull request what you tried, and on which macOS.

If you add or update a crate, run `node scripts/licences.mjs`. It collects the
licences of everything that is built into the programs.

`node scripts/site.mjs <folder>` puts the website together. Its demo is the window from
`app/ui` with made-up answers from `site/demo/demo.js`. When the window asks for something
new, the demo needs an answer for it too.

Each page of the guide is a file in `site/guide` with only its text. The script adds the
rest and stops at links that lead nowhere. A new page also needs a place in the list in
`scripts/site.mjs`. When you change how something works, change the guide with it, and say
there when nobody has tried it on a real Mac yet.

[The development plan](docs/PLAN.md) explains how the parts fit together.

## Licence

Boxolotl is under the [Apache License 2.0](LICENSE). What you send in for it is under
the same licence, as section 5 of the licence says.
