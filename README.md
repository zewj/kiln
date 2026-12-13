# kiln

A fast text editor written in Rust on [GPUI](https://crates.io/crates/gpui).

## Build

```
cargo run --release -- path/to/file
```

Windows needs the MSVC build tools and the Windows SDK.

## Keys

| Key | Action |
| --- | --- |
| Ctrl+O / Ctrl+S / Ctrl+Shift+S | Open / Save / Save As |
| Ctrl+Z / Ctrl+Y | Undo / Redo |
| Ctrl+C / Ctrl+X / Ctrl+V | Copy / Cut / Paste (whole line when nothing is selected) |
| Ctrl+A | Select all |
| Ctrl+Left / Ctrl+Right | Move by word |
| Home | First non-blank, then column 0 |
| Ctrl+Home / Ctrl+End | Start / end of file |
| Double / triple click | Select word / line |

## License

MIT
