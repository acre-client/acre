# acre

**A**sheron's **C**all: **R**ust **E**dition

An Asheron's Call client written in Rust, built to look, feel and behave like the retail client.

acre reads the game data from your own Asheron's Call install. It ships no game assets.

## Download

Get `acre.exe` (Windows) or `acre-<version>-linux-x86_64.tar.gz` (Linux) from the
[Releases](../../releases) page. Every release is built by GitHub Actions from the source in this
repository at that release's tag (see `.github/workflows/release.yml`), and the `SHA256SUMS.txt` /
`SHA256SUMS-linux.txt` files beside them let you check the download.

**Windows SmartScreen and antivirus.** `acre.exe` is not code-signed, so Windows SmartScreen will
likely warn about it ("Windows protected your PC": choose *More info*, then *Run anyway*), and some
antivirus products may flag it simply because it is a new, unsigned program that connects to a game
server. If you would rather not trust a downloaded binary, build it yourself from source (below);
the result is the same client.

## Running

Copy `acre.exe` (on Linux: the `acre` binary from the tarball) into your Asheron's Call folder (the
one that holds the `client_*.dat` files) and start it with the retail client's launch switches:

```
acre.exe -h <host> -p <port> -a <account> -v <password>
```

| switch | meaning |
|---|---|
| `-h <host>` | the server's host name or IP address |
| `-p <port>` | the server's port |
| `-a <account>` | your account name |
| `-v <password>` | your account password |

Launchers that start the retail client with these switches can start acre the same way: point them
at `acre.exe` in your Asheron's Call folder.

To keep `acre.exe` somewhere else, tell it where the game is with `--install "<folder>"`, or set the
`AC_INSTALL` environment variable to that folder. acre looks in this order: `--install`, then its own
folder, then `AC_INSTALL`, and its log names the folder it chose.

### Linux

The tarball holds the binary, a desktop entry and its installer. After copying `acre` next to the
DATs, run the installer once from the extracted folder so the menu and the taskbar show acre's icon:

```
sh install-desktop.sh "/path/to/Asheron's Call/acre"
```

acre runs natively on Wayland and on X11; it needs a Vulkan-capable driver and ALSA or PipeWire for
sound. `acre.ini` (written beside the binary on the first run) has a `DisplayBackend` line:
`Auto` takes the session's own window system, `X11` or `Wayland` forces one. The console log is
written only when the client is started with `--log`, into an `acre-debug` folder beside the binary.

## Building from source

1. Install Rust with [rustup](https://rustup.rs). The exact compiler version is pinned in
   `rust-toolchain.toml`; rustup installs it automatically on the first build.
2. In this folder:

   ```
   cargo build --release -p acre --bin acre
   ```

   The client is `target\release\acre.exe` (on Linux `target/release/acre`; the build needs
   `pkg-config` and the ALSA development package first, `libasound2-dev` on Debian and Ubuntu,
   `alsa-lib-devel` on Fedora).

To build the same stripped release copy the GitHub workflow builds, run `sh tools/build-release.sh`
(from PowerShell: `.\tools\build-release.ps1`; it needs Git for Windows' `sh.exe`). It writes
`acre.exe` and `VERSION.txt` into a `dist` folder next to this one, or into `$ACRE_DIST_DIR`
when that is set.

acre is developed and played on Windows and on Linux (KDE Plasma, Wayland and X11); the Linux
workspace is compile-checked on every push and the release workflow builds both.

## Contributing

This repository is a published release of acre's source; development happens elsewhere and every
change arrives here through that process. It does not accept pull requests.

## License

MIT, see `LICENSE`.
