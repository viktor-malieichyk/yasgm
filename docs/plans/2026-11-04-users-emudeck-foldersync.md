# Plan: multi-user, window redesign, updates, EmuDeck sync, game-folder sync

Written 2026-11-04 from the owner interview (decisions D32–D42 in
DESIGN.md). Three features, built in this order:

1. **Feature A — Multi-user + window redesign + update UI** (build now)
2. **Feature B — EmuDeck emulator saves** (build after A)
3. **Feature C — Game-folder sync** (plan only; build when the owner says)

This document is written for an implementer who hasn't seen the
conversation. Read `AGENTS.md` and the code map first. Rules that apply to
every task: keep `cargo test` green and clippy clean (both crates), update
`DESIGN.md` in the same commit, commit on `master` with the Co-Authored-By
line, never push, never touch signing secrets, never overwrite local saves
without a snapshot first (D14).

Each task lists: goal, files, exact behaviour, tests, and "done when". Do
tasks in order; each is one commit.

---

## Background the implementer needs

### What already exists (v0.3.0, commit 729b5f5)

- `steam::users(root) -> Vec<SteamUser>` (account id, SteamID64, persona
  name from `config/loginusers.vdf`, avatar `config/avatarcache/<id64>.png`).
- `steam::current_account(root)`: loginusers.vdf `MostRecent`, else newest
  `timestamp`, else first `userdata` folder.
- `config.account: Option<String>` — a manually selected account;
  `ctx::resolve_account` uses it if it exists in `userdata`, else
  `current_account`.
- CLI `users` (JSON array: account_id, steam_id64, persona_name, has_avatar,
  active) and `set-account <id>`.
- GUI: `#account-selector` in the sidebar (only shown with 2+ accounts),
  Tauri commands `list_users`, `set_account`, `get_avatar`.
- The cloud namespace is per Steam account (D4):
  `accounts/<account>/games/<appid>/…`; state.json keys are
  `<account>/<appid>`. So per-account cloud data and sync state are
  already separate; what's missing is **which account's saves are on disk
  right now**, and swapping them.

### Key fact behind the multi-user design

Most games keep saves per OS user (`%APPDATA%\Game`, `~/.local/share/…`,
Proton prefix), **not** per Steam account. Two Steam accounts on one
device write to the same files. So "the active user" = whose saves are
currently on disk, and changing it means swapping files.

### Owner decisions (summary; full list in DESIGN.md D32–D42)

- Both accounts are the owner's own (main + alt).
- Active user **follows the Steam login** automatically; a dedicated
  **"Make active"** action overrides it manually ("Follow Steam" returns to
  automatic). **Selecting** a user in the UI only *views* their data; it
  never changes the active user.
- Becoming active **swaps saves**: upload the old user's saves to their
  cloud, then put the new user's latest saves on disk. Games where the new
  user has **no** saves: **ask per game** (start fresh / keep current
  files). Swaps **wait until safe** (no game running); offline swaps use a
  **local cache** of each user's latest saves; the rest finishes online.
- Per-user **"sync on this device" toggle** (disabled = never uploaded or
  downloaded here).
- Top-left badge: **avatar + persona name + account id + sync state**.
- Layout: **sidebar only** (user badge at the top of the sidebar, Settings
  at its bottom; update banner across the content area).
- **Controller-friendly now** (ROG Ally): gamepad navigation + layout that
  works on a 7" 1080p screen.
- User badge/switcher in the **Deck plugin too**.
- Updates: banner **on every screen** with a "What's new" (release notes)
  disclosure; an **Install** button next to **Check now** in Settings.
- Emulators: EmuDeck on **ROG Ally (Windows)** and **Deck SD card**;
  RetroArch, PCSX2, Dolphin, PPSSPP, Azahar (3DS), RPCS3 and others; **one
  entry per emulator**; **saves + states**; emulator saves are **shared**
  between Steam users (not swapped).

---

## Feature A — Multi-user, redesign, updates

### A1. Detect the signed-in Steam user (CLI)

Goal: know who is logged into Steam *now*, not only who logged in last.

