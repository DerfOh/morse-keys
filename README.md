# MorseKeys

Key Morse code on your keyboard and have the decoded text typed into whatever
app is focused. MorseKeys lives in the menu bar (`CW`) and works system-wide.

**Status: alpha.** Works on macOS (Apple Silicon and Intel). A Windows version
and a Linux version build but have not been tried on real machines yet;
testers are welcome.

**[Download the latest release](https://github.com/DerfOh/morse-keys/releases/latest)**
· [Website](https://derfoh.github.io/morse-keys/)

## What it does

- Turn Caps Lock on, then key on the arrow keys: left = dit, right = dah,
  down = space, up = backspace. With Caps Lock off the keys behave normally.
- Iambic paddle (A or B), straight key, or both. Holding a paddle repeats its
  element. Pressing both paddles together can type a space instead.
- Optional automatic space a set time after the last letter.
- Sidetone with adjustable pitch and volume.
- A small on-screen overlay shows the elements as you key them.
- Eight dits (the error signal) deletes the last character.
- Everything is set from the `CW` menu: speed, letter pause, auto space,
  which keys do what (modifier keys such as left/right Ctrl work as paddles),
  and how keying is switched on (Caps Lock, a toggle key, or always on).

## Using a real paddle or key (K1EL WinKeyer)

If you have a K1EL WinKeyer (tested with a WKmini Rev B, firmware 31), plug
your paddle or straight key into it and choose its serial port under
**CW → WinKeyer**. The paddle then works exactly like the dit and dah keys on
the keyboard: same timing settings, sidetone from the computer, and the same
on-screen display. It keys whether or not Caps Lock is on.

- MorseKeys switches the keyer's key and PTT outputs off while it is
  connected, so typing cannot key a radio plugged into the keyer.
- Only one program can use the keyer at a time; quit logging or contest
  software that uses it first, and quit MorseKeys before going back to it.
- In straight-key mode either contact of the keyer's paddle jack works as
  the key.
- **CW → WinKeyer → Reverse paddles** swaps dit and dah.

## Install

### macOS

1. Download the `.dmg` from the
   [releases page](https://github.com/DerfOh/morse-keys/releases/latest), open it and drag MorseKeys to Applications.
2. The alpha is not signed with an Apple developer certificate, so macOS will
   refuse to open it at first. Either allow it under **System Settings →
   Privacy & Security → Open Anyway**, or run:

   ```sh
   xattr -dr com.apple.quarantine /Applications/MorseKeys.app
   ```

3. Start MorseKeys. The menu bar shows `CW ⚠` until you allow it under
   **System Settings → Privacy & Security → Accessibility** (the menu has a
   shortcut to that page). It needs this to read your keying and type the
   decoded text. Once allowed, the title changes to `CW`, and `CW ●` while
   keying is switched on.

After updating to a new alpha build you may need to remove MorseKeys from the
Accessibility list and add it again, because unsigned builds are not
recognised as the same app.

Settings are stored in `~/Library/Application Support/app.morsekeys/config.json`.

### Windows (experimental)

There is no published Windows release yet. The installer is built by the
[Release workflow](https://github.com/DerfOh/morse-keys/actions/workflows/release.yml)
and attached to each run as `MorseKeys-windows`. It is not code-signed, so
Windows SmartScreen will warn before running it.

MorseKeys appears as an icon in the system tray; its tooltip shows whether
keying is on. No special permission is needed.

### Linux (experimental)

Not in a published release yet; the packages (`.deb`, `.rpm`, `.AppImage`) are
attached to each run of the
[Release workflow](https://github.com/DerfOh/morse-keys/actions/workflows/release.yml)
as `MorseKeys-linux`.

MorseKeys reads the keyboard at device level, so it works the same under
Wayland and X11, but it needs a one-time setup to be allowed to do that:

```sh
sudo usermod -aG input $USER
echo 'KERNEL=="uinput", GROUP="input", MODE="0660", OPTIONS+="static_node=uinput"' \
  | sudo tee /etc/udev/rules.d/99-morsekeys.rules
sudo udevadm control --reload-rules && sudo udevadm trigger
```

Then log out and back in (or reboot). Be aware that membership of the `input`
group lets any program you run read the keyboard, not only MorseKeys.

The tray icon shows `CW ⚠` and a "Keyboard access needed" menu item until the
setup is done. Things to know on Linux for now:

- While MorseKeys runs, your keyboard reaches other apps through a virtual
  keyboard. Quitting MorseKeys returns it to normal.
- Decoded text is typed as US-layout key presses, so other keyboard layouts
  will get wrong characters.
- There is no on-screen overlay yet.
- The keyboard's Caps Lock light may not follow Caps Lock while MorseKeys runs.
- The tray icon needs `libayatana-appindicator` installed, and on GNOME an
  AppIndicator extension (Ubuntu has one built in).

## Limits

- macOS does not let any app read keys in password fields; keying does
  nothing there.
- Timing follows keyboard events, so a keyboard is less precise than a real key.

## Build from source

Needs [Rust](https://www.rust-lang.org/tools/install) and Node.js.

```sh
npm install
npm run tauri dev     # run from source
npm run tauri build   # installers under src-tauri/target/release/bundle
cd src-tauri && cargo test
```

Set `MORSEKEYS_TRACE=/path/to/file` to log keyer timing for debugging.

## Layout

- `src-tauri/src/engine.rs`: the keyer (timing, paddle logic, letter and word gaps)
- `src-tauri/src/decoder.rs`: element pattern to character
- `src-tauri/src/tap_macos.rs`, `tap_windows.rs`, `tap_linux.rs`: the key hook for each system
- `src-tauri/src/typer.rs`: types decoded text into the focused app
- `src-tauri/src/winkeyer.rs`: paddle input from a K1EL WinKeyer
- `src-tauri/src/tone.rs`: sidetone
- `src-tauri/src/lib.rs`: menu bar, settings, overlay window
- `src/index.html`: the overlay

## Feedback

Bug reports and ideas are welcome in the
[issue tracker](https://github.com/DerfOh/morse-keys/issues).

## Licence

[MIT](LICENSE)
