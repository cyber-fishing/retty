# Terminal Protocols, Graphics & Perf

Retty's UI-free `retty-vt` parser reacts strictly to the standard control sequences emitted by the PTY—never by guessing or hardcoding process names.

---

## Modern Terminal Protocols

| Protocol / Extension | Supported behavior |
| --- | --- |
| **Kitty keyboard protocol** | Disambiguate (`1`), report all keys (`8`), and report associated text (`16`), with separate 32-level stacks for primary and alternate screens. Distinguishes `Shift+Enter` (`CSI 13;2u`), `Alt+Enter`, `Ctrl+Enter`, and `Enter` (`CR`) |
| **`modifyOtherKeys`** | Preserves xterm `modifyOtherKeys` levels 1 and 2 whenever Kitty disambiguation has not claimed the key |
| **OSC 8 hyperlinks** | HTTP(S) URLs up to `8192 B`, structured with cell spans in Protocol 16 frames; clicking loopback links triggers port forwarding |
| **OSC 133 command blocks** | Tracks prompt/command/output boundaries (`A/B/C/D`) and exit codes (up to 128 blocks) for keyboard navigation and clean copy of commands or outputs |
| **OSC 10 / 11 / 2031 theme** | Answers batched foreground/background/cursor color queries and pushes live dark/light updates when `2031` is enabled |
| **OSC 52 clipboard** | Supports clipboard writes up to `1 MiB` with monotonic sequence numbers to avoid duplicate writes on reconnect; read queries (`?`) are ignored for safety |
| **OSC 7501 / 9;4 / 9 / 777 / 99** | Native program state reporting (`working` / `blocked` / `done` / `error` / `idle` / `clear`) routed into badges and non-focus-stealing HUD alerts |
| **DEC 2026 synchronized output** | Freezes visible frames until the end sequence (250 ms safety timeout) to prevent TUI flicker, plus a 16 ms primary-screen redraw debounce when unsynchronized |
| **DEC 2027 grapheme clusters** | Opt-in grapheme clustering for combining accents, flags, variation selectors, and ZWJ emoji (up to 22 bytes per cell) |
| **Soft-wrap reflow & inline IME** | Reflows logical lines cleanly on resize (joining soft wraps on copy while preserving hard newlines); IME and dictation preedit wrap inline at the cursor without polluting scrollback |

Verified with isolated startup probes against **Claude Code**, **Codex CLI**, and **Antigravity CLI**, plus keybinding/paste verification against **Gemini CLI**, **Copilot CLI**, and **OpenCode**.

### OSC 133 Command Blocks

When your shell emits `OSC 133` markers:

- **Jump previous / next block**: macOS `⌘ ↑ / ⌘ ↓` · Linux / Windows `Ctrl Alt ↑ / Ctrl Alt ↓`
- **Copy command / output**: macOS `⇧⌥⌘ C` / `⇧⌥⌘ O` · Linux / Windows `Ctrl Shift Alt C` / `Ctrl Shift Alt O`
- Right-click inside the terminal for the command-block context menu. Soft wraps join cleanly on copy and ANSI styling is stripped.

---

## Inline Graphics Compatibility

Retty supports three inline bitmap protocols with primary/alternate screen isolation, scrollback anchoring across 4,000 lines, per-pane viewport clipping, and full restore on reconnect:

| Protocol | Formats & transfer | Sizing & deletion |
| --- | --- | --- |
| **Kitty Graphics** | Direct Base64 RGB (`f=24`), RGBA (`f=32`), PNG (`f=100`); zlib (`o=z`), chunked (`m=0/1`), transmit/cache/replay (`a=T/t/p`), no-cursor-move (`C=1`) | Real cell metrics; delete selectors `a=d` (`d=a/A/i/I`); LRU transmit cache up to 1,024 IDs / 4 MiB RGBA |
| **iTerm2 (`OSC 1337`)** | Single `File=...;inline=1` PNG / JPEG with pre-decode `size` validation | Cells, `px`, `auto`, and `preserveAspectRatio`; replaced at same anchor or cleared on screen erase |
| **SIXEL** | Standard single DCS bitmaps (256-color palette, RGB/HLS, repeat counts, raster attrs, `P2=1` transparency) | Native pixel dimensions mapped to cell grid; replaced at same anchor or cleared on screen erase |

- **Resource bounds**: max `2 MiB` per control sequence, max `4096 px` per axis (`1,048,576` total pixels), up to 32 placements / `4 MiB` RGBA across visible + scrollback history. Malformed sequences are dropped cleanly without stalling subsequent text.
- **Explicitly unsupported**: Kitty animations, file/shared-memory transfers, Unicode placeholders; iTerm2 file downloads (`inline=0`) and percentage sizing; SIXEL animation extensions.

---

## Measured Performance Baseline

`DrainBudget` bounds per-frame parsing (`32 KiB` total across direct terminals per frame, `16 KiB` max per visible terminal, `2 KiB` per background terminal) so flood output in one tab never starves interactive typing elsewhere.

Measured on Linux `x86_64` (Core i9-13900HX, `1280 × 800`, `release`, Enter-to-visible latency under continuous mixed CJK/ASCII `OSC 8` output):

| Mode | Input p50 | Input p95 | Input p99 | Max frame | Process RSS |
| --- | ---: | ---: | ---: | ---: | ---: |
| **Local direct** | `5.41 ms` | `5.56 ms` | `5.76 ms` | `2.47 ms` | `52.5 MiB` |
| **Local managed (daemon)** | `17.05 ms` | `18.43 ms` | `19.51 ms` | `2.90 ms` | `56.3 MiB` |
| **Loopback SSH** | `17.21 ms` | `18.40 ms` | `18.59 ms` | `3.83 ms` | `54.1 MiB` |

Under a simulated `60 ms` RTT, `2 MiB/s` throttled link while downloading `64 MiB` concurrently, interactive echo stayed at `90.5 / 108.3 / 109.7 ms` (`p50 / p95 / p99`). Re-run locally anytime with `python3 scripts/test-terminal-performance.py`.
