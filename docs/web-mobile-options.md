# Web and mobile tech stack options

**Status: open until M8 starts.** The original brief chose a TypeScript web UI (React + PixiJS) over a WASM core (`docs/project-context.md`). The user has reopened that choice. This page lists the candidates so the decision can be made when M8 (WASM core and web UI) is scheduled. Mobile is a later item (architecture §13). Linked from architecture §14, open question 2.

Fixed whatever is chosen: the Rust core is shared (`core`, `protocol`, `dealer`, `dealer-mental`, `session`, `games/*`; NFR-1). No game logic is written in the UI language. The UI offers only legal moves and shows only the player's own hidden cards (FR-10, FR-12). Graphics stay light (NFR-9).

## Candidates

| Stack | Pros | Cons |
|---|---|---|
| **TypeScript + React + PixiJS** (the brief's choice) | Largest ecosystem and hiring pool. PixiJS draws 2D cards fast with WebGL, so animation is easy. `wasm-bindgen` + `tsify` give typed bindings. Mature tooling. | Two languages, with a binding layer to keep in sync. React's runtime adds about 45 KB compressed. Mobile needs a wrapper (Capacitor) or a rewrite. |
| **TypeScript + Svelte or Solid + PixiJS** | Same rendering and bindings as above, with a smaller, faster UI runtime and less boilerplate. Good fit for a few screens plus a canvas table. | Smaller ecosystem than React. Still two languages and a binding layer. Mobile needs a wrapper. |
| **Rust web UI** (Leptos, Yew or Dioxus) | One language: UI code calls `session` directly, with no `tsify` types or JS glue. Dioxus also targets desktop and (less mature) mobile. | Larger WASM and slow compiles. Smaller ecosystems. Card graphics are DOM/CSS, or a canvas wired up by hand. The frameworks still change quickly. |
| **Macroquad** | Tiny immediate-mode 2D library. One Rust codebase builds for the web, Windows, macOS, Linux, Android and iOS. Small WASM. Easy card drawing. | Uses its own JS loader (miniquad), not `wasm-bindgen`, so libp2p's browser transports and other `wasm-bindgen` crates need glue. Basic UI widgets, text input and accessibility. Small community. |
| **Bevy** | Full Rust engine (ECS, rendering, audio, input) for web, desktop and mobile, and a large Rust game community. | Heavy for a card game: big WASM (several MB), WebGL2/WebGPU needed (NFR-9 risk on low-end devices), long compiles, frequent breaking releases. |
| **Flutter + `flutter_rust_bridge`** | One Dart UI for Android, iOS, desktop and web. On mobile and desktop the Rust core runs natively, with full libp2p (QUIC, TCP, mDNS). Polished widgets and animation. | Dart is a third language. The Flutter web build is heavy (CanvasKit adds about 1.5–2 MB). Rust on Flutter web needs a separate WASM build, with more limited bridge support. Two toolchains (Flutter and Cargo, plus Android/iOS). |
| **Godot + godot-rust (`gdext`)** | Game engine with a visual editor, scenes, animation and audio, exporting to desktop, mobile and web. Rust code through GDExtension. | The web export is large (engine WASM of many MB). `gdext` web support is experimental, and threaded web exports need cross-origin isolation. Engine-plus-binding complexity is a lot for a 2D card table. |

## Web and mobile with minimal changes

- **Capacitor-wrapped web stack:**
  - **How:** ship the M8 web app (any of the TypeScript options) inside a native shell for Android and iOS.
  - **Pros:** almost no extra UI code; one codebase.
  - **Cons:** the app runs in a WebView, so it inherits the browser's networking limits (below) unless native plugins add sockets or mDNS; and it has WebView performance.
- **Flutter + Rust core:**
  - **How:** one Flutter UI everywhere, with the Rust core native on mobile and desktop.
  - **Pros:** native networking on mobile, LAN play included.
  - **Cons:** the web build is still a separate WASM core and heavier, and the UI is Dart.
- **Macroquad:**
  - **How:** one Rust codebase for every target.
  - **Pros:** native networking on mobile and desktop.
  - **Cons:** the UI is basic, and the web build needs JS glue for the browser transports.

## Browser limits (any web build)

- **No raw networking:** a browser cannot open raw TCP, UDP or QUIC sockets, and cannot do mDNS. So there is no LAN discovery and no direct dial to an `IP:port` invite.
- **What browsers can use:** in libp2p, WebRTC (browser to browser, with a signalling or relay node such as circuit relay v2) and WebTransport or WebSocket (browser to a native node that serves them).
- **Depends on M6:** web play therefore needs M6's room codes, rendezvous and relays, or a native peer acting as the bridge.
- **Mental dealing is slower:** WASM threads need cross-origin isolation (COOP/COEP headers), and WASM runs slower than native. Check NFR-5's "a few seconds" in the browser before committing to a stack (architecture §6 Performance).
- **No hidden cards in browser storage:** nothing secret goes into `localStorage` or `IndexedDB`. Keys stay per room and in memory, as in the TUI.

## Wi-Fi hotspot play (future)

Play with no router or internet: the host's phone makes a Wi-Fi hotspot and the others join it. Needs a native mobile build (Flutter + Rust core, Macroquad, or native Rust with UniFFI); a WebView or browser build cannot use LAN discovery (above).

- **Android host:** the app starts a `LocalOnlyHotspot` itself and shows its network name and password as a Wi-Fi QR code, which the other phones scan to join.
- **iOS host:** apps cannot start a hotspot, so the app shows a short guide to turning on Personal Hotspot and reading out its name and password.
- **Finding the room:** once on the same network, the existing LAN path works: mDNS discovery (architecture §8), with the `CC1` invite code (shown as text and a QR code) as the fallback when mDNS is blocked. No `net` protocol change is planned.
- **Risk, client isolation:** some hotspots (and some carriers' builds) stop clients from reaching each other, leaving each joiner able to reach only the host. Check on real devices whether the peers mesh directly. If not, play still works through the host, since every message already goes through its sequencer, but host failover (the successor dials the other peers) does not; a fallback that relays everything through the host would be needed. When the host's phone leaves, the hotspot ends anyway.
- **Platform alternatives:** Android Nearby Connections and Apple Multipeer Connectivity find and connect nearby phones without a shared network, but each is one platform only (no Android–iOS play) and needs a new transport in `net`.

## First-load size (rough estimate)

- **Size:** about **1–3 MB compressed** for a TypeScript or Svelte/Solid UI. That covers the WASM core plus the UI runtime and PixiJS, and is cached after the first visit.
- **Only the crates compiled to WASM are shipped:** `core`, `protocol`, `dealer`, `dealer-mental` (curve25519, merlin, BLAKE3), `session`, the game crates, the browser transports of `net` and `crates/wasm`. Nothing from `apps/tui` is shipped (no Ratatui, crossterm or rodio).
- **Other stacks:** Rust web UIs land in the same range or somewhat above. Flutter web and Bevy are larger, and Godot is much larger.
- **To be measured** with a release build (`wasm-opt`, Brotli) when M8 starts.

## Decision

**Open until M8 starts.** When it is scheduled:
1. Build a spike that runs a mental-poker shuffle and deal in the browser, to measure NFR-5 and the bundle size.
2. Check WebRTC or WebTransport against the M6 relays.
3. Pick the stack with the user.
