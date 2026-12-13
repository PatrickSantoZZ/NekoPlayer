# Contributing to NekoPlayer

Thanks for helping! Please read this before you open a pull request.

## Your rights in your contribution

NekoPlayer is licensed under the
[PolyForm Noncommercial License 1.0.0](LICENSE.md). By submitting a
contribution (code, translations, artwork, documentation), you agree that:

1. You wrote it yourself, or you have the right to submit it.
2. You grant PatrickSantoZZ, the NekoPlayer maintainer, a perpetual,
   worldwide, non-exclusive, royalty-free, irrevocable license to use,
   modify, distribute and sublicense your contribution, and to relicense it
   under other terms in the future.
3. Your contribution is made available to everyone else under NekoPlayer's
   license.

Point 2 keeps the project in one hand. It lets the license be adjusted
later, and it lets the maintainer accept voluntary donations without any
question about contributed code.

## What not to submit

- **Licensed third-party files:** Android Emulator binaries, system images,
  `libhoudini`, `libndk_translation`, Google apps, or anything else you may not
  redistribute. NekoPlayer downloads such parts on the user's machine, with the
  user's consent. See [BUILDING.md](BUILDING.md).
- **Anti-cheat or Play Integrity workarounds,** including copied certified
  device fingerprints.
- **Telemetry, ads or tracking** of any kind.
- **Default keyboard shortcuts.** Users set their own.

## Guidelines

- Run `cargo test --workspace` before you open a pull request.
- Keep NekoPlayer portable. Write only below the folder that holds the exe
  (use `neko_paths::Layout`), never to AppData, ProgramData or the registry.
- Put every UI text in **both** `crates/neko-i18n/locales/en.ftl` and `de.ftl`.
  A test checks that both files have the same keys.

## Translations

To add a language, copy `crates/neko-i18n/locales/en.ftl` to `<code>.ftl`,
translate the values, and add the language to `Language` in
`crates/neko-i18n/src/lib.rs`.
