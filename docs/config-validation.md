# Configuration validation and partial writes

Both CLI config loading and GUI profile loading validate the entire key list.
The library's keymap and custom-light setters also validate inputs supplied directly.
A validation error aborts before any device mutation, including when an invalid key
belongs to a different layer from the one being written.

- `value`: 1–8 hexadecimal digits, with an optional `0x` or `0X` prefix. Zero is a
  valid explicit unmapping; invalid strings and overflowing values are errors.
- `pos`: a byte offset divisible by four, from 0 through 500. The keymap command
  declares 504 bytes (126 four-byte slots).
- `light_pos`: from 0 through 125, within each of the RGB channel planes.
- Key positions and lighting positions must each be unique within a layer. Different
  layers may reuse the same positions. Supported layers are 0, 1, and 2.
- Only `key_type = "basic"` is supported. `macro` keys and populated `macro_data`
  are rejected until macro support is implemented.
- Profile effect IDs must be representable by the driver's current `Effect` enum.
  This validates the numeric range, not the observed behaviour of unverified modes.

The driver reads the current target layer before writing and requires exactly 504
keymap bytes, in a reply whose header names the keymap command and the requested
layer. Failed or malformed reads, and replies to some other request, abort without
sending a set command. It
patches only the requested four-byte slots and retains every other byte of the map.
Custom lighting follows the same read/patch/write procedure for its 384-byte block,
retaining untouched RGB slots and the six reserved bytes after the channel planes.
Empty updates and updates without keys in the target layer perform no write.

Saved configurations use numeric layer IDs, matching the input format. This fixes
the older serializer's enum-name output, which could not be loaded again.

Run the transport-free regression tests with:

```sh
nix develop --command cargo test --features gui
```

These checks cover validation before I/O, failed/malformed reads without writes,
untouched-byte preservation in all supported layers, partial lighting, config
round trips, the GUI's Reload/profile/Apply behaviour, and its colour picker's HSV/RGB
conversions. They use fakes and never open the keyboard. The custom-light setter also
checks RGB and settings read-back on hardware; read-back alone does not prove the
physical LEDs display the colour. Applying keymaps and lighting is not an atomic
transaction across separate HID commands.

## Reload, profiles and Apply in the GUI

A file says nothing about what the keyboard holds, so loading one never marks it as
applied. Apply reads the keymap and custom colours back from the keyboard, sends only
the parts that differ, and reports what was sent if a later part fails. Pressing Apply
again then sends the rest.

- Reload, Default and the named profiles all replace every unsaved edit, including the
  lighting effect. If the file names an effect it stays "not applied" until Apply; if not,
  the keyboard's current effect is shown.
- A file that cannot be loaded changes nothing, and the current profile stays selected.
  Default falls back to the bundled layout only when the default config does not exist.
- Writing per-key colours switches the keyboard to Custom, and the GUI then shows Custom
  unless another effect was chosen.
- Only the Normal layer is sent. Fn-layer keys in a file are reported as not sent.