- `steam::signed_in_account(root) -> Option<String>`:
  - Windows: `HKCU\Software\Valve\Steam\ActiveProcess` → `ActiveUser`
    (DWORD account id; 0 = nobody).
  - Linux: `~/.steam/registry.vdf` (fall back to
    `<steam root>/../registry.vdf` and `~/.steam/steam/../registry.vdf`) →
    `Registry/HKCU/Software/Valve/Steam/ActiveProcess/ActiveUser`.
  - macOS: `~/Library/Application Support/Steam/registry.vdf`, same keys;
    the dev Mac's file has no `ActiveProcess` when Steam is closed — treat
    missing as None.
  - Return Some(id) only for non-zero ids that exist in `userdata`.
- `steam::current_account` stays as the fallback (MostRecent login).
- Tests: parse a registry.vdf fixture with ActiveUser set / zero / missing.

Done when: `yasgm users --json` (A3) reports `signed_in` correctly on the
dev Mac (Steam open vs closed) and the unit tests pass.

### A2. Account model: owner on disk, desired, per-user toggle (CLI)

Config (`config.json`), replacing `account`:
```json
"users": {
  "mode": "follow_steam" | "manual",
  "manual": "<account id>" | null,
  "disabled": ["<account id>", ...]
}
```
Migration: an existing `account: "X"` becomes `mode: manual, manual: X`.
Keep reading the old field; write only the new one.

State (`state.json`), new top-level field:
```json
"local_owner": "<account id>" | null,
"pending_choices": { "<account>/<appid>": "no_saves_for_new_user" }
```
`local_owner` = whose saves are on disk. `null` on first run → set to the
desired account without swapping (the files on disk are assumed to be that
user's — today's behaviour).

New module `src/users.rs`:
- `desired_account(root, cfg) -> Option<String>`: manual → that id (if it
  exists in userdata); follow_steam → `signed_in_account` →
  `current_account`.
- `is_enabled(cfg, id) -> bool`.
- `switch_needed(state, desired) -> bool` (desired differs from
  local_owner).

`ctx::resolve_account` becomes: `state.local_owner` (or desired if none).
**Important:** every sync uses the *owner on disk*, never the desired
account, so a pending switch can't upload A's files into B's cloud.

If the owner on disk is **disabled**, `run_sync` skips every game with
`skipped (sync is off for this user on this device)`; the daemon idles the
same way. The periodic cloud check skips too.

Tests: migration from the old `account` field; desired-account choice in
each mode; disabled owner → run_sync syncs nothing.

### A3. CLI commands

Replace `set-account` (keep it as a hidden alias of `user activate`):
- `yasgm users [--json]` → per user: `account_id`, `steam_id64`,
  `persona_name`, `has_avatar`, `avatar_data_url` (only with `--embed`),
  `signed_in` (bool), `owner` (saves on disk), `desired`, `sync_enabled`,
  plus top level `mode`, `switch_pending` (bool), `pending_choices` (list
  of `{account, app_id, game}`). Output becomes an object
  `{mode, switch_pending, users: [...], pending_choices: [...]}` — update
  the Tauri `list_users`/`get_avatar` callers accordingly.
- `yasgm user activate <id>` → mode manual, manual = id.
- `yasgm user follow-steam` → mode follow_steam.
- `yasgm user sync <id> on|off` → toggles `disabled`.
- `yasgm user switch [--dry-run]` → perform a pending switch now (A4);
  refuses while a game runs (exit 4, message), honours the op lock.
- `yasgm user choose <account> <appid> fresh|keep` → resolve a pending
  choice (A4).

### A4. The switch (CLI engine, `src/users.rs` + `src/commands/users.rs`)

Takes `lock::acquire_operation()`. Steps for switching owner A → B:

1. **Refuse if any installed game runs** (`running::RunningDetector`), or
   if the daemon reports `running_game`. Return a "waiting" outcome.
2. **Settle A** (only if A is enabled): run the normal `run_sync` for A
   (account = A) so A's cloud has A's latest saves. If A is disabled, skip
   uploading but still do step 3 (local cache only).
3. **Cache A locally**: for every game with local saves, capture a snapshot
   and store it in the **user cache**:
   `<data dir>/yasgm/users/<account>/<appid>/latest.zip` + `latest.json`
   (the `Version`-like metadata: content hash, saved_at, mounts, os).
   Keep exactly one per user per game (overwrite atomically via
   `fsutil`). This is also what makes swaps work offline.
