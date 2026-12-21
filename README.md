# win_ter - proton sandboxed

Easily run a Windows app through your terminal. Uses Proton (no Steam needed) inside a sandbox.
Web games (HTML5 exports) run the same way, in Firefox.

```sh
win_ter game.exe                           # the newest Proton, on Wayland, no network
win_ter --network --xwayland game.exe
win_ter --proton-continue-prefix game.exe  # carry on with the saves Steam has for it
win_ter --proton-copy-prefix game.exe      # copy those over to the game's own folder first
win_ter web-game/index.html                # in Firefox, no network
win_ter --help
```

What runs the game follows from what you name: a `.exe` runs through Proton, an `.html` in Firefox.
A game's folder works too: the one `.exe` in it, or, with none, its `index.html`.

A game that fails at its start on Wayland (it ends with an error within 20 seconds, or you stop it
with Ctrl+C by then, as a game that hangs has to be) is offered again on X11, as `--xwayland` runs
it. proton-cachyos's FSR4 upgrade, which downloads AMD's FSR4 upscaler at every start (and,
offline, fails with a dozen errors), is turned off; `--proton-fsr4-dont-unset` leaves it on. When
a game's Proton changes, Proton says its prefix "has an invalid version": harmless, and said so in
green. A Proton older than the one that last ran the game's prefix would set the prefix up afresh,
deleting its registry, where games keep their settings: the run asks first ([y/N]), and with no
terminal to ask on, runs nothing.

## What the sandbox does

- **Built on bubblewrap**, the sandbox Flatpak uses.
- **Your files stay out of reach.** The game sees the system read-only and nothing of your home,
  except its own folder and a folder of its own for its saves
  (`~/Games/manual_run_proton_prefixes/<game>`, or `~/Games/manual_run_web_profiles/<game>` for a
  web game). It refuses to start if either would be your home, your Downloads or the like, or a
  whole drive. More folders can be given: read-only (`--allow-read`), or writable
  (`--allow-write`, Windows games only).
- **No network**, unless you allow it (`--network`). Then the game gets a network of its own,
  through pasta (from passt): the internet, but not your local network (`--network-lan` lets it
  reach that too), nor anything that listens on this computer itself — not even on its loopback,
  nor on its other addresses (Docker's, say).
- **The kernel calls a game never needs are refused**: the same filter Flatpak gives every app, and
  the game can't set up sandboxes of its own.
- **Proton itself stays untouched**: whatever the game changes there is thrown away when it exits.
- **Wayland by default**, which keeps the game from seeing or typing into your other windows.

## Web games

- **Served from inside the sandbox**, with the headers threaded web games (Godot 4's, among others)
  need, which a page opened from its file never gets. Only the game's folder is served, read-only.
- **Its own Firefox, with its own profile**: nothing of your browser (your sites, logins, history)
  is in reach. No telemetry is sent, no other program is handed links (magnet:, app sign-ins),
  and the window shows the game alone, with no toolbars (F11 for full screen). Given the network,
  Firefox fetches no plugins (Google's DRM module, Cisco's codec), ads, add-on updates or
  Mozilla's lists, though it still opens one connection to Mozilla's settings server as it
  starts. Without those lists, its tracking protection can't block known trackers,
  fingerprinting scripts or cryptominers; cookies and stored data still can't link one game to
  another, or to your own browser, as each game's profile is its own.
- **The saves stay in that profile**, as the game's address never changes: every game is served at
  `http://127.0.0.1:8060`, each in its own sandbox, so two can run at once. A game moved to another
  folder starts on a new profile: rename its old one to carry the saves over.

## What it doesn't stop

- The display, sound (your microphone included), the GPU and controllers reach the game, as games
  need them.
- On X11 (`--xwayland`), the game can see and type into other X11 windows.
- With `--network`, the internet is the game's to reach; with `--network-lan`, your local network
  too (your router, your other computers).
- It runs as you: a flaw in the kernel or the GPU driver is still a way out.

## Needs

Linux and bubblewrap (0.8 or later for all of the above). For Windows games, python3 and a Proton:
Steam's, or a packaged one such as proton-cachyos or GE-Proton. For web games, Firefox from your
distribution's packages (a Flatpak or Snap one can't run inside another sandbox). For `--network`,
passt, whose pasta gives the game its network, and iproute2's `ip`, which keeps it off your local
network and this computer.
