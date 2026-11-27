# Lithium

[中文](README.md) | **English**

A native macOS SSH server manager written in Rust + GPUI. The layout follows the Claude / Codex desktop apps: the left sidebar holds the server list and page navigation, the middle shows the current page, and the right panel switches between an SSH terminal, file preview, disk usage, a video player and the transfer queue. Nothing needs to be installed on the server.

> The interface is currently in Simplified Chinese only. Labels below are given as English descriptions, with the Chinese text in brackets where it helps you find the button.

## Install

Download `Lithium-v…-macos-arm64.zip` from [Releases](https://github.com/wangyuzhao0118-sketch/lithium/releases/latest), unzip it and drag `Lithium.app` into Applications. Requires macOS 11 or later on Apple silicon.

The app is not notarized by Apple, so the first launch is blocked by Gatekeeper ("cannot be opened" / "is damaged"). Either right-click the app → Open, or remove the download quarantine flag once:

```bash
xattr -dr com.apple.quarantine /Applications/Lithium.app
```

## Build from source

```bash
./bundle.sh                          # build and create target/Lithium.app
open target/Lithium.app
# or during development: cargo run -- [host] [--tab overview|processes|services|files]
tools/release.sh                     # release zip with local paths stripped from the binary
```

## How it works

- **Server list**: reads the `Host` entries in `~/.ssh/config` (`Include` is supported). "Edit SSH config" (编辑 SSH 配置) at the bottom left opens it for editing.
- **Connecting**: clicking a server runs the system `ssh` in the terminal on the right with ControlMaster connection sharing (sockets live in `~/.ssh/lithium/`, readable only by you). Passwords and host-key prompts are answered in the terminal; after that every background monitoring and management command reuses the same connection without authenticating again. Servers using keys / ssh-agent connect straight away. For password servers the app tries to connect only once, then only checks locally whether the terminal has logged in (`ssh -O check`, no network traffic), so it never keeps sending login attempts. When the network is down it retries at 4, 8, 16, 32 and 60 second intervals; ⌘R retries immediately.
- **Overview**: CPU, memory, swap, load, network speed, disks and uptime (read from `/proc`, Linux only), refreshed every 2 seconds, with 2-minute charts for CPU, memory and up/down speed. With NVIDIA GPUs (`nvidia-smi` on the server) it shows utilisation, VRAM, temperature, power, fan and a chart for each card, plus the processes using the GPU.
- **Port forwarding**: lists the ports listening on the server and their processes. One click forwards a port to localhost on your Mac, then "Open in browser" takes you to web services such as ComfyUI or Jellyfin. You can also type a forward by hand (`8188`, `9000:8188` or `9000:10.0.0.5:80`). Forwards are added to the logged-in shared connection (`ssh -O forward`), so no new login is needed; the app checks that the local port really belongs to this connection and tells you when another program already uses it. Forwards are saved in `~/Library/Application Support/sshdesk/forwards`, restored the next time you connect, and re-added when the connection is rebuilt.
- **Remembered state**: the last server, page, sidebar visibility, terminal width and terminal font are saved in `~/Library/Application Support/sshdesk/state` and restored on launch.
- **Animation**: sidebars slide in and out (the terminal keeps its width instead of reflowing on every frame), pages and right-panel content fade in, dialogs and notices float in and fade out, and CPU / memory / GPU / disk / transfer bars move smoothly when values change. Frames are drawn only while an animation runs, so there is no extra CPU use at rest.
- **Large lists**: processes, services and files are virtual lists that only draw visible rows, so folders with tens of thousands of files still scroll smoothly.
- **Processes**: sort by CPU / memory / PID / name, search by name, command line, user or PID, and send TERM / KILL to the selected process.
- **Services**: systemd units, filtered by all / running / failed or searched by name and description. Start, stop, restart, enable at boot and read recent logs. Needs root or passwordless sudo.
- **Containers**: Docker / Podman containers with status, CPU, memory and ports, filtered by all / running / stopped and searchable, refreshed every 2 seconds. Start, stop, restart, remove, read recent logs, follow logs in the terminal (`logs -f`) or open a shell in the container (`exec -it`). Ports published to the host can be forwarded to your Mac in one click. If your user is not in the docker group the app tries passwordless sudo, and if that fails too it shows the command to join the group.
- **Files**: breadcrumb navigation. Double-click a folder to enter it, a video / audio file to play it in the right-hand player, anything else to preview it. Keyboard: ↑↓ select, Return open, Space preview, ⌫ or ⌘↑ go up. Filter by name and show / hide dotfiles. Create folders, rename (never overwrites an existing name), upload, download to ~/Downloads, delete. Drag files from Finder into the list to upload them (drop on a folder to upload into it). "Edit" and "Open in terminal" run `$EDITOR` or `cd` in the terminal on the right; when the terminal is running a full-screen program such as vim or htop (or the session has ended), they run in a new tab instead of being typed in as keystrokes.

## Themes and icon

- **Themes**: 13 colour schemes: Dark, Light, Solarized Dark / Light, Gruvbox Dark / Light, Catppuccin Mocha / Latte, Nord, Tokyo Night, Dracula, One Dark and Terminal. The Terminal theme makes the whole window look like it runs inside a terminal: pure black background, every label in the terminal font (whichever terminal font you picked under Appearance), square boxes, no shadows, buttons drawn as `[ OK ]` that invert on hover, and htop-style text progress bars `[|||||    ]`. These effects are controlled by the `tty` flag on `Palette`. Pick a theme by clicking its swatch in the Appearance panel (⌘, or "Aa" at the top right of the terminal); the interface and the terminal change together and the choice is remembered. The ☀ / ☾ button in the top bar or ⌘⇧T switches between the dark and light versions of the same family (themes without a light version switch to Light). All colours live in the palettes in `src/theme.rs`; to add a theme, add a `Palette` to `THEMES`. `cargo test` checks that every theme's text and terminal colours have enough contrast.
- **Icon**: `assets/icon-options/` holds candidate icons (SVG). Run `tools/make-icon.sh assets/icon-options/xxx.svg` to produce `assets/AppIcon.icns`, and `./bundle.sh` will include it in the app.
- Settings and state are still kept in `~/Library/Application Support/sshdesk/` (the folder name from before the rename, so existing settings and forwards are kept).

## Right panel

The tabs at the top left of the panel switch its content: terminal, preview, disk, player and transfers (⌘⌥1 terminal, ⌘⌥2 disk, ⌘⌥3 player, ⌘⌥4 transfers, ⌘⌥5 preview).

- **Preview**: shows the file selected on the Files page and follows the selection. Text gets line numbers with colour escape codes removed; the first 1 MB is read by default, and "End" shows the last 1 MB. "Follow (tail -f)" streams new lines live (auto-scrolls while you stay at the bottom, keeps up to 50,000 lines) and stops the remote tail when you stop or switch files. Binary files are shown as hex; png / jpg / gif / webp / bmp / tiff / svg images up to 40 MB are displayed directly. You can edit, download or copy the path from here.
- **Disk**: usage of the disk holding the current Files folder (used share, used / free / total), followed by all disks (click one to open it in Files). "Folder usage" measures the size and share of every file and subfolder in the current folder (`du`, this disk only, at most 60 seconds); click a subfolder to drill down. Folders you cannot read are under-counted.
- **Player**: a lightweight player that decodes with macOS's own AVPlayer (hardware-accelerated, with sound) and hands frames to GPUI to draw with Metal. Remote files stream while playing: a small local server listening only on 127.0.0.1 reads whichever byte range the player asks for over the shared SSH connection, so nothing is downloaded first and seeking is fast. Supports mp4 / mov / m4v / mp3 / m4a / aac / wav / flac and more; mkv / webm / avi are not system formats, so the app suggests downloading them and using another player. Local files can be opened too. Keys: Space play / pause, ← → back / forward 5 seconds, M mute; speeds 1× / 1.25× / 1.5× / 2×. Audio keeps playing when you switch pages, and a dot appears on the player tab.
- **Transfers**: uploads and downloads go into a queue with progress, speed and time remaining, up to 3 at once; they can be cancelled and retried, and finished downloads can be shown in Finder. Files and folders are sent as tar streams over the shared SSH connection, keeping modification times and permissions and leaving out macOS `._` extended-attribute files. Downloads are written to a temporary folder and renamed when complete; name clashes get (1), (2) and so on. Cancelling an upload may leave an incomplete file on the server.

## Terminal

- **Tabs**: ⌘T new, ⌘W close, ⌘⇧[ / ⌘⇧] or Ctrl+Tab to switch. New tabs reuse the existing SSH connection without logging in again; tab names show the title set by the remote shell.
- **Scrollback**: mouse wheel / trackpad, Shift+PageUp/PageDown, ⌘↑/⌘↓ by page, Shift+Home/End to top / bottom. A scrollbar appears while browsing history, with a "Back to bottom" button. Keeps 10,000 lines.
- **Selection and copy**: drag to select, double-click for a word, triple-click for a line, Shift+click to extend, ⌘A select all, ⌘C copy, ⌘V paste (bracketed paste supported).
- **Mouse mode**: clicks and scrolling are passed to vim (`set mouse=a`), htop and tmux (`mouse on`); hold Shift to force local selection.
- **Fonts**: "Aa" at the top right of the terminal, the menu View → Appearance, or ⌘, opens the Appearance panel. Choose any monospaced font on your system and adjust size and line spacing (compact / standard / loose); the choice is remembered. JetBrains Mono, Fira Code, IBM Plex Mono and Source Code Pro are built in (`assets/fonts`, SIL OFL, compiled into the app, about 3 MB), and SF Mono is borrowed from the system Terminal app, so nothing needs installing. Missing glyphs fall back automatically: a Nerd Font if you have one installed (for icons), then PingFang for Chinese, then Apple Color Emoji. Ligatures are off so every character takes exactly one cell.
- **CJK and emoji**: runs of Chinese / Japanese / Korean characters are laid out together, each character exactly two cells wide and centred, so mixed text stays aligned. Combining characters (é, ñ), emoji variants, skin tones (👍🏽) and flags (🇨🇳) render correctly.
- **Hyperlinks**: OSC 8 hyperlinks (from `ls --hyperlink`, `systemctl status`, gcc errors and others) get a faint dotted underline. Hold ⌘ and hover to get a solid underline and the address at the bottom; ⌘+click opens it. `file://` links pointing at files on the server open in the Files page: folders are entered, files are selected and previewed on the right. Plain URLs in the text also open with ⌘+click.
- **Rendering**: box drawing (single / heavy / double / rounded / dashed), blocks, shades, braille and Powerline symbols are drawn per cell, so borders in htop, tmux, vim splits and btop charts join seamlessly between rows. Curly, double, dotted and dashed underlines and separate underline colours (neovim diagnostics) are supported, as is synchronized output (DEC 2026) so full-screen programs don't flicker. Programs that query the foreground / background colour get answers from the current theme.
- **Performance**: reading the pty, parsing and drawing run on three threads, so the interface stays responsive while you `cat` a huge file or a build log scrolls past, and each frame is redrawn at most once.
- **Other**: ⌘+ / ⌘- / ⌘0 change the font size; ⌘K clears the screen and history; the cursor shape follows the program and blinks when idle; press Enter to reconnect after a session ends; drag the left edge of the terminal panel to resize it.

Other shortcuts: ⌘B toggle the left sidebar, ⌘J toggle the terminal panel, ⌘R refresh, ⌘F focus the current page's search box (Esc clears it, Esc again returns to the terminal). Text fields support Chinese input methods.

## Code layout

- `src/main.rs`: entry point, per-server session state, connecting and periodic refresh, terminal tabs, dialogs.
- `src/layout.rs`: the window frame: left server list, top bar, middle area, right panel, bottom notices and dialogs.
- `src/pages/`: one file per page (overview, processes, services, containers, files, port forwarding, plus the right-panel disk view and the Appearance panel), each holding that page's state, actions and UI.
- `src/widgets.rs`: shared buttons, progress bars, charts, cards and other small widgets.
- `src/remote.rs`: builds remote commands, runs them over ssh (connection sharing, timeouts) and parses the output. `docker.rs`, `forward.rs`, `transfer.rs` and `preview.rs` handle containers, port forwarding, the transfer queue and file preview; `player.rs` and `media.rs` handle audio / video playback (AVPlayer decoding, a local HTTP server relaying the remote file).
- `src/terminal.rs`, `boxdraw.rs`, `termfont.rs`: the built-in terminal, per-cell box drawing and terminal fonts. `theme.rs`: colours. `anim.rs`: animation. `input.rs`: text fields. `state.rs`: remembered UI state.

## Testing

`cargo test` tests the parsers against sample output in `tests/fixtures`. `lithium --selftest HOST` runs the read-only commands (including GPU and containers) against a real server and prints what was parsed. `lithium --selftest-player HOST REMOTE_PATH` streams a file for a few seconds without opening a window and prints decoding results (frames, resolution, seeking). `lithium --selftest-transfer HOST` uploads a test folder to /tmp on the server, downloads it back, compares it byte for byte and tests cancelling. `lithium --selftest-forward HOST PORT` tests creating, using and stopping a forward. `lithium --selftest-preview HOST REMOTE_PATH` reads a file, detects its type (images are cached locally) and follows it for 3 seconds. `lithium HOST --play REMOTE_PATH` starts playing right after launch.

UI debugging flags (handy for screenshots): `--tab PAGE`, `--right terminal|preview|disk|video|transfer`, `--cd REMOTE_DIR [--select FILE]`, `--dialog forward|mkdir|termfont` (termfont is the Appearance panel), `--theme KEY` (for example nord or gruvbox-dark, see src/theme.rs), `--notice TEXT`, `--hide-left`, `--hide-right`, `--demo SECONDS` (after that time, toggles both sidebars, switches to Processes and shows a notice), `--term-cmd COMMAND` (runs in the right-hand terminal 6 seconds after launch, for checking terminal rendering), `--term-hover ROW,COL` (2 seconds later, simulates hovering there with ⌘ held), `--open-path REMOTE_PATH` (same as ⌘+clicking a file:// link). The environment variable `LITHIUM_SLOW_ANIM=10` slows every animation down 10× so you can watch the in-between frames.

## License

The code is released under the [MIT License](LICENSE). The built-in fonts in `assets/fonts` are each under the SIL Open Font License 1.1; their license files are in the matching font folders.