4. **Restore B**, per game that has local saves or B saves:
   - Source of B's saves: B's cloud head if reachable, else B's user
     cache, else none.
   - B has saves → `snapshot::extract` the version (the D14 safety copy of
     the current files is already in A's cloud/cache from steps 2–3).
     After extract, record B's state entry (`<B>/<appid>`) with the
     version id/hash and `local_hash` (same as a sync download).
   - B has **no** saves and the game has local (A's) files → add a
     `pending_choices["<B>/<appid>"]` entry and leave the files alone; the
     daemon won't sync that game for B until resolved (sync skips games
     with a pending choice: `skipped (waiting for your choice after a user
     switch)`).
   - Offline and B's saves aren't cached → leave the game, record it in
     `switch_pending_games` (state) and finish it on the next online run.
5. Set `state.local_owner = B`, save state, emit a `user_switched` event
   (A→B, counts: restored / waiting for choice / pending online).

`user choose <B> <appid> fresh` → move the game's current save files into
`<data dir>/yasgm/users/<A>/<appid>/set-aside-<timestamp>/` (they're A's,
already in A's cache/cloud) and clear the pending entry. `keep` → clear
the entry; the next sync treats the files as B's (uploads as B's first
version).

Steam Cloud games (backup-only) are **skipped entirely** by the swap:
their saves live under `userdata/<account>` (already per account) or are
managed by Steam Cloud.

Emulator entries (Feature B) are **shared**: never swapped.

Tests (use `scripts/fake-machines.sh`-style fixtures or the `sync.rs`
two-machine test harness with two accounts on one machine):
- A→B with B having cloud saves: B's files on disk, A's in A's cloud and
  cache, owner = B.
- A→B where B has none: pending choice; `fresh` moves files aside;
  `keep` leaves them; a later sync uploads as B.
- Offline (Offline provider): B restored from cache; uncached game listed
  as pending-online; finished after going online.
- Disabled B: A uploaded, files stay, owner = B, nothing syncs; switching
  back to A restores A's from cache/cloud and B's local state is cached
  locally only (never uploaded).
- A game running → no switch.

### A5. Daemon: follow Steam automatically

In `daemon::watch_loop`:
- Every 10 s (cheap: one registry read): compute `desired_account`; if it
  differs from `state.local_owner`, set `DaemonState.switch_pending =
  Some(desired)` and try the switch when **no game is running** and
  nothing is dirty-unsettled (sync dirty games first). On success reload
  `Ctx` (the account changed).
- `status` JSON gains `owner`, `desired`, `switch_pending`,
  `pending_choices` count.
- New control requests: `switch` (try now), `reload-users` (after the GUI
  changes mode/toggles).
- A Steam login change while a game is running is handled after the game
  exits (existing exit sync runs first, as A, then the switch).

Test with fake machines: change the fake `registry.vdf` ActiveUser → the
daemon swaps within ~10 s; with a fake running game it waits.

### A6. Desktop app redesign (ui/)

Layout (sidebar only, per the owner's pick):

```
┌──────────────────┬────────────────────────────────────┐
│ [avatar] Viktor  │ ⬆ YASGM 0.4.0 is available  [What's new ▾] [Install & restart] │
│ 57948699 ● On  ▾ │────────────────────────────────────│
│ 🔍 Search        │ (game detail / settings / activity) │
│ [Status ▾][Sort▾]│                                    │
│ ▸ game rows…     │                                    │
│ …                │                                    │
│ ⚙ Settings       │                                    │
└──────────────────┴────────────────────────────────────┘
```

- **User badge** (top of sidebar): avatar (embedded data URL), persona
  name, account id (muted), sync state dot + word: `On` (green), `Off for
  this device` (grey), `Switching…` (blue spinner), `Waiting: game running`
  (yellow), `Choose for N games` (yellow). Viewing someone other than the
  active user shows a "Viewing" chip.
- **User menu** (click the badge): one row per user — avatar, name, id,
  `Active`/`Signed in to Steam` tags, a **sync toggle**; clicking a row
  **views** that user (games list shows that account's cloud data; restore
  and edit actions disabled with a note "Make <name> active to restore").
  Buttons: **Make active** (on the viewed user, if not active) and **Follow
  Steam login** (when mode is manual). Shown even with one user (the badge
  is always visible; the menu just has one row).
- **Pending choices** card at the top of the content area when
  `pending_choices` is non-empty: per game, "Start fresh" / "Keep these
  saves" with one-line explanations.
- **Update banner** moves out of `#library-view` to the top of the content
  column so it shows on every screen; adds a **What's new** disclosure with
  the release notes (`check_update` already returns `notes`).
- **Settings → Updates**: when an update is known, an **Install & restart**
  button appears next to **Check now** (same handler as the banner).
- Window: `minWidth` 960 → keep 760 but make the sidebar collapse to icons
  below 900 px; check at 1280×800 and 1920×1080 at 150 % scaling (the
  Ally). Settings stays a page, entered from the sidebar bottom.
- **Controller support** (`ui/src/gamepad.js`, new): Gamepad API polling
  (`navigator.getGamepads`, requestAnimationFrame) → D-pad/left stick move
  focus between focusable elements spatially (pick nearest in direction),
  A = click, B = back (close menu / leave settings), LB/RB = previous/next
  game, Y = sync this game, Start = user menu. Visible focus ring
  (`:focus-visible` styled) whenever input came from the pad. Keyboard
  arrows behave the same (for testing on the Mac).
- Keep the existing CSP (no inline scripts, no `innerHTML` with data;
  build rows from text nodes).

Tauri commands: `list_users` (new JSON shape, with `--embed` avatars in
one call — drop `get_avatar`), `activate_user`, `follow_steam`,
`set_user_sync`, `choose_after_switch`, `switch_now`. Each calls the CLI;
afterwards send `reload-users` to the daemon (`watch send reload-users`).

Done when: verified in the running dev app on the Mac (screenshots of:
badge, menu with 2 users, viewing a non-active user, pending choices card,
update banner on Library and Settings, Settings install button), keyboard
navigation works through every control, and layout holds at 1280×800.

### A7. Deck plugin

- Status card gets the same badge (avatar, name, id, sync state) at the
  top of the panel; tapping opens a "Users" page: rows with Active /
  Signed-in tags, per-user sync toggle, **Make active** / **Follow Steam
  login**, and pending choices (Start fresh / Keep).
- Backend callables: `get_users`, `activate_user`, `follow_steam`,
  `set_user_sync`, `choose_after_switch`; cache `users --json --embed` like
  games/icons.
- Toast on `user_switched` events ("Switched to Viktor's saves — 12 games
  restored, 2 need a choice").

Done when: backend tested locally with the stub `decky` module (as before);
UI type-checks; Gaming Mode check goes on the owner's checklist.

---

## Feature B — EmuDeck emulator saves

### B1. Find EmuDeck

`src/emudeck.rs`:
- Windows: read `%APPDATA%\EmuDeck\settings.ps1`, else
  `%USERPROFILE%\EmuDeck\settings.ps1`; parse `$emulationPath="…"`
  (also `'…'`). Fallback `C:\Emulation`, then `X:\Emulation` for each
  existing drive letter.
- Linux: `~/.config/EmuDeck/settings.sh`, else `~/emudeck/settings.sh`;
  parse `emulationPath=…` (expand `~`). Fallback `~/Emulation`, then
  `/run/media/*/Emulation` and `/run/media/*/*/Emulation` (Deck SD card).
- macOS: none.
- The root is valid only if `<root>/saves` exists.

### B2. Emulator table

Canonical layout: `Emulation/saves/<emulator>/<kind>`. On Windows the real
data lives there (EmuDeck makes the emulator's own folder a junction to
it); on Linux many are symlinks *into* the emulator's own folder. Always
read and write **through** these paths (following links) — never resolve
them to their targets in the stored metadata.

| id | name | kinds (canonical → folder; per-OS differences) | default |
|---|---|---|---|
| retroarch | RetroArch | saves, states | on |
| pcsx2 | PCSX2 | saves (memory cards), states | on |
| duckstation | DuckStation | saves, states | on |
| ppsspp | PPSSPP | saves, states | on |
| dolphin | Dolphin | GC, Wii, states (Windows `states`, Linux `StateSaves`) | on |
| primehack | Primehack | GC, Wii, states (same as Dolphin) | on |
| azahar | Azahar (3DS) | saves, states (rename old `citra` folder if present: read-only fallback) | on |
| rpcs3 | RPCS3 (PS3) | saves, trophy | on |
| cemu | Cemu (Wii U) | saves (Windows folder name `Cemu`) | on |
| flycast | Flycast | saves, states | on |
| xemu | xemu (Xbox) | saves (a multi-GB disk image) | **off** |

Only emulators whose folders exist on this device are listed. Source:
EmuDeck scripts (`dragoonDorise/EmuDeck functions/EmuScripts/*.sh`,
`EmuDeck/emudeck-we functions/EmuScripts/*.ps1`, `createSaveLink` /
`linkToSaveFolder`).

### B3. Storage and sync generalisation

Emulator saves are shared across Steam users (D41), so they live outside
`accounts/`:
`shared/emulators/<id>/index.json` + `versions/*.zip`.

- Generalise `Store` paths: introduce `ItemKey` (`Steam(u64)` /
  `Emulator(String)`); `game_base` becomes `item_base(&ItemKey)`. Index
  keeps `app_id` for Steam items; add `#[serde(default)] item:
  Option<String>` for emulators. Keep existing paths byte-identical for
  Steam games.
- Snapshot: add a capture/extract variant over explicit roots:
  `capture_roots(&[(canonical_kind, PathBuf)])` storing mounts with
  `template = "<emudeck>/<emulator>/<canonical kind>"`; `extract_roots`
  maps each mount back to this device's folder via the table (so Dolphin's
  `states` lands in `StateSaves` on Linux). Reuse the zip/hash/file-time
  code (factor it out of `capture`/`extract`); same safety rules
  (`is_safe_relative`, atomic writes).
- `sync::Job`: replace `files`/`game` with a `Source` enum (`Manifest {
  files, game }` | `Roots { name, roots }`) used by capture/extract. The
  decision logic stays as is. State key for emulators:
  `shared/emu/<id>`.
- Emulators sync in mode `sync` by default; `config.emulators[<id>].mode`
  (`sync`/`off`) and `keep` like games.
- Size: warn (eprintln + event) when an emulator's snapshot exceeds
  500 MB; xemu off by default.

### B4. Daemon, CLI, UIs

- `run_sync` also iterates detected emulators (after games). The watcher
  adds each kind folder (recursive). Running detection: a process-name
  list per emulator (`retroarch`, `pcsx2-qt`, `Dolphin`, `PPSSPPWindows64`,
  `duckstation-qt`, `azahar`, `rpcs3`, `Cemu`, `flycast`, `xemu`; match
  case-insensitively, `.exe` stripped, also AppImage names) — settled
  changes wait while it runs, like games.
- CLI: `yasgm emulators [--json]` (id, name, root, kinds with paths and
  sizes, mode, last synced); `sync emu:<id>`, `versions emu:<id>`,
  `restore emu:<id> [--version]`.
- Desktop app and Deck: emulators appear in the game list with an
  "Emulator" tag and a `Source` filter value; detail page = versions +
  mode, no Steam-specific cards.

### B5. Tests

- Unit: settings.ps1 / settings.sh parsing; table mapping (Dolphin
  `states` ↔ `StateSaves`); capture on Linux layout → extract on Windows
  layout puts files in the right folders (use temp dirs; symlinked kind
  folders on Unix to prove reads/writes go through links).
- Fake machines: two machines with fake `Emulation/` trees, one Linux-style
  (symlinks), one Windows-style naming → sync RetroArch and Dolphin both
  ways.
- Owner checklist: Ally (EmuDeck for Windows) ↔ Deck (SD card) with one
  RetroArch save and one PCSX2 memory card.

---

## Feature C — Game-folder sync (plan only; build when the owner says)

Goal: make a Steam game's **install folder** identical between two
devices — Windows PC, ROG Ally, Deck (Windows builds under Proton only) —
for mods. Manual, user-directed; never automatic.

### C1. Folder manifest (metadata only)

- `yasgm folder snapshot <appid>` walks
  `steamapps/common/<installdir>`: per file relative path (forward
  slashes), size, mtime, SHA-256. Hash cache in
  `<data dir>/yasgm/hashcache/<appid>.json` keyed by (path, size, mtime)
  so re-snapshots of a 50 GB game are fast.
- Manifest also records: device id/name, OS, Steam `buildid` from
  `appmanifest_<appid>.acf`, whether the install is a Windows build (on
  Linux: Proton in use — `compatdata/<appid>` exists and the game has no
  native Linux depot active; refuse Linux-native installs), timestamp.
- Excluded always: Steam's own files (`steam_appid.txt`; see open
  question 1); per-game exclude list from config.
- Published to the cloud: `shared/folders/<appid>/<device-id>.json`
  (gzip JSON).

### C2. Compare and choose direction

- `yasgm folder compare <appid> --with <device>` → lists: only here, only
  there, different (hash), and the total bytes each direction.
- **Refuse unless both buildids match** (owner decision).
- User picks direction (here → there, or there → here). Anything that
  would **delete** files on the receiving side is listed and requires
  explicit confirmation (UI prompt; CLI `--yes-delete`).
- Warn above 500 MB to transfer.
- The game must not be running on either side.

### C3. Transport: direct on the LAN, cloud fallback

Trust (owner decision): **devices signed into the same cloud are
trusted**. Each device:
- has an Ed25519 key pair (`<data dir>/yasgm/device-key`), a device id
  (random, stable);
- publishes `devices/<device-id>.json` in the cloud: name, OS, public key,
  LAN addresses + port, last seen (refreshed by the daemon every few
  minutes while it runs).

Direct transfer: the daemon listens on a TCP port (configurable, default
random, Windows firewall prompt expected once). Connections are mutually
authenticated with the published keys (e.g. a Noise XX handshake via the
`snow` crate, or TLS with pinned self-signed certs via `rustls`); the
receiver requests files by path + expected hash; the sender streams them;
the receiver writes to temp files, verifies hashes, then renames.

Cloud fallback (when no direct connection within a few seconds): the
sender uploads the needed files to `transfers/<transfer-id>/…` (+ a
manifest), the receiver downloads, verifies, applies, then deletes the
transfer folder. Large files use OneDrive upload sessions (exists).

### C4. Safety

- Before overwriting or deleting, move the receiver's affected files to
  `<data dir>/yasgm/folder-trash/<appid>/<timestamp>/` (kept 14 days,
  `yasgm folder undo <appid>` restores the last batch).
- Apply only after every file arrived and verified.

### C5. UI

Desktop app and Deck game page: "Game folder" card — "Publish this
folder", list of other devices' snapshots (device, when, build, size),
**Compare**, then direction buttons, deletion confirmation dialog,
progress, undo.

### Open questions for the owner (before building C)

1. "Never touch Steam's own files": which files exactly? Proposal:
   `steam_appid.txt` only, plus anything outside the install folder. Steam
   DLLs inside the folder are part of the game build and identical when
   build ids match anyway.
2. Proton: some mods need DLL overrides (`WINEDLLOVERRIDES`) on the Deck to
   load (e.g. `dinput8.dll`, `winmm.dll`). Should YASGM set Steam launch
   options per game on the Deck, or just warn?
3. Transfer port: fixed (easier firewall rules) or random?

---

## Review checklist (for the final review by the advanced model)

- D14: no code path writes or deletes local save/game files without a
  prior snapshot / cache / trash copy. Swaps: A's files are in A's
  cloud or cache before B's are extracted.
- No sync ever uses the *desired* account instead of the *owner on disk*.
- Disabled users: nothing uploaded or downloaded for them, ever.
- Pending choices block sync of exactly those games.
- Concurrency: switch, sync, restore all take `sync.lock`; the daemon
  never switches while a game runs.
- Emulator paths: reads/writes go through `Emulation/saves/...` links;
  stored templates are canonical; extract maps per OS; no path escapes.
- Backward compatibility: old config `account` field, old state, old
  indexes, existing cloud paths for Steam games unchanged.
- UI: no `innerHTML` with data, CSP intact, every control reachable by
  gamepad/keyboard, banner on every screen.
- Tests cover every new branch; clippy clean; DESIGN.md updated.
