# Machines, Pages, Splits & Alerts

Retty organizes daily work into three lightweight levels—**Machine → Page → Terminal**—so ad-hoc shells open instantly while multi-server project environments remain structured and recoverable.

---

## Machines & SSH Import

- **Batch import from `~/.ssh/config`**: open **Settings → Servers** to scan `~/.ssh/config` (including `Include` files) or paste multiple SSH lines directly.
- **Equal, nameable server routes**: a single machine can define multiple named routes (direct LAN, campus, Tailscale, Mesh relay) with live RTT probing and instant channel switching.
- **Clean sidebar**: only connected or connecting machines appear in the sidebar; click **+** next to Machines to connect saved hosts. Clicking a machine name enters its ungrouped terminals; expanding the chevron reveals its Pages.

---

## Pages & Environment Inheritance

Create a **Page** under any machine when you want a durable set of terminals for a project:

- **Inherited defaults**: new terminals inside a page inherit its working directory (`cwd`), declarative environment variables, and optional init commands.
- **Preserved layout**: tab ordering, split groupings, pane focus, divider ratios, and zoomed-pane state persist across restarts.
- **Restore vs. rebuild**: reconnecting reattaches live `retty-daemon` sessions without replaying init commands; explicit rebuild actions appear only when a session has actually exited or vanished.

<RettyShot
  src="/images/pages.png"
  alt="Retty page overview"
  caption="Press ⌘K / Ctrl Shift K to scan live snapshots across every machine and page and jump with Enter."
/>

---

## Dynamic Split Panes

Splits in Retty are dynamic combinations of existing tabs rather than rigid containers:

- Press `⌘ D` / `Ctrl Shift D` (or drag a tab onto the right/bottom edge) to combine tabs into horizontal, vertical, or tiled panes.
- Unsplitting or closing one pane never kills sibling shells or drops their scrollback.
- Navigate panes with `⌘ Shift Arrows` / `Ctrl Shift Arrows`, resize dividers with `⌘ Shift ⌥ Arrows` / `Ctrl Shift Alt Arrows`, or zoom a single pane temporarily.

---

## Clipboard Images, Drag-and-Drop & Safe Paste

- **Screenshot & file paste (`⌘ V` / `Ctrl Shift V`)**: pasting an image or file into a remote terminal uploads it in the background to `~/.retty/cache/` (8 GiB cap, 24-hour auto-cleanup) and inserts the remote path.
- **Stale-paste guard (`PasteGuard`)**: if you switch tabs, keep typing, or enter IME composition before an upload completes, Retty never injects the path into the wrong cursor position—it queues a deferred insert button in the tab bar instead.
- **Multiline confirmation**: ordinary multiline pastes trigger a floating confirmation prompt so accidental newlines never execute unexpected shell commands.

---

## Non-Focus-Stealing Alerts & Notification Center

`NotifyCore` aggregates signals from Daemon Hooks (`AgentRunState`), `OSC 7501`, `OSC 9;4`, `OSC 9`/`777`/`99`, and `BEL`:

- **Edge-triggered & deduplicated**: alerts fire only when unfocused sessions transition `Working → Blocked / Done / Error` or emit a new attention signal; accompanying `BEL` within 2 seconds of a structured status is suppressed, and chimes rate-limit to 0.8 s.
- **Untrusted text quarantine**: raw terminal text is never rendered into desktop HUD cards—cards display only trusted machine name, tab title, registered agent name, and typed status badges (up to 3 stacked cards, prioritizing `Blocked`).
- **One-click jump**: clicking a HUD card or Notification Center item focuses the exact `(page_id, session_id)`. Toggle HUD cards and chimes independently in **Settings → General**.

### Page, Tab & Machine Status Badges

Inactive sidebar pages, the `⌘K` page overview, and top tabs share a 5-level prioritized status cue (`Blocked > Error > Network > Done > Working`; only the highest-priority badge is shown), aligned with Notification Center colors:

| Location | Visual cue | Meaning | Cleared when |
| --- | --- | --- | --- |
| Page row / Tab | Violet spinner | Background session or agent is running (`Working`) | Focused or finished |
| Page row / Tab | Green check (`✓`) | Background task or agent reply finished (`Done`, unread) | Session is focused |
| Page row / Tab | Amber unplug icon | Session remote proxy or network channel anomaly (`Network`) | Recovered or terminal recreated |
| Page row / Tab | Red warning triangle (`!`) | Program error (`Error`) | Seen or recovered |
| Page row / Tab | Amber question circle (`?`) | Program or agent blocked awaiting user input/approval (`Blocked`, highest priority) | User responds, work resumes, or cleared |
| Tab only | Pulsing violet dot | Unfocused tab received terminal `BEL` | Tab is focused |
| Tab only | Solid amber dot | Session exited, disconnected, or missing (not connecting) | Rebuilt or closed |
| Sidebar machine row | Green / Amber / Red / Gray dot | Online (`<200ms`) / Connecting or high RTT (`≥200ms`) / Timeout or unreachable / No live terminals | Updated live by probes |
