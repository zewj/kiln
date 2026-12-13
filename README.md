# kiln

A fast text editor written in Rust on [GPUI](https://crates.io/crates/gpui).

## Build

```
cargo run --release -- path/to/file
```

Windows needs the MSVC build tools and the Windows SDK.

## Features

Tabs and split panes, a folder sidebar, a minimap, multiple cursors and column selection,
Goto Anything, Goto Definition and project-wide symbols, Find in Files, syntax highlighting
on a background thread (smooth on 100k-line files), code folding, word wrap, word completion,
build systems with an output panel, bookmarks, macros, themes, Lua plugins, snippets
(Tab triggers with fields, plus your own `.sublime-snippet` files in `%APPDATA%\kiln\Snippets`),
marks for lines changed since the last save (or since the last git commit, with
`"mini_diff": "auto"`), git status (the branch in the status bar, and modified, new,
staged and ignored files marked in the sidebar; `"show_git_status": false` turns it off),
spell check using the Windows spell checker, file encodings (UTF-8,
UTF-16, Windows-1252, BOM), sidebar New File / Rename / Delete (to the Recycle Bin),
multiple windows, `.sublime-project` projects (several folders, Switch Project, exclude
patterns), a language server client (diagnostics, hover, Goto Definition; rust-analyzer by
default), Vintage mode (vi keys, `"vintage": true`), rulers, Open Recent, Permute Lines, and
hot exit:
closing with unsaved changes keeps them for the next launch, and the session is also saved
every 10 seconds so a crash loses little (`"hot_exit": false` turns that off).

Settings and key bindings live in `%APPDATA%\kiln\settings.json` and `keymap.json`
(Preferences: Settings / Key Bindings in the command palette); saving either applies it.

## Keys

| Key | Action |
| --- | --- |
| Ctrl+O / Ctrl+S / Ctrl+Shift+S | Open / Save / Save As |
| Ctrl+N / Ctrl+W / Ctrl+Shift+T | New / close / reopen closed tab |
| Ctrl+Shift+N / Ctrl+Shift+W | New / close window |
| Ctrl+Tab, Ctrl+PageUp/PageDown | Switch tabs |
| Ctrl+P | Goto Anything (`:` line, `@` symbol) |
| Ctrl+Shift+P | Command palette |
| Ctrl+G / Ctrl+R | Goto line / symbol |
| Ctrl+Shift+R / F12 | Goto symbol in project / definition |
| Alt+- / Alt+Shift+- | Jump back / forward |
| Ctrl+F / Ctrl+H / F3 | Find / replace / next match |
| Ctrl+Shift+F | Find in Files |
| Alt+S / Alt+A (find bar) | In selection / preserve case |
| Ctrl+B / Ctrl+Shift+B | Build / Build With... |
| F4 / Shift+F4 | Next / previous build error |
| Ctrl+K Ctrl+B | Toggle sidebar |
| Alt+Shift+1 / 2 / 3 / 4 | Layout: single / 2, 3, 4 columns |
| Alt+Shift+8 / 9 / 5 | Layout: 2 rows / 3 rows / grid of 4 |
| Ctrl+K Ctrl+Up | Split right |
| Ctrl+1..4 / Ctrl+Shift+1..4 | Focus group / move tab to group (adds groups if needed) |
| Ctrl+K Ctrl+Left / Right | Focus previous / next group |
| Ctrl+Shift+PageUp / PageDown | Move tab left / right |
| Ctrl+D / Alt+F3 / Ctrl+K Ctrl+D | Add next occurrence / all occurrences / skip |
| Ctrl+Alt+Up/Down, Ctrl+click, Alt+drag | Add cursor above/below, at click, column selection |
| Ctrl+L / Ctrl+Shift+L | Select line / split selection into lines |
| Ctrl+Shift+D / Ctrl+Shift+K | Duplicate / delete line |
| Ctrl+Shift+Up/Down | Move line |
| Ctrl+] / Ctrl+[ (Shift+Tab) | Indent / outdent |
| Ctrl+/ | Toggle comment |
| Ctrl+J | Join lines |
| Ctrl+Enter / Ctrl+Shift+Enter | Insert line after / before |
| Ctrl+Backspace / Ctrl+Delete | Delete word |
| Ctrl+K Ctrl+K / Ctrl+K Ctrl+Backspace | Delete to line end / start |
| Ctrl+K Ctrl+U / Ctrl+K Ctrl+L | Upper / lower case |
| F9 | Sort lines |
| Ctrl+M / Ctrl+Shift+M | Jump to / select inside brackets |
| Ctrl+Shift+J | Select indented block |
| Ctrl+U | Soft undo (selection changes) |
| Ctrl+Shift+[ / Ctrl+Shift+] | Fold / unfold |
| Ctrl+K Ctrl+1..9 / Ctrl+K Ctrl+J | Fold to level / unfold all |
| Alt+Shift+W | Toggle word wrap |
| Ctrl+Space | Show completions |
| Ctrl+T | Transpose |
| Ctrl+Shift+Space | Expand selection to scope |
| Ctrl+K Ctrl+V | Paste from history |
| Ctrl+F2 / F2 / Shift+F2 | Toggle / next / previous bookmark |
| Ctrl+Q / Ctrl+Shift+Q | Record / play macro |
| Alt+Q | Wrap paragraph at 80 columns |
| Ctrl+= / Ctrl+- / Ctrl+0 | Zoom in / out / reset |
| Tab / Shift+Tab | Expand snippet; next / previous field |
| Ctrl+. / Ctrl+, / Ctrl+K Ctrl+Z | Next / previous change, revert change |
| F6 / Ctrl+F6 / Ctrl+Shift+F6 | Spell check / next misspelling / suggestions |
| F11 / Shift+F11 | Full screen / distraction free |
| F8 / Shift+F8 / Ctrl+K Ctrl+I | Next / previous diagnostic, hover (LSP) |
| Ctrl+Z / Ctrl+Y | Undo / Redo |
| Ctrl+C / Ctrl+X / Ctrl+V | Copy / Cut / Paste (whole line when nothing is selected) |
| Home | First non-blank, then column 0 |
| Double / triple click | Select word / line |

## Plugins

kiln runs every `*.lua` file in `%APPDATA%\kiln\plugins` at startup (`~/.config/kiln/plugins` elsewhere).
A plugin can add command palette entries and react to saving and opening files; see
[`plugins/example.lua`](plugins/example.lua) and the API notes at the top of `src/plugins.rs`.

## License

MIT
