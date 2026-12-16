<p align="center">
  <img src="port/assets/icon.png" alt="" width="128" height="128">
</p>

<h1 align="center">RSCode</h1>

<p align="center">
  Visual Studio Code, rebuilt in Rust
</p>

<p align="center">
  <a href="https://github.com/rokartur/rscode/releases/latest"><b>Download</b></a>
  &nbsp;·&nbsp;
  <a href="#benchmark">Benchmark</a>
  &nbsp;·&nbsp;
  <a href="#coverage">Coverage</a>
  &nbsp;·&nbsp;
  <a href="#translation">Translation</a>
  &nbsp;·&nbsp;
  <a href="#build">Build</a>
</p>

![RSCode with the VS Code source open, dark theme](port/assets/screenshot.png)

VS Code 1.151.0 rebuilt as a native app in Rust on [GPUI](https://www.gpui.rs). The workbench, editor and services are Rust; extensions run unchanged in VS Code's own extension host, on Bun. Same look, keyboard, mouse, settings and extension API, checked part by part against the upstream source. Not a fork: this repository holds the port only, and VS Code is a plain checkout of its release tag that the build reads and never edits.

Extensions come from Open VSX, and more VS Code galleries can be added as stores.

Builds for macOS, Linux and Windows.

> [!WARNING]
> Download RSCode only from the [official releases](https://github.com/rokartur/rscode/releases) or [rscode.app](https://rscode.app). `rscode.dev` and `rscode.org` are not affiliated with this project in any way: do not download or run any files from those domains.

## Benchmark

[Compare RSCode with VS Code and Zed in the latest release notes](https://github.com/rokartur/rscode/releases/latest).

## Coverage

<!-- coverage:start -->
![647 of 677 items done. 412 of the 442 parts of VS Code 1.151.0 the port covers match upstream 1:1.](port/assets/coverage.svg)

The [ledger](port/ledger.md) tracks 442 parts and 235 milestone tasks. A part matches VS Code 1:1 when upstream tests or a named check against VS Code pass. The count excludes 156 parts left out by design.

<details><summary>30 parts with open gaps · Area and milestone details</summary>

Each part counts once, even when several issues describe its gaps.

- `workbench/contrib/webview` · 7 gaps · [#595](https://github.com/rokartur/rscode/issues/595), [#444](https://github.com/rokartur/rscode/issues/444), [#414](https://github.com/rokartur/rscode/issues/414), [#402](https://github.com/rokartur/rscode/issues/402), [#366](https://github.com/rokartur/rscode/issues/366), [#14](https://github.com/rokartur/rscode/issues/14)
- `editor/browser` · 5 gaps · [#526](https://github.com/rokartur/rscode/issues/526), [#477](https://github.com/rokartur/rscode/issues/477), [#455](https://github.com/rokartur/rscode/issues/455), [#421](https://github.com/rokartur/rscode/issues/421), [#420](https://github.com/rokartur/rscode/issues/420)
- `workbench/contrib/terminal` · 3 gaps · [#748](https://github.com/rokartur/rscode/issues/748), [#417](https://github.com/rokartur/rscode/issues/417), [#99](https://github.com/rokartur/rscode/issues/99)
- `platform/files` · 2 gaps · [#631](https://github.com/rokartur/rscode/issues/631), [#301](https://github.com/rokartur/rscode/issues/301)
- `workbench/contrib/codeEditor` · 2 gaps · [#370](https://github.com/rokartur/rscode/issues/370), [#326](https://github.com/rokartur/rscode/issues/326)
- `workbench/parts/editor` · 2 gaps · [#601](https://github.com/rokartur/rscode/issues/601), [#341](https://github.com/rokartur/rscode/issues/341)
- `workbench/parts/titlebar` · 2 gaps · [#282](https://github.com/rokartur/rscode/issues/282), [#564](https://github.com/rokartur/rscode/issues/564)
- `workbench/services/themes` · 2 gaps · [#367](https://github.com/rokartur/rscode/issues/367), [#336](https://github.com/rokartur/rscode/issues/336)
- `workbench/services/views` · 2 gaps · [#464](https://github.com/rokartur/rscode/issues/464), [#634](https://github.com/rokartur/rscode/issues/634)
- `extension/typescript-language-features` · 1 gap · [#422](https://github.com/rokartur/rscode/issues/422)
- `mainthread/MainThreadTextEditors` · 1 gap · [#601](https://github.com/rokartur/rscode/issues/601)
- `mainthread/MainThreadTreeViews` · 1 gap · [#241](https://github.com/rokartur/rscode/issues/241)
- `platform/dialogs` · 1 gap · [#394](https://github.com/rokartur/rscode/issues/394)
- `platform/environment` · 1 gap · [#352](https://github.com/rokartur/rscode/issues/352)
- `platform/launch` · 1 gap · [#161](https://github.com/rokartur/rscode/issues/161)
- `platform/markdown` · 1 gap · [#454](https://github.com/rokartur/rscode/issues/454)
- `platform/window` · 1 gap · [#393](https://github.com/rokartur/rscode/issues/393)
- `platform/workspaces` · 1 gap · [#368](https://github.com/rokartur/rscode/issues/368)
- `seam/bun-runtime` · 1 gap · [#226](https://github.com/rokartur/rscode/issues/226)
- `workbench/contrib/customEditor` · 1 gap · [#172](https://github.com/rokartur/rscode/issues/172)
- `workbench/contrib/markers` · 1 gap · [#451](https://github.com/rokartur/rscode/issues/451)
- `workbench/contrib/scm` · 1 gap · [#618](https://github.com/rokartur/rscode/issues/618)
- `workbench/contrib/search` · 1 gap · [#746](https://github.com/rokartur/rscode/issues/746)
- `workbench/contrib/testing` · 1 gap · [#466](https://github.com/rokartur/rscode/issues/466)
- `workbench/parts/views` · 1 gap · [#452](https://github.com/rokartur/rscode/issues/452)
- `workbench/services/contextmenu` · 1 gap · [#716](https://github.com/rokartur/rscode/issues/716)
- `workbench/services/extensions` · 1 gap · [#573](https://github.com/rokartur/rscode/issues/573)
- `workbench/services/history` · 1 gap · [#173](https://github.com/rokartur/rscode/issues/173)
- `workbench/services/storage` · 1 gap · [#240](https://github.com/rokartur/rscode/issues/240)
- `workbench/services/textfile` · 1 gap · [#719](https://github.com/rokartur/rscode/issues/719)

**Parts by area**

- Built-in extensions: languages, themes, Git, Markdown, npm · 89 verified, 1 with gaps, 6 left out
- Workbench features: debug, Git, terminal, search, settings, extensions view · 65 verified, 8 with gaps, 34 left out
- Platform services: files, configuration, keybindings, windows, updates · 62 verified, 7 with gaps, 43 left out
- Workbench services: editors, views, layout, themes, storage · 60 verified, 7 with gaps, 30 left out
- Extension API: the calls extensions make into the editor · 57 verified, 2 with gaps, 31 left out
- Editor features: find, folding, suggest, hover, multi-cursor · 57 verified, 0 with gaps, 3 left out
- Window parts: title bar, activity bar, side bar, panel, status bar · 9 verified, 3 with gaps, 2 left out
- Extension host: runs unmodified VS Code extensions · 6 verified, 1 with gaps, 0 left out
- Whole-app checks: look, memory, no telemetry, Open VSX gallery · 5 verified, 0 with gaps, 0 left out
- Text editor core: model, view, cursor · 1 verified, 1 with gaps, 2 left out
- Port-only features: settings import from VS Code · 1 verified, 0 with gaps, 0 left out
- Base library · 0 verified, 0 with gaps, 5 left out

**Milestone tasks**

- M23 Linux · 34 of 34 done
- M24 Windows · 36 of 36 done
- M21 uplift · 54 of 54 done
- M29 uplift · 72 of 72 done
- M33 uplift · 39 of 39 done

</details>
<!-- coverage:end -->

Left out on purpose: AI features, Microsoft services, telemetry, remote and tunnels, by decision ([port/notes.md](port/notes.md)), and upstream's test infrastructure and the Electron process, IPC and DOM layers the native app replaces.

## Translation

<!-- translation:start -->
![RSCode checks the language pack at 7124 of 7693 detected UI sites.](port/assets/translation.svg)

A command in the palette and the same command in a menu count separately. Of 5588 distinct English messages, 5349 have at least one lookup. A pack entry can keep the English wording.

<details><summary>Language packs and counting method</summary>

The [offline inventory](port/tools/readme-translation.ts) compares the core UI with VS Code 1.151.0. It skips extension text and parts marked removed or inapplicable. It flags 569 possible missing lookups and excludes 2173 unmatched strings pending review. Run `bun port/tools/readme-translation.ts --inventory` to see each use.

- 中文(繁體) (`zh-tw`, v1.148.0) · 7040 of 7124 sites
- 中文(简体) (`zh-cn`, v1.148.0) · 7040 of 7124 sites
- 日本語 (`ja`, v1.148.0) · 7040 of 7124 sites
- 한국어 (`ko`, v1.148.0) · 7040 of 7124 sites
- Deutsch (`de`, v1.148.0) · 7040 of 7124 sites
- français (`fr`, v1.148.0) · 7040 of 7124 sites
- español (`es`, v1.148.0) · 7040 of 7124 sites
- русский (`ru`, v1.148.0) · 7040 of 7124 sites
- italiano (`it`, v1.148.0) · 7040 of 7124 sites
- português (Brasil) (`pt-br`, v1.148.0) · 7040 of 7124 sites
- Türkçe (`tr`, v1.148.0) · 7040 of 7124 sites
- čeština (`cs`, v1.148.0) · 7040 of 7124 sites
- polski (`pl`, v1.148.0) · 7040 of 7124 sites
- norsk bokmål (`nb`, v1.0.0) · 7124 of 7124 sites
- Tiếng Việt (`vi`, v1.0.0) · 7124 of 7124 sites

</details>
<!-- translation:end -->

## Cost

AI agents made 145,096 model calls across 1,997 sessions from November 23 to December 11, 2026. The [estimated cost by model](port/results/cost.md) totals **$10,434** at OpenRouter list prices.

![Reading 17.4 billion cached tokens cost $3,452. At the full input price the same tokens would cost $70,000.](port/assets/cost.svg)

## Download

[Releases](https://github.com/rokartur/rscode/releases):

- macOS: `darwin-arm64` for Apple silicon, `darwin-x64` for Intel. Signed, notarized, updates itself. Or install with [Homebrew](https://brew.sh): `brew install --cask rscode`.
- Linux: `linux-x64` and `linux-arm64` Debian packages (`.deb`), RPM packages (`.rpm`), archives (`.tar.gz`) and AppImages (`.AppImage`), glibc 2.39 or newer: Ubuntu 24.04, Debian 13. The `.deb` and the `.rpm` install what they need and put `rscode` on PATH (`sudo apt install ./RSCode-<version>-linux-x64.deb`, `sudo dnf install ./RSCode-<version>-linux-x64.rpm`); the archive and the AppImage need WebKitGTK 4.1, GTK 3 and OpenSSL 3 installed (Ubuntu, Debian: `sudo apt install libwebkit2gtk-4.1-0 libgtk-3-0t64 libssl3t64`; Fedora: `sudo dnf install webkit2gtk4.1 gtk3 'libssl.so.3()(64bit)'`). A preview: webviews in X11 sessions only (WebKitGTK 4.1), no self-update, the rest in the "M23 Linux" rows of [port/ledger.md](port/ledger.md).
- Windows: `win32-x64` and `win32-arm64` user setups (`RSCodeUserSetup-<arch>-<version>.exe`) and zips. Unsigned, so SmartScreen warns on the first run. The user setup adds `rscode` to PATH and updates itself; the zip links to the download.
- Flatpak and Snap previews are available as build targets in the [Linux workflow](.github/workflows/linux.yml). See [local installation and permissions](docs/packaging.md#flatpak-and-snap-previews). Store publication is pending.
- Nix: [flake.nix](flake.nix) packages the Linux archives and moves to each release once that release builds ([update-flake.yml](.github/workflows/update-flake.yml)). Run it with `nix run github:rokartur/rscode`, or install `packages.<system>.default` from a NixOS or Home Manager configuration.

## Build

Rust (stable) with [cargo-gc](https://cargo-gc.leostera.dev) 0.2.0, [Bun](https://bun.sh) 1.4.5, Node.js 24 and [Zig](https://ziglang.org) 0.17 (it builds the terminal's libghostty-vt):

```sh
git clone --branch 1.151.0 --depth 1 https://github.com/microsoft/vscode upstream
(cd upstream && npx -y pnpm@12.26.0 install && npx -y pnpm@12.26.0 run compile)
cargo install cargo-gc --version 0.2.0 --locked
bun port/tools/build-exthost
(cd native && cargo gc build --release -p app)
native/target/release/rscode
```

[CI](.github/workflows/ci.yml) runs the ledger, README coverage and license checks, and `cargo test --workspace` on macOS arm64 and Linux x64 and arm64, on every push to main and pull request. Windows runs by hand in [windows.yml](.github/workflows/windows.yml) while it is paused.

`port/tools/package-app` (macOS) and `port/tools/package-linux` make the release app. How the work is tracked and checked: [CONTRIBUTING.md](CONTRIBUTING.md). Security issues: [SECURITY.md](SECURITY.md). Community rules: [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

## License

[Apache-2.0](LICENSE.txt): the port by Artur Rok, derived from VS Code by Microsoft, whose MIT notice [NOTICE.txt](NOTICE.txt) keeps. Third-party notices: VS Code's `ThirdPartyNotices.txt` in `upstream/`, which the packaged app ships with the licenses of the packages it adds.

<sub>Not affiliated with Microsoft. Visual Studio Code is a trademark of Microsoft.</sub>
