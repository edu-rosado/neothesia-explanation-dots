# Neothesia Explanation Dots

A sandboxed WebAssembly plugin for the plugin-enabled Neothesia fork. It adds
timestamp-based explanatory annotations to the playing waterfall without
modifying the original MIDI file.

Source repository: <https://github.com/edu-rosado/neothesia-explanation-dots>

## Features

- Small information dots anchored to exact musical timestamps.
- Dots scroll with the waterfall together with the surrounding notes.
- A speech/text-bubble top-bar menu in the playing scene with actions to:
  - toggle creation mode;
  - toggle per-song dot visibility;
  - import dots from JSON;
  - export dots to JSON.
- Visual green/red toggle switches for creation and visibility.
- Stationary dot viewer with Edit, Delete, and Close controls.
- Delete confirmation to reduce accidental data loss.
- Scrollable multiline viewer and editor for long explanations, with mouse-wheel
  or touchpad scrolling, keyboard scrolling, a visual scrollbar, Unicode-safe
  cursor movement, and a modern host-rendered blinking caret that is kept in
  view while typing.
- Automatic per-song persistence through Neothesia's plugin-owned song storage.
- Versioned JSON import/export.

Menus, viewers, and editors use the host's high-priority waterfall UI plane,
so they remain above note annotations such as finger numbers. Opening or
reading an explanation never pauses playback. While the editor is
focused, typing keys such as Space are used for text entry; after the editor is
closed, normal playback shortcuts work as usual.

## Requirements

This plugin requires the plugin-enabled Neothesia fork with plugin API v6 or
compatible newer host support:

- Repository: <https://github.com/edu-rosado/Neothesia>
- Branch: `plugin-support`

The upstream Neothesia release does not currently contain the plugin host.

## Installation

Download or build `neothesia-explanation-dots.zip`, then in Neothesia:

1. Open **Plugins** from the main menu (or press **P**).
2. Click **+** and select the zip package.
3. Enable **Explanation Dots**.
4. Load a MIDI song.

In the playing scene, click the speech/text-bubble icon in the top bar. Enable
**Create explanation dots**, then click a position in the waterfall. The click's
vertical position determines the musical timestamp. Write the explanation and
save it.

Click an existing dot to read it. Use the mouse wheel or touchpad over the text
to scroll long explanations; Arrow/Page/Home/End keys also scroll the viewer.
Use **Edit** to change the text or **Delete** to remove it after confirmation.
In the editor, vertical caret movement and scrolling are supported, and typing
automatically keeps the caret visible.

## Building

A Rust toolchain with the `wasm32-unknown-unknown` target is required:

```sh
rustup target add wasm32-unknown-unknown
./package.sh
```

The package is written to:

```text
target/neothesia-explanation-dots.zip
```

The crate pins `neothesia-plugin-api` to a public Git revision of the
plugin-enabled fork. Update the `rev` in `Cargo.toml` deliberately when moving
to a newer host API revision.

## JSON format

Exported files use:

```json
{
  "format": "neothesia-explanation-dots",
  "version": 1,
  "created_by": "neothesia-explanation-dots 0.1.2",
  "song": {
    "sha256": "<lowercase hex sha256 of the MIDI bytes>",
    "name": "song.mid",
    "duration_ms": 123456
  },
  "dots": [
    {
      "time_ns": 1250000000,
      "text": "This measure repeats the left-hand pattern from the introduction."
    }
  ]
}
```

Timestamps are integer nanoseconds in the song timeline. Explanations are plain
text and are limited to 1,200 Unicode scalar values. At most 500 dots are stored
per song.

Internal Neothesia storage additionally keeps the local visibility preference;
exported files intentionally omit it.

Importing replaces the current dots after confirmation. If the file hash does
not match the current MIDI file, the confirmation dialog warns the user but
still allows an intentional import because dots are timestamp-based rather than
note-bound.

## Development verification

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo clippy --target wasm32-unknown-unknown --all-targets -- -D warnings
./package.sh
```

The packaged plugin can be exercised with the host harness in the Neothesia
fork:

```sh
cd ../Neothesia
cargo run -p neothesia-plugin-host --example verify_explanation_dots -- \
  ../neothesia-explanation-dots/target/neothesia-explanation-dots.zip
```

## License

GPL-3.0-or-later. See `LICENSE`.
